use pdfium_render::prelude::*;
use std::error::Error;
use std::fmt;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;

const INITIAL_MODULE_PATH_CAPACITY: usize = 260;
const MAX_MODULE_PATH_CAPACITY: usize = 32 * 1024;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
const FILE_SHARE_READ: u32 = 0x0000_0001;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const HASH_CHUNK_BYTES: usize = 64 * 1024;

/// Pinned SHA-256 digest of `pdfium.dll` from `packaging/windows/scripts/fetch-pdfium.ps1`
/// (`chromium/7988`: `03cc8de22238ea9ffbbf41703f8ef8aae77faeab735583815481f5c2c70a63c7`).
const EXPECTED_PDFIUM_DLL_SHA256: [u8; 32] = [
    0x03, 0xcc, 0x8d, 0xe2, 0x22, 0x38, 0xea, 0x9f, 0xfb, 0xbf, 0x41, 0x70, 0x3f, 0x8e, 0xf8, 0xaa,
    0xe7, 0x7f, 0xae, 0xab, 0x73, 0x55, 0x83, 0x81, 0x54, 0x81, 0xf5, 0xc2, 0xc7, 0x0a, 0x63, 0xc7,
];

/// Process-wide `PDFium` instance bound on first thumbnail request.
///
/// Rust `static` items in a `cdylib` are not dropped automatically when `DLL_PROCESS_DETACH` fires,
/// which is required here for safety: `Pdfium`'s `Drop` implementation calls `FPDF_DestroyLibrary`
/// and `FreeLibrary` (via `libloading`), both of which are forbidden inside `DllMain` while the
/// Windows loader lock is held. Keeping `OnceLock<Pdfium>` alive until the host process (`prevhost`
/// / `dllhost` / `explorer`) exits or unloads the module avoids loader-lock deadlocks.
static PDFIUM: OnceLock<Pdfium> = OnceLock::new();
/// Lock ordering: always acquire `PDFIUM_FFI_LOCK` before `PDFIUM_INIT_LOCK`. Both locks fail
/// closed on poisoning so a panicked `PDFium` call never leaves corrupted global state usable.
static PDFIUM_INIT_LOCK: Mutex<()> = Mutex::new(());
static PDFIUM_FFI_LOCK: Mutex<()> = Mutex::new(());

/// Exclusive process-wide guard for invoking `PDFium` FFI functions safely across COM threads.
pub struct PdfiumFfiSession {
    pdfium: &'static Pdfium,
    _guard: MutexGuard<'static, ()>,
}

impl PdfiumFfiSession {
    /// Returns the initialized process-wide [`Pdfium`] instance protected by this session lock.
    #[must_use]
    pub const fn pdfium(&self) -> &'static Pdfium {
        self.pdfium
    }
}

#[derive(Debug)]
pub enum PdfiumLoadError {
    ModulePathUnavailable,
    ModulePathTooLong,
    InvalidModulePath,
    SiblingLibraryMissing,
    IntegrityCheckFailed,
    Bind(PdfiumError),
    FfiLockPoisoned,
    InitializationLockPoisoned,
    InitializationRace,
}

impl fmt::Display for PdfiumLoadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ModulePathUnavailable => {
                formatter.write_str("thumbnail module path is unavailable")
            }
            Self::ModulePathTooLong => formatter.write_str("thumbnail module path is too long"),
            Self::InvalidModulePath => {
                formatter.write_str("thumbnail module path is invalid UTF-16")
            }
            Self::SiblingLibraryMissing => formatter.write_str("sibling pdfium.dll is missing"),
            Self::IntegrityCheckFailed => {
                formatter.write_str("sibling pdfium.dll integrity verification failed")
            }
            Self::Bind(_) => formatter.write_str("failed to bind sibling pdfium.dll"),
            Self::FfiLockPoisoned => formatter.write_str("PDFium FFI lock is poisoned"),
            Self::InitializationLockPoisoned => {
                formatter.write_str("PDFium initialization lock is poisoned")
            }
            Self::InitializationRace => {
                formatter.write_str("PDFium initialization state changed unexpectedly")
            }
        }
    }
}

impl Error for PdfiumLoadError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Bind(source) => Some(source),
            _ => None,
        }
    }
}

