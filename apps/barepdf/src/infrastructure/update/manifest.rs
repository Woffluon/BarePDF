use super::transport::{get_with_redirects_with_tag, RequestTarget};
use super::{UpdateFailure, CURRENT_VERSION};
use ed25519_dalek::{Signature, VerifyingKey};
use semver::Version;
use serde::Deserialize;
use std::io::Read;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;
use ureq::Agent;

pub(crate) const METADATA_URL: &str =
    "https://github.com/Woffluon/BarePDF/releases/latest/download/latest.json";
#[cfg(test)]
pub(crate) const METADATA_SIGNATURE_URL: &str =
    "https://github.com/Woffluon/BarePDF/releases/latest/download/latest.json.sig";

const MAX_METADATA_BYTES: u64 = 64 * 1024;
// Read one extra byte, then enforce the inclusive application limit explicitly.
const METADATA_READ_LIMIT: u64 = MAX_METADATA_BYTES + 1;
// `ureq` probes for EOF at its configured limit, so its guard needs one additional byte.
const METADATA_UREQ_LIMIT: u64 = METADATA_READ_LIMIT + 1;
const MAX_SIGNATURE_BYTES: u64 = 64;
const SIGNATURE_READ_LIMIT: u64 = MAX_SIGNATURE_BYTES + 1;
const SIGNATURE_UREQ_LIMIT: u64 = SIGNATURE_READ_LIMIT + 1;
const BODY_READ_CHUNK_BYTES: usize = 8 * 1024;
const MAX_INSTALLER_BYTES: u64 = 256 * 1024 * 1024;
const METADATA_TIMEOUT: Duration = Duration::from_secs(30);
const UPDATE_PUBLIC_KEY_HEX: &str = include_str!("../../../../../assets/update-public-key.hex");

#[derive(Debug, PartialEq, Eq)]
struct VerifiedUpdateInner {
    version: String,
    release_url: String,
    release_notes: String,
    installer_url: String,
    installer_sha256: String,
    installer_size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VerifiedUpdate(Arc<VerifiedUpdateInner>);

impl VerifiedUpdate {
    pub(crate) fn version(&self) -> &str {
        &self.0.version
    }

    pub(crate) fn release_url(&self) -> &str {
        &self.0.release_url
    }

    pub(crate) fn release_notes(&self) -> &str {
        &self.0.release_notes
    }

    pub(super) fn installer_url(&self) -> &str {
        &self.0.installer_url
    }

    pub(super) fn installer_sha256(&self) -> &str {
        &self.0.installer_sha256
    }

    pub(super) fn installer_size(&self) -> u64 {
        self.0.installer_size
    }

