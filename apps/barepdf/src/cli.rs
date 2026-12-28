use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use barepdf_core::{CompressionMode, PageIndex, PageRangeSelection, PdfError, SecretPassword};
use barepdf_pdf::conversion::{
    convert_pdf_with_progress, ConversionDpi, ConversionFormat, ConversionRequest, JobPassword,
};
use barepdf_pdf::{OperationContext, PdfBackend, PdfOperationInput, PdfOperations, PdfiumEngine};

use crate::app_error::AppError;
use crate::infrastructure::platform::PlatformImageEncoder;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HelpTopic {
    Root,
    Merge,
    Split,
    Compress,
    Convert,
}

#[derive(Debug, PartialEq, Eq)]
enum CliAction {
    Help(HelpTopic),
    Execute(CliCommand),
}

#[derive(Debug, PartialEq, Eq)]
enum CliCommand {
    Merge {
        inputs: Vec<PathBuf>,
        output: PathBuf,
        password_env: Option<String>,
    },
    Split {
        input: PathBuf,
        out_dir: PathBuf,
        ranges: Option<Vec<String>>,
        base_name: String,
        password_env: Option<String>,
    },
    Compress {
        input: PathBuf,
        output: PathBuf,
        mode: CompressionMode,
        password_env: Option<String>,
    },
    Convert {
        input: PathBuf,
        format: ConversionFormat,
        out_dir: PathBuf,
        range: Option<String>,
        dpi: ConversionDpi,
        password_env: Option<String>,
    },
}

/// Returns `true` when process arguments invoke a headless CLI subcommand, help, or an unknown flag
/// before `--`.
#[must_use]
pub(crate) fn should_handle_args(args: &[OsString]) -> bool {
    if let Some(first) = args.first().and_then(|arg| arg.to_str()) {
        if matches!(
            first,
            "merge" | "split" | "compress" | "convert" | "--help" | "-h"
        ) {
            return true;
        }
    }
    first_unknown_flag(args).is_some()
}

fn first_unknown_flag(args: &[OsString]) -> Option<&str> {
    for arg in args {
        if arg == "--" {
            break;
        }
        if let Some(text) = arg.to_str() {
            if text.starts_with('-') && text != "--log" && text != "--smoke-test" {
                return Some(text);
            }
        }
    }
    None
}

/// Parses and executes a headless CLI invocation from command-line arguments (excluding `argv[0]`).
///
/// # Errors
///
/// Returns [`AppError::InvalidArguments`] for malformed flags/arguments (exit code `2`), or PDF /
/// conversion errors (exit code `1`).
pub(crate) fn run_from_args(args: &[OsString]) -> Result<(), AppError> {
    match parse_args(args)? {
        CliAction::Help(topic) => {
            println!("{}", help_text(topic));
            Ok(())
        }
        CliAction::Execute(command) => execute(command),
    }
}

fn parse_args(args: &[OsString]) -> Result<CliAction, AppError> {
    let Some(head_raw) = args.first() else {
        return Err(AppError::InvalidArguments(
            "No CLI subcommand provided. Run 'barepdf --help' for usage.".to_owned(),
        ));
    };
    let Some(head) = head_raw.to_str() else {
        return Err(AppError::InvalidArguments(
            "CLI command must be valid UTF-8. Run 'barepdf --help' for usage.".to_owned(),
        ));
    };

    match head {
        "-h" | "--help" => Ok(CliAction::Help(HelpTopic::Root)),
        "merge" => parse_merge(&args[1..]),
        "split" => parse_split(&args[1..]),
        "compress" => parse_compress(&args[1..]),
        "convert" => parse_convert(&args[1..]),
        other => {
            if let Some(flag) = first_unknown_flag(args) {
                if !other.starts_with('-') {
                    return Err(AppError::InvalidArguments(format!(
                        "Unknown CLI option '{flag}'. Run 'barepdf --help' for usage."
                    )));
                }
            }
            Err(AppError::InvalidArguments(format!(
                "Unknown CLI option or subcommand '{other}'. Run 'barepdf --help' for usage."
            )))
        }
    }
}

