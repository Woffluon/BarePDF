use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use barepdf_pdf::{PdfBackend, PdfiumEngine};
use tempfile::tempdir;

fn barepdf_bin() -> &'static str {
    env!("CARGO_BIN_EXE_barepdf")
}

fn run_cli_cmd(args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(barepdf_bin());
    cmd.args(args);
    for (key, value) in envs {
        cmd.env(key, value);
    }
    cmd.output().expect("execute barepdf CLI subprocess")
}

fn exit_code(output: &Output) -> Option<i32> {
    output.status.code()
}

fn build_text_pdf(page_texts: &[&str]) -> Vec<u8> {
    assert!(!page_texts.is_empty(), "need at least one page");
    let page_count = page_texts.len();
    let total_objects = 3 + page_count * 2;
    let mut objects: Vec<(usize, String)> = Vec::with_capacity(total_objects);

    objects.push((1, "<< /Type /Catalog /Pages 2 0 R >>".to_owned()));

    let kids: Vec<String> = (0..page_count)
        .map(|i| format!("{} 0 R", 4 + i * 2))
        .collect();
    objects.push((
        2,
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            page_count
        ),
    ));

    objects.push((
        3,
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
    ));

    for (i, text) in page_texts.iter().enumerate() {
        let page_id = 4 + i * 2;
        let content_id = 5 + i * 2;
        objects.push((
            page_id,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] \
                 /Resources << /Font << /F1 3 0 R >> >> /Contents {content_id} 0 R >>"
            ),
        ));
        let escaped = text
            .replace('\\', "\\\\")
            .replace('(', "\\(")
            .replace(')', "\\)");
        let stream = format!("BT /F1 12 Tf 36 250 Td ({escaped}) Tj ET");
        objects.push((
            content_id,
            format!(
                "<< /Length {} >>\nstream\n{stream}\nendstream",
                stream.len()
            ),
        ));
    }

    let mut bytes = Vec::from(b"%PDF-1.4\n".as_slice());
    let mut offsets = Vec::with_capacity(total_objects);
    for (id, body) in &objects {
        offsets.push(bytes.len());
        bytes.extend_from_slice(format!("{id} 0 obj\n{body}\nendobj\n").as_bytes());
    }

    let xref_offset = bytes.len();
    bytes.extend_from_slice(format!("xref\n0 {}\n", total_objects + 1).as_bytes());
    bytes.extend_from_slice(b"0000000000 65535 f \n");
    for offset in offsets {
        bytes.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    bytes.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
            total_objects + 1
        )
        .as_bytes(),
    );
    bytes
}

fn write_text_pdf(path: &Path, page_texts: &[&str]) {
    fs::write(path, build_text_pdf(page_texts)).expect("write test PDF");
}

fn write_encrypted_pdf(path: &Path) {
    const PDF_B64: &str = "JVBERi0xLjMKJeLjz9MKMSAwIG9iago8PAovUHJvZHVjZXIgPDhjOGU0MjU5ZDc+Cj4+CmVuZG9iagoyIDAgb2JqCjw8Ci9UeXBlIC9QYWdlcwovQ291bnQgMQovS2lkcyBbIDQgMCBSIF0KPj4KZW5kb2JqCjMgMCBvYmoKPDwKL1R5cGUgL0NhdGFsb2cKL1BhZ2VzIDIgMCBSCj4+CmVuZG9iago0IDAgb2JqCjw8Ci9UeXBlIC9QYWdlCi9SZXNvdXJjZXMgPDwKPj4KL01lZGlhQm94IFsgMC4wIDAuMCA3MiA3MiBdCi9QYXJlbnQgMiAwIFIKPj4KZW5kb2JqCjUgMCBvYmoKPDwKL1YgMgovUiAzCi9MZW5ndGggMTI4Ci9QIDQyOTQ5NjcyOTIKL0ZpbHRlciAvU3RhbmRhcmQKL08gPDBjYzhjMzkyODQ4YzY0NTA5YTc1Zjk2ZjkwOTQ0MDk4NTZiNWJmYTRlMjA2ZDM5ZjNkYTQ3NjZkMzVhNDQzZTA+Ci9VIDwwMWQ5M2FhOGRhODk2ZDdmNmFkYjJlNmVhYTNlZjlmMDI4YmY0ZTVlNGU3NThhNDE2NDAwNGU1NmZmZmEwMTA4Pgo+PgplbmRvYmoKeHJlZgowIDYKMDAwMDAwMDAwMCA2NTUzNSBmIAowMDAwMDAwMDE1IDAwMDAwIG4gCjAwMDAwMDAwNTkgMDAwMDAgbiAKMDAwMDAwMDExOCAwMDAwMCBuIAowMDAwMDAwMTY3IDAwMDAwIG4gCjAwMDAwMDAyNTkgMDAwMDAgbiAKdHJhaWxlcgo8PAovU2l6ZSA2Ci9Sb290IDMgMCBSCi9JbmZvIDEgMCBSCi9JRCBbIDw2NDY2NjM2MTY2MzUzNDMyMzczOTMwMzMzMjMwMzY2NDY0MzEzMTM0MzQzMTY0MzA2MjM1NjI2MTM5MzYzMTYyPiA8NjQ2NjM2MTY2MzUzNDMyMzczOTMwMzMzMjMwMzY2NDY0MzEzMTM0MzQzMTY0MzA2MjM1NjI2MTM5MzYzMTYyPiBdCi9FbmNyeXB0IDUgMCBSCj4+CnN0YXJ0eHJlZgo0NzQKJSVFT0YK";
    let mut bytes = Vec::with_capacity(PDF_B64.len() * 3 / 4);
    let mut acc = 0_u32;
    let mut bits = 0_u8;
    for b in PDF_B64.bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => continue,
        };
        acc = (acc << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push(u8::try_from((acc >> bits) & 0xFF).unwrap_or(0));
            acc &= (1_u32 << bits) - 1;
        }
    }
    fs::write(path, bytes).expect("write encrypted PDF fixture");
}