    #[cfg(test)]
    pub(crate) fn for_test(version: &str, installer_sha256: String, installer_size: u64) -> Self {
        #[cfg(target_os = "linux")]
        let installer_url = format!(
            "https://github.com/Woffluon/BarePDF/releases/download/v{version}/barepdf_{version}_amd64.deb"
        );
        #[cfg(not(target_os = "linux"))]
        let installer_url = format!(
            "https://github.com/Woffluon/BarePDF/releases/download/v{version}/BarePDF-Setup-x64-v{version}.exe"
        );
        Self(Arc::new(VerifiedUpdateInner {
            version: version.to_owned(),
            release_url: format!("https://github.com/Woffluon/BarePDF/releases/tag/v{version}"),
            release_notes: String::new(),
            installer_url,
            installer_sha256,
            installer_size,
        }))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateManifest {
    schema_version: u32,
    version: String,
    release_url: String,
    #[serde(default)]
    release_notes: String,
    #[serde(default)]
    expires_at: Option<u64>,
    #[cfg_attr(not(windows), allow(dead_code))]
    installer: InstallerManifest,
    #[serde(default)]
    #[allow(dead_code)]
    deb: Option<InstallerManifest>,
}

#[derive(Deserialize)]
struct InstallerManifest {
    url: String,
    sha256: String,
    size: u64,
}

pub(crate) fn check_not_rollback(
    candidate_version: &str,
    last_seen_version: Option<&str>,
) -> Result<Version, UpdateFailure> {
    let candidate = Version::parse(candidate_version).map_err(|source| UpdateFailure::Version {
        operation: "Invalid release version",
        source,
    })?;
    if let Some(last_seen_raw) = last_seen_version {
        if let Ok(last_seen) = Version::parse(last_seen_raw) {
            if candidate < last_seen {
                return Err(UpdateFailure::Rejected("Update version rollback detected"));
            }
        }
    }
    Ok(candidate)
}

pub(super) fn check_for_update(
    agent: &Agent,
    cancelled: &AtomicBool,
    last_seen_version: Option<&str>,
) -> Result<Option<VerifiedUpdate>, UpdateFailure> {
    let (mut response, _manifest_url, manifest_tag) = get_with_redirects_with_tag(
        agent,
        METADATA_URL,
        RequestTarget::Metadata,
        METADATA_TIMEOUT,
        cancelled,
    )?;
    let manifest_content_length = response_content_length(&response);
    let mut reader = response
        .body_mut()
        .with_config()
        .limit(METADATA_UREQ_LIMIT)
        .reader();
    let manifest = read_capped_body(
        &mut reader,
        METADATA_READ_LIMIT,
        manifest_content_length,
        cancelled,
        "Update metadata body could not be read",
    )?;
    validate_metadata_size(&manifest)?;
    super::transport::check_cancelled(cancelled)?;

    let Some(manifest_tag) = manifest_tag else {
        return Err(UpdateFailure::Rejected(
            "Update metadata release tag could not be determined",
        ));
    };
    let signature_url = format!(
        "https://github.com/Woffluon/BarePDF/releases/download/{manifest_tag}/latest.json.sig"
    );

    let (mut signature_response, _signature_url_final, signature_tag) =
        get_with_redirects_with_tag(
            agent,
            &signature_url,
            RequestTarget::Metadata,
            METADATA_TIMEOUT,
            cancelled,
        )?;

    validate_manifest_signature_tags(Some(&manifest_tag), signature_tag.as_deref())?;

    let signature_content_length = response_content_length(&signature_response);
    let mut reader = signature_response
        .body_mut()
        .with_config()
        .limit(SIGNATURE_UREQ_LIMIT)
        .reader();
    let signature = read_capped_body(
        &mut reader,
        SIGNATURE_READ_LIMIT,
        signature_content_length,
        cancelled,
        "Update signature body could not be read",
    )?;
    super::transport::check_cancelled(cancelled)?;
    let update = verify_then_parse_manifest(&manifest, &signature, CURRENT_VERSION)?;
    if let Some(verified) = update.as_ref() {
        let expected_tag = format!("v{}", verified.version());
        if manifest_tag != expected_tag {
            return Err(UpdateFailure::Rejected(
                "Update metadata release tag does not match manifest version",
            ));
        }
        check_not_rollback(verified.version(), last_seen_version)?;
    }
    Ok(update)
}

fn validate_manifest_signature_tags<'a>(
    manifest_tag: Option<&'a str>,
    signature_tag: Option<&str>,
) -> Result<&'a str, UpdateFailure> {
    let Some(tag1) = manifest_tag else {
        return Err(UpdateFailure::Rejected(
            "Update metadata release tag could not be determined",
        ));
    };
    let Some(tag2) = signature_tag else {
        return Err(UpdateFailure::Rejected(
            "Update signature release tag could not be determined",
        ));
    };
    if tag1 != tag2 {
        return Err(UpdateFailure::Rejected(
            "Update metadata and signature version skew detected",
        ));
    }
    Ok(tag1)
}

pub(super) fn extract_release_tag(url: &str) -> Option<&str> {
    let remainder = url.strip_prefix("https://github.com/Woffluon/BarePDF/releases/download/")?;
    let (tag, _) = remainder.split_once('/')?;
    Some(tag)
}

fn response_content_length(response: &ureq::http::Response<ureq::Body>) -> Option<u64> {
    response
        .headers()
        .get(ureq::http::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
}

fn read_capped_body<R: Read>(
    reader: &mut R,
    limit: u64,
    content_length_hint: Option<u64>,
    cancelled: &AtomicBool,
    operation: &'static str,
) -> Result<Vec<u8>, UpdateFailure> {
    let initial_cap = content_length_hint
        .and_then(|hint| usize::try_from(hint.min(limit).min(METADATA_READ_LIMIT)).ok())
        .unwrap_or(0);
    let mut body = Vec::with_capacity(initial_cap);
    let mut buffer = [0_u8; BODY_READ_CHUNK_BYTES];
    loop {
        super::transport::check_cancelled(cancelled)?;
        let read_so_far = u64::try_from(body.len()).map_err(|error| {
            tracing::debug!(%error, operation, "Update response body length exceeded u64");
            UpdateFailure::Rejected("Update response body is too large")
        })?;
        if read_so_far >= limit {
            return Ok(body);
        }
        let remaining = limit - read_so_far;
        let chunk_limit = u64::try_from(BODY_READ_CHUNK_BYTES).map_err(|error| {
            tracing::debug!(%error, operation, "Update body chunk limit conversion failed");
            UpdateFailure::Rejected("Update response body is too large")
        })?;
        let chunk_len = usize::try_from(remaining.min(chunk_limit)).map_err(|error| {
            tracing::debug!(%error, operation, "Update body chunk length conversion failed");
            UpdateFailure::Rejected("Update response body is too large")
        })?;
        let read = reader
            .read(&mut buffer[..chunk_len])
            .map_err(|source| UpdateFailure::Io { operation, source })?;
        if read == 0 {
            return Ok(body);
        }
        body.extend_from_slice(&buffer[..read]);
    }
}

fn validate_metadata_size(manifest: &[u8]) -> Result<(), UpdateFailure> {
    let exceeds_limit = match u64::try_from(manifest.len()) {
        Ok(length) => length > MAX_METADATA_BYTES,
        Err(_) => true,
    };
    if exceeds_limit {
        return Err(UpdateFailure::Rejected(
            "Update metadata exceeds the allowed size",
        ));
    }
    Ok(())
}

fn verify_then_parse_manifest(
    manifest: &[u8],
    signature: &[u8],
    current_version: &str,
) -> Result<Option<VerifiedUpdate>, UpdateFailure> {
    verify_then_parse_manifest_with_key(manifest, signature, current_version, UPDATE_PUBLIC_KEY_HEX)
}

fn verify_then_parse_manifest_with_key(
    manifest: &[u8],
    signature: &[u8],
    current_version: &str,
    public_key: &str,
) -> Result<Option<VerifiedUpdate>, UpdateFailure> {
    verify_manifest_signature_with_key(manifest, signature, public_key)?;
    let json = std::str::from_utf8(manifest).map_err(|error| {
        tracing::debug!(%error, "Update manifest is not valid UTF-8");
        UpdateFailure::Rejected("Update metadata is not valid UTF-8")
    })?;
    parse_manifest(json, current_version)
}

fn verify_manifest_signature_with_key(
    manifest: &[u8],
    signature: &[u8],
    public_key: &str,
) -> Result<(), UpdateFailure> {
    let public_key = decode_public_key(public_key)?;
    let verifying_key = VerifyingKey::from_bytes(&public_key).map_err(|error| {
        tracing::debug!(%error, "Ed25519 verifying key parsing failed");
        UpdateFailure::Rejected("Update verification key is invalid")
    })?;
    let signature = Signature::from_slice(signature).map_err(|error| {
        tracing::debug!(%error, "Ed25519 signature bytes parsing failed");
        UpdateFailure::Rejected("Update metadata signature is invalid")
    })?;
    verifying_key
        .verify_strict(manifest, &signature)
        .map_err(|error| {
            tracing::debug!(%error, "Ed25519 signature verification failed");
            UpdateFailure::Rejected("Update metadata signature verification failed")
        })
}

fn decode_public_key(value: &str) -> Result<[u8; 32], UpdateFailure> {
    let value = value.trim().as_bytes();
    if value.len() != 64 {
        return Err(UpdateFailure::Rejected(
            "Update verification key is invalid",
        ));
    }
    let mut key = [0_u8; 32];
    for (index, byte) in key.iter_mut().enumerate() {
        *byte = (decode_hex(value[index * 2])? << 4) | decode_hex(value[index * 2 + 1])?;
    }
    Ok(key)
}

fn decode_hex(value: u8) -> Result<u8, UpdateFailure> {
    match value {
        b'0'..=b'9' => Ok(value - b'0'),
        b'a'..=b'f' => Ok(value - b'a' + 10),
        b'A'..=b'F' => Ok(value - b'A' + 10),
        _ => Err(UpdateFailure::Rejected(
            "Update verification key is invalid",
        )),
    }
}

fn validate_manifest_expiration(
    expires_at: Option<u64>,
    now: std::time::SystemTime,
) -> Result<(), UpdateFailure> {
    let Some(expires_at) = expires_at else {
        return Err(UpdateFailure::Rejected(
            "Update manifest is missing expiration timestamp",
        ));
    };
    let now_secs = now
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| {
            tracing::debug!(%error, "System clock is before Unix epoch");
            UpdateFailure::Rejected("System clock is before the Unix epoch")
        })?
        .as_secs();
    if now_secs > expires_at {
        return Err(UpdateFailure::Rejected("Update manifest has expired"));
    }
    Ok(())
}

pub(super) fn parse_manifest(
    json: &str,
    current_version: &str,
) -> Result<Option<VerifiedUpdate>, UpdateFailure> {
    let manifest: UpdateManifest =
        serde_json::from_str(json).map_err(|source| UpdateFailure::Manifest {
            operation: "Invalid update metadata",
            source,
        })?;
    if manifest.schema_version != 1 {
        return Err(UpdateFailure::Rejected(
            "Unsupported update metadata version",
        ));
    }
    validate_manifest_expiration(manifest.expires_at, std::time::SystemTime::now())?;
    let current = Version::parse(current_version).map_err(|source| UpdateFailure::Version {
        operation: "Invalid application version",
        source,
    })?;
    let available = Version::parse(&manifest.version).map_err(|source| UpdateFailure::Version {
        operation: "Invalid release version",
        source,
    })?;
    if !available.pre.is_empty() || !available.build.is_empty() {
        return Err(UpdateFailure::Rejected(
            "Preview releases are not accepted on the stable channel",
        ));
    }
    expected_file_version(&available)?;
    if available <= current {
        return Ok(None);
    }
    validate_release_url(&manifest.release_url, &manifest.version)?;
    #[cfg(target_os = "linux")]
    let (installer_url, installer_sha256, installer_size) =
        linux_installer_from_manifest(&manifest)?;
    #[cfg(not(target_os = "linux"))]
    let (installer_url, installer_sha256, installer_size) = {
        validate_installer_url(&manifest.installer.url, &manifest.version)?;
        let hash = manifest.installer.sha256.to_ascii_lowercase();
        if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(UpdateFailure::Rejected("Invalid installer SHA-256"));
        }
        if manifest.installer.size == 0 || manifest.installer.size > MAX_INSTALLER_BYTES {
            return Err(UpdateFailure::Rejected(
                "Installer size is outside the allowed range",
            ));
        }
        (manifest.installer.url, hash, manifest.installer.size)
    };
    Ok(Some(VerifiedUpdate(Arc::new(VerifiedUpdateInner {
        version: manifest.version,
        release_url: manifest.release_url,
        release_notes: manifest.release_notes,
        installer_url,
        installer_sha256,
        installer_size,
    }))))
}