fn parse_subcommand_args(
    args: &[OsString],
    mut on_flag: impl FnMut(
        &str,
        Option<&str>,
        &[OsString],
        &mut usize,
    ) -> Result<Option<HelpTopic>, AppError>,
    mut on_positional: impl FnMut(&OsString) -> Result<(), AppError>,
) -> Result<Option<HelpTopic>, AppError> {
    let mut after_double_dash = false;
    let mut idx = 0;

    while let Some(arg) = args.get(idx) {
        if !after_double_dash && arg == "--" {
            after_double_dash = true;
            idx += 1;
            continue;
        }
        if !after_double_dash {
            if let Some(raw_flag) = arg.to_str().filter(|s| s.starts_with('-')) {
                let (flag, inline) = split_flag(raw_flag);
                if let Some(topic) = on_flag(flag, inline, args, &mut idx)? {
                    return Ok(Some(topic));
                }
                idx += 1;
                continue;
            }
        }
        on_positional(arg)?;
        idx += 1;
    }
    Ok(None)
}

fn parse_merge(args: &[OsString]) -> Result<CliAction, AppError> {
    let mut inputs = Vec::new();
    let mut output: Option<PathBuf> = None;
    let mut password_env: Option<String> = None;

    if let Some(topic) = parse_subcommand_args(
        args,
        |flag, inline, args, idx| {
            match flag {
                "-h" | "--help" => return Ok(Some(HelpTopic::Merge)),
                "-o" | "--output" => {
                    let val = next_flag_value(args, idx, flag, inline)?;
                    set_once(&mut output, PathBuf::from(val), flag)?;
                }
                "--password-env" => {
                    let val = next_flag_value(args, idx, flag, inline)?;
                    let text = require_utf8(&val, flag)?;
                    set_once(&mut password_env, text.to_owned(), flag)?;
                }
                other => {
                    return Err(AppError::InvalidArguments(format!(
                        "Unknown flag '{other}' for 'merge'. Run 'barepdf merge --help' for usage."
                    )));
                }
            }
            Ok(None)
        },
        |arg| {
            inputs.push(PathBuf::from(arg));
            Ok(())
        },
    )? {
        return Ok(CliAction::Help(topic));
    }

    if inputs.is_empty() {
        return Err(AppError::InvalidArguments(
            "'merge' requires at least one input PDF path".to_owned(),
        ));
    }
    let Some(output) = output else {
        return Err(AppError::InvalidArguments(
            "'merge' requires '-o <out.pdf>'".to_owned(),
        ));
    };

    Ok(CliAction::Execute(CliCommand::Merge {
        inputs,
        output,
        password_env,
    }))
}

fn parse_split(args: &[OsString]) -> Result<CliAction, AppError> {
    let mut input: Option<PathBuf> = None;
    let mut out_dir: Option<PathBuf> = None;
    let mut range_specs: Vec<String> = Vec::new();
    let mut has_ranges_flag = false;
    let mut base_name: Option<String> = None;
    let mut password_env: Option<String> = None;

    if let Some(topic) = parse_subcommand_args(
        args,
        |flag, inline, args, idx| {
            match flag {
                "-h" | "--help" => return Ok(Some(HelpTopic::Split)),
                "--out-dir" => {
                    let val = next_flag_value(args, idx, flag, inline)?;
                    set_once(&mut out_dir, PathBuf::from(val), flag)?;
                }
                "--ranges" => {
                    has_ranges_flag = true;
                    let val = next_flag_value(args, idx, flag, inline)?;
                    let text = require_utf8(&val, flag)?;
                    append_split_ranges(text, &mut range_specs)?;
                }
                "--base-name" => {
                    let val = next_flag_value(args, idx, flag, inline)?;
                    let text = require_utf8(&val, flag)?;
                    if text.trim().is_empty() {
                        return Err(AppError::InvalidArguments(
                            "'--base-name' cannot be empty".to_owned(),
                        ));
                    }
                    set_once(&mut base_name, text.trim().to_owned(), flag)?;
                }
                "--password-env" => {
                    let val = next_flag_value(args, idx, flag, inline)?;
                    let text = require_utf8(&val, flag)?;
                    set_once(&mut password_env, text.to_owned(), flag)?;
                }
                other => {
                    return Err(AppError::InvalidArguments(format!(
                        "Unknown flag '{other}' for 'split'. Run 'barepdf split --help' for usage."
                    )));
                }
            }
            Ok(None)
        },
        |arg| set_single_positional(&mut input, PathBuf::from(arg), "split"),
    )? {
        return Ok(CliAction::Help(topic));
    }

    let Some(input) = input else {
        return Err(AppError::InvalidArguments(
            "'split' requires an input PDF path".to_owned(),
        ));
    };
    let Some(out_dir) = out_dir else {
        return Err(AppError::InvalidArguments(
            "'split' requires '--out-dir <dir>'".to_owned(),
        ));
    };

    let resolved_base = base_name.unwrap_or_else(|| default_base_name(&input));
    let ranges = has_ranges_flag.then_some(range_specs);

    Ok(CliAction::Execute(CliCommand::Split {
        input,
        out_dir,
        ranges,
        base_name: resolved_base,
        password_env,
    }))
}