fn pdf_page_count(path: &Path) -> u32 {
    let engine = PdfiumEngine::new().expect("init PDFium engine");
    engine
        .open_path(path, None)
        .expect("open output PDF")
        .page_count()
        .expect("read page count")
        .get()
}

#[test]
fn cli_merge_combines_pdfs_headlessly() {
    let dir = tempdir().expect("tempdir");
    let in1 = dir.path().join("one.pdf");
    let in2 = dir.path().join("two.pdf");
    let out = dir.path().join("merged.pdf");
    write_text_pdf(&in1, &["Page 1A", "Page 2A"]);
    write_text_pdf(&in2, &["Page 1B"]);

    let in1_str = in1.to_str().expect("utf8 path");
    let in2_str = in2.to_str().expect("utf8 path");
    let out_str = out.to_str().expect("utf8 path");

    let output = run_cli_cmd(&["merge", in1_str, in2_str, "-o", out_str], &[]);
    assert_eq!(
        exit_code(&output),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(out.is_file(), "merged output PDF should exist");
    assert_eq!(pdf_page_count(&out), 3);
}

#[test]
fn cli_split_ranges_and_single_pages_work_headlessly() {
    let dir = tempdir().expect("tempdir");
    let input = dir.path().join("four.pdf");
    let ranged_dir = dir.path().join("ranged");
    let single_dir = dir.path().join("single");
    fs::create_dir_all(&ranged_dir).expect("create ranged dir");
    fs::create_dir_all(&single_dir).expect("create single dir");
    write_text_pdf(&input, &["P1", "P2", "P3", "P4"]);

    let input_str = input.to_str().expect("utf8 path");
    let ranged_str = ranged_dir.to_str().expect("utf8 path");
    let single_str = single_dir.to_str().expect("utf8 path");

    let ranged_out = run_cli_cmd(
        &[
            "split",
            input_str,
            "--ranges",
            "1-2,3-4",
            "--out-dir",
            ranged_str,
            "--base-name",
            "chunk",
        ],
        &[],
    );
    assert_eq!(
        exit_code(&ranged_out),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&ranged_out.stderr)
    );
    let part1 = ranged_dir.join("chunk_part_001.pdf");
    let part2 = ranged_dir.join("chunk_part_002.pdf");
    assert!(part1.is_file());
    assert!(part2.is_file());
    assert_eq!(pdf_page_count(&part1), 2);
    assert_eq!(pdf_page_count(&part2), 2);

    let single_out = run_cli_cmd(&["split", input_str, "--out-dir", single_str], &[]);
    assert_eq!(
        exit_code(&single_out),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&single_out.stderr)
    );
    let mut single_files: Vec<PathBuf> = fs::read_dir(&single_dir)
        .expect("read single dir")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    single_files.sort();
    assert_eq!(single_files.len(), 4);
}

#[test]
fn cli_compress_creates_valid_pdf() {
    let dir = tempdir().expect("tempdir");
    let input = dir.path().join("source.pdf");
    let output = dir.path().join("compressed.pdf");
    write_text_pdf(&input, &["Compressible Page 1", "Compressible Page 2"]);

    let input_str = input.to_str().expect("utf8 path");
    let out_str = output.to_str().expect("utf8 path");

    let res = run_cli_cmd(
        &["compress", input_str, "-o", out_str, "--mode", "balanced"],
        &[],
    );
    assert_eq!(
        exit_code(&res),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&res.stderr)
    );
    assert!(output.is_file());
    assert_eq!(pdf_page_count(&output), 2);
}