/// Selects the Linux installer identity from the manifest's `deb` entry. A manifest without a
/// `deb` entry is rejected before any download: reusing the Windows `.exe` checksum and size
/// for a fabricated deb URL would only surface after a ~100 MB wasted download.
#[cfg(any(target_os = "linux", test))]
fn linux_installer_from_manifest(
    manifest: &UpdateManifest,
) -> Result<(String, String, u64), UpdateFailure> {
    let Some(deb) = manifest.deb.as_ref() else {
        return Err(UpdateFailure::Rejected("manifest lacks deb entry"));
    };
    validate_deb_url(&deb.url, &manifest.version)?;
    let hash = deb.sha256.to_ascii_lowercase();
    if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(UpdateFailure::Rejected("Invalid installer SHA-256"));
    }
    if deb.size == 0 || deb.size > MAX_INSTALLER_BYTES {
        return Err(UpdateFailure::Rejected(
            "Installer size is outside the allowed range",
        ));
    }
    Ok((deb.url.clone(), hash, deb.size))
}

#[cfg(any(target_os = "linux", test))]
pub(super) fn validate_deb_url(url: &str, version: &str) -> Result<(), UpdateFailure> {
    let expected =
        format!("/Woffluon/BarePDF/releases/download/v{version}/barepdf_{version}_amd64.deb");
    validate_github_url(url, &expected)
}