fn parse_compress(args: &[OsString]) -> Result<CliAction, AppError> {
    let mut input: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut mode: Option<CompressionMode> = None;
    let mut password_env: Option<String> = None;

    if let Some(topic) = parse_subcommand_args(
        args,
        |flag, inline, args, idx| {
            match flag {
                "-h" | "--help" => return Ok(Some(HelpTopic::Compress)),
                "-o" | "--output" => {
                    let val = next_flag_value(args, idx, flag, inline)?;
                    set_once(&mut output, PathBuf::from(val), flag)?;
                }
                "--mode" => {
                    let val = next_flag_value(args, idx, flag, inline)?;
                    let text = require_utf8(&val, flag)?;
                    let parsed = parse_compression_mode(text)?;
                    set_once(&mut mode, parsed, flag)?;
                }
                "--password-env" => {
                    let val = next_flag_value(args, idx, flag, inline)?;
                    let text = require_utf8(&val, flag)?;
                    set_once(&mut password_env, text.to_owned(), flag)?;
                }
                other => {
                    return Err(AppError::InvalidArguments(format!(
                        "Unknown flag '{other}' for 'compress'. Run 'barepdf compress --help' for usage."
                    )));
                }
            }
            Ok(None)
        },
        |arg| set_single_positional(&mut input, PathBuf::from(arg), "compress"),
    )? {
        return Ok(CliAction::Help(topic));
    }

    let Some(input) = input else {
        return Err(AppError::InvalidArguments(
            "'compress' requires an input PDF path".to_owned(),
        ));
    };
    let Some(output) = output else {
        return Err(AppError::InvalidArguments(
            "'compress' requires '-o <out.pdf>'".to_owned(),
        ));
    };

    Ok(CliAction::Execute(CliCommand::Compress {
        input,
        output,
        mode: mode.unwrap_or_default(),
        password_env,
    }))
}