#[test]
fn cli_convert_txt_extracts_text_headlessly() {
    let dir = tempdir().expect("tempdir");
    let input = dir.path().join("notes.pdf");
    let out_dir = dir.path().join("converted");
    fs::create_dir_all(&out_dir).expect("create out dir");
    write_text_pdf(&input, &["Hello BarePDF CLI", "Second Page Text"]);

    let input_str = input.to_str().expect("utf8 path");
    let out_dir_str = out_dir.to_str().expect("utf8 path");

    let res = run_cli_cmd(
        &[
            "convert",
            input_str,
            "--format",
            "txt",
            "--out-dir",
            out_dir_str,
            "--range",
            "1",
        ],
        &[],
    );
    assert_eq!(
        exit_code(&res),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&res.stderr)
    );

    let published_dir = PathBuf::from(String::from_utf8_lossy(&res.stdout).trim());
    let txt_path = published_dir.join("converted.txt");
    assert!(
        txt_path.is_file(),
        "expected converted.txt at {}",
        txt_path.display()
    );
    let content = fs::read_to_string(&txt_path).expect("read converted.txt");
    assert!(content.contains("Hello BarePDF CLI"), "got: {content}");
    assert!(
        !content.contains("Second Page Text"),
        "range 1 should exclude page 2"
    );
}

#[test]
fn cli_invalid_arguments_exit_with_code_2() {
    let dir = tempdir().expect("tempdir");
    let out_str = dir.path().join("out.pdf");
    let out_s = out_str.to_str().expect("utf8 path");

    let bad_flag = run_cli_cmd(&["--not-a-flag"], &[]);
    assert_eq!(exit_code(&bad_flag), Some(2));

    let missing_out = run_cli_cmd(&["merge", "a.pdf"], &[]);
    assert_eq!(exit_code(&missing_out), Some(2));

    let bad_mode = run_cli_cmd(
        &["compress", "a.pdf", "-o", out_s, "--mode", "extreme"],
        &[],
    );
    assert_eq!(exit_code(&bad_mode), Some(2));

    let bad_fmt = run_cli_cmd(
        &["convert", "a.pdf", "--format", "html", "--out-dir", "."],
        &[],
    );
    assert_eq!(exit_code(&bad_fmt), Some(2));
}

#[test]
fn cli_missing_file_exits_with_code_1() {
    let dir = tempdir().expect("tempdir");
    let missing = dir.path().join("does-not-exist.pdf");
    let out = dir.path().join("out.pdf");

    let missing_s = missing.to_str().expect("utf8 path");
    let out_s = out.to_str().expect("utf8 path");

    let res = run_cli_cmd(&["compress", missing_s, "-o", out_s], &[]);
    assert_eq!(exit_code(&res), Some(1));
    assert!(!out.exists());
}

#[test]
fn cli_password_env_unlocks_encrypted_pdf_and_handles_invalid_secret() {
    let dir = tempdir().expect("tempdir");
    let encrypted = dir.path().join("encrypted.pdf");
    let out = dir.path().join("unlocked-compressed.pdf");
    write_encrypted_pdf(&encrypted);

    let enc_s = encrypted.to_str().expect("utf8 path");
    let out_s = out.to_str().expect("utf8 path");

    let no_pw = run_cli_cmd(&["compress", enc_s, "-o", out_s], &[]);
    assert_eq!(exit_code(&no_pw), Some(1));

    let wrong_pw = run_cli_cmd(
        &[
            "compress",
            enc_s,
            "-o",
            out_s,
            "--password-env",
            "BAREPDF_TEST_PW",
        ],
        &[("BAREPDF_TEST_PW", "wrong-password")],
    );
    assert_eq!(exit_code(&wrong_pw), Some(1));

    let unset_env = run_cli_cmd(
        &[
            "compress",
            enc_s,
            "-o",
            out_s,
            "--password-env",
            "BAREPDF_MISSING_ENV_VAR_XYZ",
        ],
        &[],
    );
    assert_eq!(exit_code(&unset_env), Some(2));

    let right_pw = run_cli_cmd(
        &[
            "compress",
            enc_s,
            "-o",
            out_s,
            "--password-env",
            "BAREPDF_TEST_PW",
        ],
        &[("BAREPDF_TEST_PW", "right-password")],
    );
    assert_eq!(
        exit_code(&right_pw),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&right_pw.stderr)
    );
    assert!(out.is_file());
    assert_eq!(pdf_page_count(&out), 1);
}

#[test]
fn cli_password_env_rejects_oversized_password_with_exit_code_2() {
    let dir = tempdir().expect("tempdir");
    let encrypted = dir.path().join("encrypted.pdf");
    let out = dir.path().join("out.pdf");
    write_encrypted_pdf(&encrypted);

    let enc_s = encrypted.to_str().expect("utf8 path");
    let out_s = out.to_str().expect("utf8 path");
    let oversized = "x".repeat(barepdf_core::MAX_PASSWORD_BYTES + 1);

    let res = run_cli_cmd(
        &[
            "compress",
            enc_s,
            "-o",
            out_s,
            "--password-env",
            "BAREPDF_OVERSIZED_PW",
        ],
        &[("BAREPDF_OVERSIZED_PW", &oversized)],
    );
    assert_eq!(exit_code(&res), Some(2));
    assert!(!out.exists());
}