/// Resolves `pdfium.dll` beside this COM server, without DLL search-path fallback.
///
/// # Errors
///
/// Returns an error when module path resolution fails, the path is malformed or too long, or the
/// sibling `pdfium.dll` file is absent.
pub fn get_installed_pdfium_path(hinstance: HMODULE) -> Result<PathBuf, PdfiumLoadError> {
    resolve_pdfium_path_with(|buffer| {
        // SAFETY: `buffer` is writable UTF-16 storage supplied with its exact element count.
        unsafe { GetModuleFileNameW(Some(hinstance), buffer) }
    })
}

fn resolve_pdfium_path_with<F>(mut read_module_path: F) -> Result<PathBuf, PdfiumLoadError>
where
    F: FnMut(&mut [u16]) -> u32,
{
    let mut capacity = INITIAL_MODULE_PATH_CAPACITY;

    loop {
        let mut buffer = vec![0_u16; capacity];
        let length = read_module_path(&mut buffer);
        let length = usize::try_from(length).map_err(|_| PdfiumLoadError::ModulePathTooLong)?;

        if length == 0 {
            return Err(PdfiumLoadError::ModulePathUnavailable);
        }

        if length < buffer.len() {
            let module_path = String::from_utf16(&buffer[..length])
                .map_err(|_| PdfiumLoadError::InvalidModulePath)?;
            let parent = Path::new(&module_path)
                .parent()
                .ok_or(PdfiumLoadError::ModulePathUnavailable)?;
            let pdfium_path = parent.join("pdfium.dll");

            verify_sibling_library(&pdfium_path)?;
            return Ok(pdfium_path);
        }

        capacity = capacity
            .checked_mul(2)
            .filter(|next| *next <= MAX_MODULE_PATH_CAPACITY)
            .ok_or(PdfiumLoadError::ModulePathTooLong)?;
    }
}

fn is_regular_non_reparse_metadata(meta: &fs::Metadata) -> bool {
    let file_type = meta.file_type();
    if !file_type.is_file() || file_type.is_symlink() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return false;
        }
    }
    true
}

fn verify_sibling_library(path: &Path) -> Result<(), PdfiumLoadError> {
    let meta = fs::symlink_metadata(path).map_err(|_| PdfiumLoadError::SiblingLibraryMissing)?;
    if !is_regular_non_reparse_metadata(&meta) {
        return Err(PdfiumLoadError::SiblingLibraryMissing);
    }
    Ok(())
}

fn open_verified_pdfium_library(
    path: &Path,
    expected_sha256: &[u8; 32],
) -> Result<fs::File, PdfiumLoadError> {
    verify_sibling_library(path)?;

    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let mut file = options
        .open(path)
        .map_err(|_| PdfiumLoadError::SiblingLibraryMissing)?;

    let meta = file
        .metadata()
        .map_err(|_| PdfiumLoadError::SiblingLibraryMissing)?;
    if !is_regular_non_reparse_metadata(&meta) {
        return Err(PdfiumLoadError::SiblingLibraryMissing);
    }

    let actual_sha256 =
        sha256_reader(&mut file).map_err(|_| PdfiumLoadError::IntegrityCheckFailed)?;
    if &actual_sha256 != expected_sha256 {
        return Err(PdfiumLoadError::IntegrityCheckFailed);
    }
    Ok(file)
}