fn parse_convert(args: &[OsString]) -> Result<CliAction, AppError> {
    let mut input: Option<PathBuf> = None;
    let mut format: Option<ConversionFormat> = None;
    let mut out_dir: Option<PathBuf> = None;
    let mut range: Option<String> = None;
    let mut dpi: Option<ConversionDpi> = None;
    let mut password_env: Option<String> = None;

    if let Some(topic) = parse_subcommand_args(
        args,
        |flag, inline, args, idx| {
            match flag {
                "-h" | "--help" => return Ok(Some(HelpTopic::Convert)),
                "--format" => {
                    let val = next_flag_value(args, idx, flag, inline)?;
                    let text = require_utf8(&val, flag)?;
                    let parsed = parse_conversion_format(text)?;
                    set_once(&mut format, parsed, flag)?;
                }
                "--out-dir" => {
                    let val = next_flag_value(args, idx, flag, inline)?;
                    set_once(&mut out_dir, PathBuf::from(val), flag)?;
                }
                "--range" => {
                    let val = next_flag_value(args, idx, flag, inline)?;
                    let text = require_utf8(&val, flag)?;
                    if text.trim().is_empty() {
                        return Err(AppError::InvalidArguments(
                            "'--range' cannot be empty".to_owned(),
                        ));
                    }
                    set_once(&mut range, text.trim().to_owned(), flag)?;
                }
                "--dpi" => {
                    let val = next_flag_value(args, idx, flag, inline)?;
                    let text = require_utf8(&val, flag)?;
                    let parsed = parse_conversion_dpi(text)?;
                    set_once(&mut dpi, parsed, flag)?;
                }
                "--password-env" => {
                    let val = next_flag_value(args, idx, flag, inline)?;
                    let text = require_utf8(&val, flag)?;
                    set_once(&mut password_env, text.to_owned(), flag)?;
                }
                other => {
                    return Err(AppError::InvalidArguments(format!(
                        "Unknown flag '{other}' for 'convert'. Run 'barepdf convert --help' for usage."
                    )));
                }
            }
            Ok(None)
        },
        |arg| set_single_positional(&mut input, PathBuf::from(arg), "convert"),
    )? {
        return Ok(CliAction::Help(topic));
    }

    let Some(input) = input else {
        return Err(AppError::InvalidArguments(
            "'convert' requires an input PDF path".to_owned(),
        ));
    };
    let Some(format) = format else {
        return Err(AppError::InvalidArguments(
            "'convert' requires '--format <txt|md|png|jpeg>'".to_owned(),
        ));
    };
    let Some(out_dir) = out_dir else {
        return Err(AppError::InvalidArguments(
            "'convert' requires '--out-dir <dir>'".to_owned(),
        ));
    };

    Ok(CliAction::Execute(CliCommand::Convert {
        input,
        format,
        out_dir,
        range,
        dpi: dpi.unwrap_or_default(),
        password_env,
    }))
}

fn execute(command: CliCommand) -> Result<(), AppError> {
    match command {
        CliCommand::Merge {
            inputs,
            output,
            password_env,
        } => {
            let password = read_password_env(password_env.as_deref())?;
            let pass_ref = password.as_ref().map(SecretPassword::expose);
            let entries: Vec<PdfOperationInput<'_>> = inputs
                .iter()
                .map(|path| PdfOperationInput::new(path, pass_ref))
                .collect();
            PdfOperations::merge_files_with_context(
                &entries,
                &output,
                OperationContext::default(),
            )?;
            println!("{}", output.display());
            Ok(())
        }
        CliCommand::Split {
            input,
            out_dir,
            ranges,
            base_name,
            password_env,
        } => {
            let password = read_password_env(password_env.as_deref())?;
            let pass_ref = password.as_ref().map(SecretPassword::expose);
            let outputs = match ranges {
                Some(specs) => {
                    let spec_refs: Vec<&str> = specs.iter().map(String::as_str).collect();
                    PdfOperations::split_by_ranges_with_context(
                        &input,
                        &spec_refs,
                        &out_dir,
                        &base_name,
                        pass_ref,
                        OperationContext::default(),
                    )?
                }
                None => PdfOperations::split_into_single_pages_with_context(
                    &input,
                    &out_dir,
                    &base_name,
                    pass_ref,
                    OperationContext::default(),
                )?,
            };
            for path in outputs {
                println!("{}", path.display());
            }
            Ok(())
        }
        CliCommand::Compress {
            input,
            output,
            mode,
            password_env,
        } => {
            let password = read_password_env(password_env.as_deref())?;
            let report = PdfOperations::compress_pdf_with_context(
                &input,
                mode,
                &output,
                password.as_ref().map(SecretPassword::expose),
                OperationContext::default(),
            )?;
            println!(
                "{} ({} -> {} bytes, {:.1}% saved)",
                output.display(),
                report.original_bytes,
                report.compressed_bytes,
                report.saved_percent
            );
            Ok(())
        }
        CliCommand::Convert {
            input,
            format,
            out_dir,
            range,
            dpi,
            password_env,
        } => execute_convert(
            input,
            format,
            out_dir,
            range.as_deref(),
            dpi,
            password_env.as_deref(),
        ),
    }
}