pub(super) fn validate_installer_url(url: &str, version: &str) -> Result<(), UpdateFailure> {
    #[cfg(target_os = "linux")]
    {
        validate_deb_url(url, version)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let expected = format!(
            "/Woffluon/BarePDF/releases/download/v{version}/BarePDF-Setup-x64-v{version}.exe"
        );
        validate_github_url(url, &expected)
    }
}

fn validate_release_url(url: &str, version: &str) -> Result<(), UpdateFailure> {
    validate_github_url(url, &format!("/Woffluon/BarePDF/releases/tag/v{version}"))
}

fn validate_github_url(url: &str, expected_path: &str) -> Result<(), UpdateFailure> {
    let uri: ureq::http::Uri = url.parse().map_err(|error| {
        tracing::debug!(%error, "Update URL failed to parse as URI");
        UpdateFailure::Rejected("Invalid HTTPS URL")
    })?;
    if uri.scheme_str() != Some("https")
        || uri.host() != Some("github.com")
        || uri.port_u16().is_some()
        || uri.query().is_some()
        || uri.path() != expected_path
    {
        return Err(UpdateFailure::Rejected(
            "Update URL is not an approved BarePDF release URL",
        ));
    }
    Ok(())
}

pub(super) fn expected_file_version(version: &Version) -> Result<[u16; 4], UpdateFailure> {
    if !version.pre.is_empty() || !version.build.is_empty() {
        return Err(UpdateFailure::Rejected(
            "Windows installer version must be a stable semantic version",
        ));
    }
    Ok([
        u16::try_from(version.major).map_err(|error| {
            tracing::debug!(%error, major = version.major, "Release major version overflows u16");
            UpdateFailure::Rejected("Release major version exceeds Windows limits")
        })?,
        u16::try_from(version.minor).map_err(|error| {
            tracing::debug!(%error, minor = version.minor, "Release minor version overflows u16");
            UpdateFailure::Rejected("Release minor version exceeds Windows limits")
        })?,
        u16::try_from(version.patch).map_err(|error| {
            tracing::debug!(%error, patch = version.patch, "Release patch version overflows u16");
            UpdateFailure::Rejected("Release patch version exceeds Windows limits")
        })?,
        0,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use std::fmt::Write as _;
    use std::io;
    use std::sync::atomic::Ordering;

    struct CancelAfterFirstChunk<'a> {
        cancelled: &'a AtomicBool,
        reads: u8,
    }

    impl Read for CancelAfterFirstChunk<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if self.reads == 0 {
                buffer[0] = b'x';
                self.reads = 1;
                self.cancelled.store(true, Ordering::Release);
                return Ok(1);
            }
            panic!("a cancelled body read must not request another chunk");
        }
    }

    struct FailingReader;

    impl Read for FailingReader {
        fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("simulated body read failure"))
        }
    }

    fn manifest(version: &str, url_version: &str, hash: &str, size: u64) -> String {
        format!(
            r#"{{"schemaVersion":1,"version":"{version}","releaseUrl":"https://github.com/Woffluon/BarePDF/releases/tag/v{url_version}","expiresAt":9999999999,"installer":{{"url":"https://github.com/Woffluon/BarePDF/releases/download/v{url_version}/BarePDF-Setup-x64-v{url_version}.exe","sha256":"{hash}","size":{size}}},"deb":{{"url":"https://github.com/Woffluon/BarePDF/releases/download/v{url_version}/barepdf_{url_version}_amd64.deb","sha256":"{hash}","size":{size}}}}}"#
        )
    }

    #[test]
    fn accepts_only_newer_matching_stable_release() {
        let hash = "a".repeat(64);
        let update = parse_manifest(&manifest("1.2.0", "1.2.0", &hash, 1024), "1.1.0");
        assert!(matches!(update, Ok(Some(ref update)) if update.version() == "1.2.0"));
        assert!(matches!(
            parse_manifest(&manifest("1.1.0", "1.1.0", &hash, 1024), "1.1.0"),
            Ok(None)
        ));
        assert!(parse_manifest(
            &manifest("1.2.0-beta.1", "1.2.0-beta.1", &hash, 1024),
            "1.1.0"
        )
        .is_err());
    }

    #[test]
    fn metadata_size_limit_is_inclusive() {
        let limit = usize::try_from(MAX_METADATA_BYTES).expect("metadata limit fits usize");
        for length in [limit - 1, limit] {
            assert!(validate_metadata_size(&vec![0_u8; length]).is_ok());
        }
        assert!(matches!(
            validate_metadata_size(&vec![0_u8; limit + 1]),
            Err(UpdateFailure::Rejected(
                "Update metadata exceeds the allowed size"
            ))
        ));
    }

    #[test]
    fn capped_reader_retains_one_byte_for_metadata_overflow_detection() {
        let limit = usize::try_from(METADATA_READ_LIMIT).expect("metadata read limit fits usize");
        let cancelled = AtomicBool::new(false);
        let mut reader = io::Cursor::new(vec![0_u8; limit + 1]);
        let body = read_capped_body(
            &mut reader,
            METADATA_READ_LIMIT,
            None,
            &cancelled,
            "test body read",
        )
        .expect("capped read");

        assert_eq!(body.len(), limit);
        assert!(validate_metadata_size(&body).is_err());
    }

    #[test]
    fn read_capped_body_preallocates_bounded_capacity_from_content_length_hint() {
        let cancelled = AtomicBool::new(false);

        let mut reader = io::Cursor::new(vec![b'a'; 1024]);
        let body = read_capped_body(
            &mut reader,
            METADATA_READ_LIMIT,
            Some(1024),
            &cancelled,
            "test body read",
        )
        .expect("hinted read");
        assert_eq!(body.len(), 1024);
        assert_eq!(body.capacity(), 1024);

        let mut oversized_reader = io::Cursor::new(Vec::<u8>::new());
        let capped = read_capped_body(
            &mut oversized_reader,
            SIGNATURE_READ_LIMIT,
            Some(u64::MAX),
            &cancelled,
            "test body read",
        )
        .expect("capped hint read");
        assert_eq!(
            capped.capacity(),
            usize::try_from(SIGNATURE_READ_LIMIT).expect("sig limit fits usize")
        );

        let mut empty_reader = io::Cursor::new(Vec::<u8>::new());
        let unhinted = read_capped_body(
            &mut empty_reader,
            METADATA_READ_LIMIT,
            None,
            &cancelled,
            "test body read",
        )
        .expect("unhinted read");
        assert_eq!(unhinted.capacity(), 0);
    }

    #[test]
    fn cancelling_stops_before_the_next_metadata_body_chunk() {
        let cancelled = AtomicBool::new(false);
        let mut reader = CancelAfterFirstChunk {
            cancelled: &cancelled,
            reads: 0,
        };

        assert!(matches!(
            read_capped_body(&mut reader, 2, None, &cancelled, "test body read"),
            Err(UpdateFailure::Cancelled)
        ));
    }

    #[test]
    fn body_read_errors_keep_the_io_source() {
        let cancelled = AtomicBool::new(false);
        let error = read_capped_body(&mut FailingReader, 1, None, &cancelled, "test body read")
            .expect_err("failing reader must surface an error");

        assert!(matches!(&error, UpdateFailure::Io { .. }));
        assert!(std::error::Error::source(&error).is_some());
    }

    #[test]
    fn signature_is_verified_before_manifest_parsing() {
        let signing_key = SigningKey::from_bytes(&[7_u8; 32]);
        let mut public_key = String::with_capacity(64);
        for byte in signing_key.verifying_key().to_bytes() {
            assert!(write!(public_key, "{byte:02x}").is_ok());
        }
        let manifest = b"signed update metadata";
        let signature = signing_key.sign(manifest).to_bytes();
        assert!(verify_manifest_signature_with_key(manifest, &signature, &public_key).is_ok());
        assert!(verify_manifest_signature_with_key(b"tampered", &signature, &public_key).is_err());
        assert!(
            verify_manifest_signature_with_key(manifest, &signature[..63], &public_key).is_err()
        );
        let oversized_signature = [0_u8; 65];
        assert!(
            verify_manifest_signature_with_key(manifest, &oversized_signature, &public_key)
                .is_err()
        );
    }

    #[test]
    fn invalid_signature_rejects_malformed_json_before_parsing() {
        let signing_key = SigningKey::from_bytes(&[9_u8; 32]);
        let mut public_key = String::with_capacity(64);
        for byte in signing_key.verifying_key().to_bytes() {
            assert!(write!(public_key, "{byte:02x}").is_ok());
        }
        let malformed_json = b"{not-json";
        let unrelated_signature = signing_key.sign(b"different metadata").to_bytes();

        assert!(matches!(
            verify_then_parse_manifest_with_key(
                malformed_json,
                &unrelated_signature,
                "1.0.0",
                &public_key,
            ),
            Err(UpdateFailure::Rejected(
                "Update metadata signature verification failed"
            ))
        ));
    }

    #[test]
    fn rejects_mismatched_urls_hashes_and_sizes() {
        let hash = "a".repeat(64);
        assert!(parse_manifest(&manifest("1.2.0", "1.3.0", &hash, 1024), "1.1.0").is_err());
        assert!(parse_manifest(&manifest("1.2.0", "1.2.0", "bad", 1024), "1.1.0").is_err());
        assert!(parse_manifest(&manifest("1.2.0", "1.2.0", &hash, 0), "1.1.0").is_err());
        assert!(parse_manifest(
            &manifest("1.2.0", "1.2.0", &hash, MAX_INSTALLER_BYTES + 1),
            "1.1.0"
        )
        .is_err());
    }

    #[test]
    fn expired_manifest_is_rejected() {
        let hash = "a".repeat(64);
        let expired_json = format!(
            r#"{{
                "schemaVersion": 1,
                "version": "1.2.0",
                "releaseUrl": "https://github.com/Woffluon/BarePDF/releases/tag/v1.2.0",
                "expiresAt": 1000,
                "installer": {{
                    "url": "https://github.com/Woffluon/BarePDF/releases/download/v1.2.0/BarePDF-Setup-x64-v1.2.0.exe",
                    "sha256": "{hash}",
                    "size": 1024
                }}
            }}"#
        );
        let result = parse_manifest(&expired_json, "1.1.0");
        assert!(matches!(
            result,
            Err(UpdateFailure::Rejected("Update manifest has expired"))
        ));

        let future_json = format!(
            r#"{{
                "schemaVersion": 1,
                "version": "1.2.0",
                "releaseUrl": "https://github.com/Woffluon/BarePDF/releases/tag/v1.2.0",
                "expiresAt": 9999999999,
                "installer": {{
                    "url": "https://github.com/Woffluon/BarePDF/releases/download/v1.2.0/BarePDF-Setup-x64-v1.2.0.exe",
                    "sha256": "{hash}",
                    "size": 1024
                }},
                "deb": {{
                    "url": "https://github.com/Woffluon/BarePDF/releases/download/v1.2.0/barepdf_1.2.0_amd64.deb",
                    "sha256": "{hash}",
                    "size": 2048
                }}
            }}"#
        );
        let result = parse_manifest(&future_json, "1.1.0");
        assert!(result.is_ok());
    }

    #[test]
    fn linux_manifest_without_deb_entry_is_rejected_before_any_download() {
        let hash = "a".repeat(64);
        let manifest: UpdateManifest = serde_json::from_str(&format!(
            r#"{{"schemaVersion":1,"version":"1.2.0","releaseUrl":"https://github.com/Woffluon/BarePDF/releases/tag/v1.2.0","installer":{{"url":"https://github.com/Woffluon/BarePDF/releases/download/v1.2.0/BarePDF-Setup-x64-v1.2.0.exe","sha256":"{hash}","size":1024}}}}"#
        ))
        .expect("test manifest parses");
        assert!(matches!(
            linux_installer_from_manifest(&manifest),
            Err(UpdateFailure::Rejected("manifest lacks deb entry"))
        ));
    }

    #[test]
    fn linux_manifest_with_deb_entry_carries_the_deb_installer_identity() {
        let hash = "a".repeat(64);
        let manifest: UpdateManifest = serde_json::from_str(&format!(
            r#"{{"schemaVersion":1,"version":"1.2.0","releaseUrl":"https://github.com/Woffluon/BarePDF/releases/tag/v1.2.0","installer":{{"url":"https://github.com/Woffluon/BarePDF/releases/download/v1.2.0/BarePDF-Setup-x64-v1.2.0.exe","sha256":"{hash}","size":1024}},"deb":{{"url":"https://github.com/Woffluon/BarePDF/releases/download/v1.2.0/barepdf_1.2.0_amd64.deb","sha256":"{hash}","size":2048}}}}"#
        ))
        .expect("test manifest parses");
        assert!(matches!(
            linux_installer_from_manifest(&manifest),
            Ok((url, hash, size))
                if url == "https://github.com/Woffluon/BarePDF/releases/download/v1.2.0/barepdf_1.2.0_amd64.deb"
                    && hash.len() == 64
                    && size == 2048
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_parse_rejects_a_manifest_without_deb_entry_end_to_end() {
        let hash = "a".repeat(64);
        let json = format!(
            r#"{{"schemaVersion":1,"version":"1.2.0","releaseUrl":"https://github.com/Woffluon/BarePDF/releases/tag/v1.2.0","expiresAt":9999999999,"installer":{{"url":"https://github.com/Woffluon/BarePDF/releases/download/v1.2.0/BarePDF-Setup-x64-v1.2.0.exe","sha256":"{hash}","size":1024}}}}"#
        );
        assert!(matches!(
            parse_manifest(&json, "1.1.0"),
            Err(UpdateFailure::Rejected("manifest lacks deb entry"))
        ));
    }

    #[test]
    fn manifest_with_deb_installer_field_is_parsed_cleanly() {
        let hash = "b".repeat(64);
        let json = format!(
            r#"{{
                "schemaVersion": 1,
                "version": "1.2.0",
                "releaseUrl": "https://github.com/Woffluon/BarePDF/releases/tag/v1.2.0",
                "expiresAt": 9999999999,
                "installer": {{
                    "url": "https://github.com/Woffluon/BarePDF/releases/download/v1.2.0/BarePDF-Setup-x64-v1.2.0.exe",
                    "sha256": "{hash}",
                    "size": 1024
                }},
                "deb": {{
                    "url": "https://github.com/Woffluon/BarePDF/releases/download/v1.2.0/barepdf_1.2.0_amd64.deb",
                    "sha256": "{hash}",
                    "size": 2048
                }}
            }}"#
        );
        let result = parse_manifest(&json, "1.1.0").expect("valid manifest");
        assert!(result.is_some());
    }

    #[test]
    fn missing_or_null_expires_at_is_rejected() {
        let hash = "a".repeat(64);
        let missing_json = format!(
            r#"{{"schemaVersion":1,"version":"1.2.0","releaseUrl":"https://github.com/Woffluon/BarePDF/releases/tag/v1.2.0","installer":{{"url":"https://github.com/Woffluon/BarePDF/releases/download/v1.2.0/BarePDF-Setup-x64-v1.2.0.exe","sha256":"{hash}","size":1024}},"deb":{{"url":"https://github.com/Woffluon/BarePDF/releases/download/v1.2.0/barepdf_1.2.0_amd64.deb","sha256":"{hash}","size":2048}}}}"#
        );
        assert!(matches!(
            parse_manifest(&missing_json, "1.1.0"),
            Err(UpdateFailure::Rejected(
                "Update manifest is missing expiration timestamp"
            ))
        ));

        let null_json = format!(
            r#"{{"schemaVersion":1,"version":"1.2.0","releaseUrl":"https://github.com/Woffluon/BarePDF/releases/tag/v1.2.0","expiresAt":null,"installer":{{"url":"https://github.com/Woffluon/BarePDF/releases/download/v1.2.0/BarePDF-Setup-x64-v1.2.0.exe","sha256":"{hash}","size":1024}},"deb":{{"url":"https://github.com/Woffluon/BarePDF/releases/download/v1.2.0/barepdf_1.2.0_amd64.deb","sha256":"{hash}","size":2048}}}}"#
        );
        assert!(matches!(
            parse_manifest(&null_json, "1.1.0"),
            Err(UpdateFailure::Rejected(
                "Update manifest is missing expiration timestamp"
            ))
        ));
    }

    #[test]
    fn pre_epoch_system_clock_fails_closed() {
        let pre_epoch = std::time::UNIX_EPOCH - Duration::from_secs(1);
        assert!(matches!(
            validate_manifest_expiration(Some(9_999_999_999), pre_epoch),
            Err(UpdateFailure::Rejected(
                "System clock is before the Unix epoch"
            ))
        ));
    }

    #[test]
    fn missing_or_mismatched_release_tags_fail_closed() {
        assert_eq!(
            extract_release_tag(
                "https://github.com/Woffluon/BarePDF/releases/download/v1.2.3/latest.json"
            ),
            Some("v1.2.3")
        );
        assert_eq!(
            extract_release_tag(
                "https://release-assets.githubusercontent.com/github-production-release-asset/1/2"
            ),
            None
        );
        assert!(validate_manifest_signature_tags(None, Some("v1.2.3")).is_err());
        assert!(validate_manifest_signature_tags(Some("v1.2.3"), None).is_err());
        assert!(validate_manifest_signature_tags(Some("v1.2.3"), Some("v1.2.4")).is_err());
        assert_eq!(
            validate_manifest_signature_tags(Some("v1.2.3"), Some("v1.2.3")).ok(),
            Some("v1.2.3")
        );
    }

    #[test]
    fn check_not_rollback_rejects_downgrade_and_allows_equal_or_newer() {
        assert!(check_not_rollback("2.0.0", None).is_ok());
        assert!(check_not_rollback("2.0.0", Some("2.0.0")).is_ok());
        assert!(check_not_rollback("2.1.0", Some("2.0.0")).is_ok());
        assert!(check_not_rollback("2.0.0", Some("not-a-semver")).is_ok());
        assert!(matches!(
            check_not_rollback("1.9.9", Some("2.0.0")),
            Err(UpdateFailure::Rejected("Update version rollback detected"))
        ));
        assert!(matches!(
            check_not_rollback("invalid", Some("2.0.0")),
            Err(UpdateFailure::Version { .. })
        ));
    }
}