/// Minimal dependency-free FIPS 180-4 SHA-256 hasher so `barepdf-thumbnail` can verify the
/// pinned `pdfium.dll` digest without altering `Cargo.toml`/`Cargo.lock`.
struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];

    const fn new() -> Self {
        Self {
            state: [
                0x6a09_e667,
                0xbb67_ae85,
                0x3c6e_f372,
                0xa54f_f53a,
                0x510e_527f,
                0x9b05_688c,
                0x1f83_d9ab,
                0x5be0_cd19,
            ],
            buf: [0; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        let (words, _) = block.as_chunks::<4>();
        for (slot, chunk) in w.iter_mut().zip(words) {
            *slot = u32::from_be_bytes(*chunk);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut va, mut vb, mut vc, mut vd, mut ve, mut vf, mut vg, mut vh] = *state;
        for (k, word) in Self::K.into_iter().zip(w) {
            let s1 = ve.rotate_right(6) ^ ve.rotate_right(11) ^ ve.rotate_right(25);
            let ch = (ve & vf) ^ ((!ve) & vg);
            let temp1 = vh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(k)
                .wrapping_add(word);
            let s0 = va.rotate_right(2) ^ va.rotate_right(13) ^ va.rotate_right(22);
            let maj = (va & vb) ^ (va & vc) ^ (vb & vc);
            let temp2 = s0.wrapping_add(maj);

            vh = vg;
            vg = vf;
            vf = ve;
            ve = vd.wrapping_add(temp1);
            vd = vc;
            vc = vb;
            vb = va;
            va = temp1.wrapping_add(temp2);
        }

        state[0] = state[0].wrapping_add(va);
        state[1] = state[1].wrapping_add(vb);
        state[2] = state[2].wrapping_add(vc);
        state[3] = state[3].wrapping_add(vd);
        state[4] = state[4].wrapping_add(ve);
        state[5] = state[5].wrapping_add(vf);
        state[6] = state[6].wrapping_add(vg);
        state[7] = state[7].wrapping_add(vh);
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                Self::compress(&mut self.state, &self.buf);
                self.buf_len = 0;
            }
        }
        let (blocks, rem) = data.as_chunks::<64>();
        for block in blocks {
            Self::compress(&mut self.state, block);
        }
        if !rem.is_empty() {
            self.buf[..rem.len()].copy_from_slice(rem);
            self.buf_len = rem.len();
        }
    }

    fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..].fill(0);
            Self::compress(&mut self.state, &self.buf);
            self.buf.fill(0);
        } else {
            self.buf[self.buf_len..56].fill(0);
        }
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        Self::compress(&mut self.state, &self.buf);

        let mut out = [0u8; 32];
        let (chunks, _) = out.as_chunks_mut::<4>();
        for (chunk, word) in chunks.iter_mut().zip(self.state) {
            *chunk = word.to_be_bytes();
        }
        out
    }
}

fn sha256_reader(reader: &mut impl Read) -> io::Result<[u8; 32]> {
    let mut hasher = Sha256::new();
    let mut chunk = vec![0u8; HASH_CHUNK_BYTES];
    loop {
        let read = reader.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        hasher.update(&chunk[..read]);
    }
    Ok(hasher.finalize())
}

/// Initializes the process-wide `PDFium` binding exactly once from the sibling DLL.
///
/// # Errors
///
/// Returns an error when initialization cannot resolve or bind the sibling `pdfium.dll` file.
pub fn init_pdfium(hinstance: HMODULE) -> Result<&'static Pdfium, PdfiumLoadError> {
    init_pdfium_with(|| get_installed_pdfium_path(hinstance))
}

/// Acquires exclusive process-wide access to `PDFium` FFI for COM thumbnail rendering.
///
/// # Errors
///
/// Returns a [`PdfiumLoadError`] when the FFI lock is poisoned or initialization cannot resolve,
/// verify, or bind the sibling `pdfium.dll` file.
pub fn acquire_pdfium_session(hinstance: HMODULE) -> Result<PdfiumFfiSession, PdfiumLoadError> {
    acquire_pdfium_session_with(|| get_installed_pdfium_path(hinstance))
}

fn acquire_pdfium_session_with<F>(resolve_path: F) -> Result<PdfiumFfiSession, PdfiumLoadError>
where
    F: FnOnce() -> Result<PathBuf, PdfiumLoadError>,
{
    let guard = PDFIUM_FFI_LOCK
        .lock()
        .map_err(|_| PdfiumLoadError::FfiLockPoisoned)?;
    let pdfium = init_pdfium_with(resolve_path)?;
    Ok(PdfiumFfiSession {
        pdfium,
        _guard: guard,
    })
}