fn execute_convert(
    input: PathBuf,
    format: ConversionFormat,
    out_dir: PathBuf,
    range: Option<&str>,
    dpi: ConversionDpi,
    password_env: Option<&str>,
) -> Result<(), AppError> {
    let mut password = read_password_env(password_env)?;
    if !input.is_file() {
        return Err(PdfError::FileNotFound(input.display().to_string()).into());
    }
    let backend = PdfiumEngine::new()?;
    let page_count = backend
        .open_path(&input, password.as_ref().map(SecretPassword::expose))?
        .page_count()?;
    let pages = match range {
        None => (0..page_count.get())
            .map(PageIndex::try_from_raw)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|err| PdfError::InvalidPdf {
                source: std::sync::Arc::new(err),
            })?,
        Some(spec) => {
            PageRangeSelection::parse(spec, page_count).map_err(|err| PdfError::InvalidPdf {
                source: std::sync::Arc::new(err),
            })?
        }
    };
    let mut request = ConversionRequest::new(input, out_dir, pages, format).with_dpi(dpi);
    if let Some(secret) = password.as_mut() {
        request = request.with_password(JobPassword::new(secret.expose()));
        secret.clear();
    }
    let encoder = PlatformImageEncoder;
    let report = convert_pdf_with_progress(&backend, Some(&encoder), request, None)?;
    println!("{}", report.output_directory.display());
    Ok(())
}

fn split_flag(arg: &str) -> (&str, Option<&str>) {
    match arg.split_once('=') {
        Some((name, value)) => (name, Some(value)),
        None => (arg, None),
    }
}

fn next_flag_value(
    args: &[OsString],
    idx: &mut usize,
    flag: &str,
    inline: Option<&str>,
) -> Result<OsString, AppError> {
    if let Some(value) = inline {
        if value.is_empty() {
            return Err(AppError::InvalidArguments(format!(
                "Empty value for '{flag}'"
            )));
        }
        return Ok(OsString::from(value));
    }
    let next = idx.saturating_add(1);
    let Some(value) = args.get(next) else {
        return Err(AppError::InvalidArguments(format!(
            "Missing value for '{flag}'"
        )));
    };
    if value.is_empty() {
        return Err(AppError::InvalidArguments(format!(
            "Empty value for '{flag}'"
        )));
    }
    *idx = next;
    Ok(value.clone())
}

fn require_utf8<'a>(value: &'a OsStr, flag: &str) -> Result<&'a str, AppError> {
    value.to_str().ok_or_else(|| {
        AppError::InvalidArguments(format!("Value for '{flag}' must be valid UTF-8"))
    })
}

fn set_once<T>(slot: &mut Option<T>, value: T, flag: &str) -> Result<(), AppError> {
    if slot.is_some() {
        return Err(AppError::InvalidArguments(format!(
            "Flag '{flag}' cannot be specified more than once"
        )));
    }
    *slot = Some(value);
    Ok(())
}

fn set_single_positional(
    slot: &mut Option<PathBuf>,
    value: PathBuf,
    subcommand: &str,
) -> Result<(), AppError> {
    if slot.is_some() {
        return Err(AppError::InvalidArguments(format!(
            "'{subcommand}' accepts a single input PDF path"
        )));
    }
    *slot = Some(value);
    Ok(())
}

fn append_split_ranges(raw: &str, out: &mut Vec<String>) -> Result<(), AppError> {
    for part in raw.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            return Err(AppError::InvalidArguments(
                "'--ranges' contains an empty range specification".to_owned(),
            ));
        }
        out.push(trimmed.to_owned());
    }
    if out.is_empty() {
        return Err(AppError::InvalidArguments(
            "'--ranges' requires at least one range specification".to_owned(),
        ));
    }
    Ok(())
}

fn default_base_name(input: &Path) -> String {
    input
        .file_stem()
        .and_then(|stem| stem.to_str())
        .map(str::trim)
        .filter(|stem| !stem.is_empty())
        .unwrap_or("document")
        .to_owned()
}

fn parse_compression_mode(value: &str) -> Result<CompressionMode, AppError> {
    if value.eq_ignore_ascii_case("light") {
        Ok(CompressionMode::LosslessLight)
    } else if value.eq_ignore_ascii_case("balanced") {
        Ok(CompressionMode::Balanced)
    } else if value.eq_ignore_ascii_case("maximum") {
        Ok(CompressionMode::Maximum)
    } else {
        Err(AppError::InvalidArguments(format!(
            "Invalid '--mode' value '{value}'; expected one of: light, balanced, maximum"
        )))
    }
}

fn parse_conversion_format(value: &str) -> Result<ConversionFormat, AppError> {
    if value.eq_ignore_ascii_case("txt") || value.eq_ignore_ascii_case("text") {
        Ok(ConversionFormat::Text)
    } else if value.eq_ignore_ascii_case("md") || value.eq_ignore_ascii_case("markdown") {
        Ok(ConversionFormat::Markdown)
    } else if value.eq_ignore_ascii_case("png") {
        Ok(ConversionFormat::Png)
    } else if value.eq_ignore_ascii_case("jpeg") || value.eq_ignore_ascii_case("jpg") {
        Ok(ConversionFormat::Jpeg)
    } else if value.eq_ignore_ascii_case("html") {
        Err(AppError::InvalidArguments(
            "Unsupported conversion format 'html'; supported formats: txt, md, png, jpeg"
                .to_owned(),
        ))
    } else {
        Err(AppError::InvalidArguments(format!(
            "Invalid '--format' value '{value}'; expected one of: txt, md, png, jpeg"
        )))
    }
}

fn parse_conversion_dpi(value: &str) -> Result<ConversionDpi, AppError> {
    match value.trim() {
        "150" => Ok(ConversionDpi::Dpi150),
        "300" => Ok(ConversionDpi::Dpi300),
        other => Err(AppError::InvalidArguments(format!(
            "Invalid '--dpi' value '{other}'; expected 150 or 300"
        ))),
    }
}

fn validate_password_value(name: &str, value: String) -> Result<SecretPassword, AppError> {
    // Wrap immediately in `SecretPassword` (`ZeroizeOnDrop`) so rejected values are zeroized before returning.
    // Note: `apps/barepdf/Cargo.toml` does not depend on `zeroize` directly (outside this scope),
    // so `SecretPassword` provides the crate's zeroizing buffer guarantee.
    let mut secret = SecretPassword::new(value);
    if secret.expose().len() > barepdf_core::MAX_PASSWORD_BYTES
        || secret.expose().as_bytes().contains(&0)
    {
        secret.clear();
        return Err(AppError::InvalidArguments(format!(
            "Password environment variable '{name}' exceeds limit or contains NUL"
        )));
    }
    Ok(secret)
}

fn parse_password_os_value(name: &str, raw: OsString) -> Result<SecretPassword, AppError> {
    match raw.into_string() {
        Ok(value) => validate_password_value(name, value),
        Err(non_utf8) => {
            let mut bytes = non_utf8.into_encoded_bytes();
            bytes.fill(0);
            std::hint::black_box(&bytes);
            Err(AppError::InvalidArguments(format!(
                "Password environment variable '{name}' is not valid UTF-8"
            )))
        }
    }
}

fn read_password_env(var_name: Option<&str>) -> Result<Option<SecretPassword>, AppError> {
    let Some(name) = var_name else {
        return Ok(None);
    };
    let Some(raw) = std::env::var_os(name) else {
        return Err(AppError::InvalidArguments(format!(
            "Password environment variable '{name}' is not set"
        )));
    };
    parse_password_os_value(name, raw).map(Some)
}