fn init_pdfium_with<F>(resolve_path: F) -> Result<&'static Pdfium, PdfiumLoadError>
where
    F: FnOnce() -> Result<PathBuf, PdfiumLoadError>,
{
    if let Some(pdfium) = PDFIUM.get() {
        return Ok(pdfium);
    }

    let _guard = PDFIUM_INIT_LOCK
        .lock()
        .map_err(|_| PdfiumLoadError::InitializationLockPoisoned)?;

    if let Some(pdfium) = PDFIUM.get() {
        return Ok(pdfium);
    }

    let pdfium_path = resolve_path()?;
    let _locked_dll = open_verified_pdfium_library(&pdfium_path, &EXPECTED_PDFIUM_DLL_SHA256)?;
    let bindings = Pdfium::bind_to_library(pdfium_path).map_err(PdfiumLoadError::Bind)?;
    let pdfium = Pdfium::new(bindings);

    PDFIUM
        .set(pdfium)
        .map_err(|_| PdfiumLoadError::InitializationRace)?;
    PDFIUM.get().ok_or(PdfiumLoadError::InitializationRace)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::windows::ffi::OsStrExt;
    use tempfile::tempdir;

    fn copy_utf16(units: &[u16], buffer: &mut [u16]) -> u32 {
        let count = units.len().min(buffer.len());
        buffer[..count].copy_from_slice(&units[..count]);
        u32::try_from(count).unwrap_or(u32::MAX)
    }

    fn copy_path_utf16(path: &Path, buffer: &mut [u16]) -> u32 {
        let units: Vec<u16> = path.as_os_str().encode_wide().collect();
        copy_utf16(&units, buffer)
    }

    #[test]
    fn sibling_library_missing_returns_error() {
        let dir = tempdir().expect("tempdir");
        let module_path = dir.path().join("barepdf_thumbnail.dll");

        let result = resolve_pdfium_path_with(|buf| copy_path_utf16(&module_path, buf));
        assert!(matches!(
            result,
            Err(PdfiumLoadError::SiblingLibraryMissing)
        ));
    }

    #[test]
    fn sibling_library_directory_is_rejected_as_missing() {
        let dir = tempdir().expect("tempdir");
        let module_path = dir.path().join("barepdf_thumbnail.dll");
        fs::create_dir(dir.path().join("pdfium.dll")).expect("create pdfium directory");

        let result = resolve_pdfium_path_with(|buf| copy_path_utf16(&module_path, buf));
        assert!(matches!(
            result,
            Err(PdfiumLoadError::SiblingLibraryMissing)
        ));
    }

    #[test]
    fn sibling_library_present_returns_pdfium_path() {
        let dir = tempdir().expect("tempdir");
        let module_path = dir.path().join("barepdf_thumbnail.dll");
        let expected_pdfium = dir.path().join("pdfium.dll");
        fs::write(&expected_pdfium, b"stub").expect("create sibling pdfium file");

        let result = resolve_pdfium_path_with(|buf| copy_path_utf16(&module_path, buf))
            .expect("sibling pdfium path");
        assert_eq!(result, expected_pdfium);
    }

    #[test]
    fn missing_and_invalid_module_paths_are_rejected() {
        let empty = resolve_pdfium_path_with(|_| 0);
        assert!(matches!(empty, Err(PdfiumLoadError::ModulePathUnavailable)));

        let root_only = resolve_pdfium_path_with(|buf| copy_path_utf16(Path::new("C:\\"), buf));
        assert!(matches!(
            root_only,
            Err(PdfiumLoadError::ModulePathUnavailable)
        ));

        let invalid_utf16 = [0xD800_u16, u16::from(b'a')];
        let invalid = resolve_pdfium_path_with(|buf| copy_utf16(&invalid_utf16, buf));
        assert!(matches!(invalid, Err(PdfiumLoadError::InvalidModulePath)));
    }

    #[test]
    fn long_module_path_grows_buffer_and_exceeding_max_fails() {
        let dir = tempdir().expect("tempdir");
        let nested = dir.path().join("a".repeat(140)).join("b".repeat(140));
        fs::create_dir_all(&nested).expect("create nested dirs");
        let module_path = nested.join("barepdf_thumbnail.dll");
        let expected_pdfium = nested.join("pdfium.dll");
        fs::write(&expected_pdfium, b"stub").expect("create sibling pdfium file");

        let mut attempts = 0usize;
        let resolved = resolve_pdfium_path_with(|buf| {
            attempts += 1;
            copy_path_utf16(&module_path, buf)
        })
        .expect("path should resolve after doubling capacity");
        assert_eq!(resolved, expected_pdfium);
        assert!(attempts >= 2);

        let too_long = resolve_pdfium_path_with(|buf| u32::try_from(buf.len()).unwrap_or(u32::MAX));
        assert!(matches!(too_long, Err(PdfiumLoadError::ModulePathTooLong)));
    }

    #[test]
    fn init_pdfium_propagates_sibling_library_missing_error() {
        let dir = tempdir().expect("tempdir");
        let module_path = dir.path().join("barepdf_thumbnail.dll");

        let result =
            init_pdfium_with(|| resolve_pdfium_path_with(|buf| copy_path_utf16(&module_path, buf)));
        assert!(matches!(
            result,
            Err(PdfiumLoadError::SiblingLibraryMissing)
        ));
        assert!(PDFIUM.get().is_none());
    }

    #[test]
    fn acquire_pdfium_session_fails_closed_on_poisoned_ffi_lock() {
        let _ = std::panic::catch_unwind(|| {
            let _guard = PDFIUM_FFI_LOCK.lock().expect("lock ffi mutex");
            panic!("intentional poison test");
        });
        assert!(PDFIUM_FFI_LOCK.is_poisoned());

        let result = acquire_pdfium_session_with(|| Err(PdfiumLoadError::SiblingLibraryMissing));
        assert!(matches!(result, Err(PdfiumLoadError::FfiLockPoisoned)));

        PDFIUM_FFI_LOCK.clear_poison();
    }

    fn hex_lower(bytes: &[u8]) -> String {
        let mut out = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            use std::fmt::Write;
            let _ = write!(&mut out, "{byte:02x}");
        }
        out
    }

    #[test]
    fn sha256_matches_fips_180_4_vectors_and_pinned_digest_constant() {
        let empty = sha256_reader(&mut io::Cursor::new(b"")).expect("hash empty");
        assert_eq!(
            hex_lower(&empty),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );

        let abc = sha256_reader(&mut io::Cursor::new(b"abc")).expect("hash abc");
        assert_eq!(
            hex_lower(&abc),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let multi = sha256_reader(&mut io::Cursor::new(
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
        ))
        .expect("hash multi-block");
        assert_eq!(
            hex_lower(&multi),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );

        assert_eq!(
            hex_lower(&EXPECTED_PDFIUM_DLL_SHA256),
            "03cc8de22238ea9ffbbf41703f8ef8aae77faeab735583815481f5c2c70a63c7"
        );
    }

    #[test]
    fn open_verified_pdfium_library_enforces_sha256_and_read_share_lock() {
        let dir = tempdir().expect("tempdir");
        let dll = dir.path().join("pdfium.dll");
        fs::write(&dll, b"abc").expect("write stub dll");

        let abc_hash = sha256_reader(&mut io::Cursor::new(b"abc")).expect("hash abc");
        let locked =
            open_verified_pdfium_library(&dll, &abc_hash).expect("matching digest should succeed");
        assert!(
            fs::OpenOptions::new().write(true).open(&dll).is_err(),
            "concurrent write must be blocked while verified library lock is held"
        );
        drop(locked);

        let wrong_hash = [0u8; 32];
        let mismatch = open_verified_pdfium_library(&dll, &wrong_hash);
        assert!(matches!(
            mismatch,
            Err(PdfiumLoadError::IntegrityCheckFailed)
        ));

        let init_mismatch = init_pdfium_with(|| Ok(dll.clone()));
        assert!(matches!(
            init_mismatch,
            Err(PdfiumLoadError::IntegrityCheckFailed)
        ));
        assert!(PDFIUM.get().is_none());
    }

    #[test]
    fn verify_sibling_library_rejects_symlink_when_supported() {
        let dir = tempdir().expect("tempdir");
        let real = dir.path().join("real.dll");
        let link = dir.path().join("pdfium.dll");
        fs::write(&real, b"stub").expect("write real dll");

        match std::os::windows::fs::symlink_file(&real, &link) {
            Ok(()) => {
                assert!(matches!(
                    verify_sibling_library(&link),
                    Err(PdfiumLoadError::SiblingLibraryMissing)
                ));
                assert!(matches!(
                    open_verified_pdfium_library(&link, &[0u8; 32]),
                    Err(PdfiumLoadError::SiblingLibraryMissing)
                ));
            }
            Err(err) if err.raw_os_error() == Some(1314) => {
                // ERROR_PRIVILEGE_NOT_HELD: creating symlinks requires Developer Mode or admin.
            }
            Err(err) => panic!("unexpected symlink error: {err}"),
        }
    }
}