const fn help_text(topic: HelpTopic) -> &'static str {
    match topic {
        HelpTopic::Root => "\
BarePDF headless CLI

Usage:
  barepdf [file.pdf]
  barepdf --smoke-test
  barepdf <subcommand> [options]

Subcommands:
  merge     Merge multiple PDFs into one output PDF
  split     Split a PDF into single pages or page ranges
  compress  Compress a PDF with light, balanced, or maximum preset
  convert   Convert PDF pages to txt, md, png, or jpeg

Run 'barepdf <subcommand> --help' for subcommand options.",
        HelpTopic::Merge => "\
Usage:
  barepdf merge <in1.pdf> [<in2.pdf> ...] -o <out.pdf> [--password-env <ENV_VAR>]",
        HelpTopic::Split => "\
Usage:
  barepdf split <in.pdf> --out-dir <dir> [--ranges <spec1,spec2,...>] [--base-name <name>] [--password-env <ENV_VAR>]",
        HelpTopic::Compress => "\
Usage:
  barepdf compress <in.pdf> -o <out.pdf> [--mode light|balanced|maximum] [--password-env <ENV_VAR>]",
        HelpTopic::Convert => "\
Usage:
  barepdf convert <in.pdf> --format txt|md|png|jpeg --out-dir <dir> [--range <spec>] [--dpi <150|300>] [--password-env <ENV_VAR>]",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os_vec(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn should_handle_args_routes_cli_and_preserves_gui_file_open() {
        assert!(!should_handle_args(&[]));
        assert!(!should_handle_args(&os_vec(&["sample.pdf"])));
        assert!(!should_handle_args(&os_vec(&["--log"])));
        assert!(!should_handle_args(&os_vec(&["--log", "sample.pdf"])));
        assert!(!should_handle_args(&os_vec(&["--smoke-test"])));
        assert!(!should_handle_args(&os_vec(&[
            "--",
            "sample.pdf",
            "--not-a-flag"
        ])));
        assert!(!should_handle_args(&os_vec(&[
            "sample.pdf",
            "--",
            "--not-a-flag"
        ])));

        assert!(should_handle_args(&os_vec(&["--help"])));
        assert!(should_handle_args(&os_vec(&["-h"])));
        assert!(should_handle_args(&os_vec(&["merge"])));
        assert!(should_handle_args(&os_vec(&["split"])));
        assert!(should_handle_args(&os_vec(&["compress"])));
        assert!(should_handle_args(&os_vec(&["convert"])));
        assert!(should_handle_args(&os_vec(&["--unknown-flag"])));
        assert!(should_handle_args(&os_vec(&["sample.pdf", "--bogus"])));
        let err =
            parse_args(&os_vec(&["sample.pdf", "--bogus"])).expect_err("trailing unknown flag");
        assert!(err.to_string().contains("--bogus"));
    }

    #[test]
    fn parse_merge_accepts_multiple_inputs_and_password_env() {
        let action = parse_args(&os_vec(&[
            "merge",
            "a.pdf",
            "b.pdf",
            "-o",
            "out.pdf",
            "--password-env",
            "PDF_PW",
        ]))
        .expect("merge args parse");
        assert_eq!(
            action,
            CliAction::Execute(CliCommand::Merge {
                inputs: vec![PathBuf::from("a.pdf"), PathBuf::from("b.pdf")],
                output: PathBuf::from("out.pdf"),
                password_env: Some("PDF_PW".to_owned()),
            })
        );
    }

    #[test]
    fn parse_split_supports_single_page_and_ranges_modes() {
        let single = parse_args(&os_vec(&["split", "doc.pdf", "--out-dir", "out"]))
            .expect("single-page split parses");
        assert_eq!(
            single,
            CliAction::Execute(CliCommand::Split {
                input: PathBuf::from("doc.pdf"),
                out_dir: PathBuf::from("out"),
                ranges: None,
                base_name: "doc".to_owned(),
                password_env: None,
            })
        );

        let ranged = parse_args(&os_vec(&[
            "split",
            "doc.pdf",
            "--ranges=1-2,3-4",
            "--out-dir",
            "out",
            "--base-name",
            "part",
        ]))
        .expect("ranged split parses");
        assert_eq!(
            ranged,
            CliAction::Execute(CliCommand::Split {
                input: PathBuf::from("doc.pdf"),
                out_dir: PathBuf::from("out"),
                ranges: Some(vec!["1-2".to_owned(), "3-4".to_owned()]),
                base_name: "part".to_owned(),
                password_env: None,
            })
        );
    }

    #[test]
    fn parse_compress_defaults_to_balanced_and_parses_presets() {
        let default_cmd = parse_args(&os_vec(&["compress", "in.pdf", "-o", "out.pdf"]))
            .expect("default compress parses");
        assert_eq!(
            default_cmd,
            CliAction::Execute(CliCommand::Compress {
                input: PathBuf::from("in.pdf"),
                output: PathBuf::from("out.pdf"),
                mode: CompressionMode::Balanced,
                password_env: None,
            })
        );

        let max_cmd = parse_args(&os_vec(&[
            "compress", "in.pdf", "-o", "out.pdf", "--mode", "maximum",
        ]))
        .expect("maximum compress parses");
        assert_eq!(
            max_cmd,
            CliAction::Execute(CliCommand::Compress {
                input: PathBuf::from("in.pdf"),
                output: PathBuf::from("out.pdf"),
                mode: CompressionMode::Maximum,
                password_env: None,
            })
        );
    }

    #[test]
    fn parse_convert_parses_format_range_and_dpi() {
        let cmd = parse_args(&os_vec(&[
            "convert",
            "in.pdf",
            "--format",
            "png",
            "--out-dir",
            "out",
            "--range",
            "1-2",
            "--dpi",
            "150",
        ]))
        .expect("convert parses");
        assert_eq!(
            cmd,
            CliAction::Execute(CliCommand::Convert {
                input: PathBuf::from("in.pdf"),
                format: ConversionFormat::Png,
                out_dir: PathBuf::from("out"),
                range: Some("1-2".to_owned()),
                dpi: ConversionDpi::Dpi150,
                password_env: None,
            })
        );
    }

    #[test]
    fn invalid_arguments_map_to_exit_code_2() {
        let cases: &[&[&str]] = &[
            &["--bogus"],
            &["merge", "-o", "out.pdf"],
            &["merge", "in.pdf"],
            &["merge", "in.pdf", "-o"],
            &["split", "in.pdf"],
            &["split", "in.pdf", "--out-dir", "out", "--ranges", "1-2,"],
            &["compress", "in.pdf", "-o", "out.pdf", "--mode", "ultra"],
            &["convert", "in.pdf", "--out-dir", "out", "--format", "html"],
            &[
                "convert",
                "in.pdf",
                "--out-dir",
                "out",
                "--format",
                "txt",
                "--dpi",
                "600",
            ],
        ];

        for args in cases {
            let err = parse_args(&os_vec(args)).expect_err("expected invalid argument error");
            assert_eq!(
                err.exit_code(),
                std::process::ExitCode::from(2),
                "unexpected exit code for {args:?}: {err}"
            );
        }
    }

    #[test]
    fn help_flag_returns_help_action() {
        assert_eq!(
            parse_args(&os_vec(&["--help"])).expect("root help"),
            CliAction::Help(HelpTopic::Root)
        );
        assert_eq!(
            parse_args(&os_vec(&["convert", "-h"])).expect("convert help"),
            CliAction::Help(HelpTopic::Convert)
        );
    }

    #[test]
    fn validate_password_value_enforces_max_bytes_and_rejects_nul() {
        let at_limit = "a".repeat(barepdf_core::MAX_PASSWORD_BYTES);
        assert!(validate_password_value("PW", at_limit).is_ok());

        let over_limit = "a".repeat(barepdf_core::MAX_PASSWORD_BYTES + 1);
        let err = validate_password_value("PW", over_limit).expect_err("oversized must fail");
        assert_eq!(err.exit_code(), std::process::ExitCode::from(2));

        let with_nul = "abc\0def".to_owned();
        let nul_err = validate_password_value("PW", with_nul).expect_err("NUL must fail");
        assert_eq!(nul_err.exit_code(), std::process::ExitCode::from(2));
    }
}
