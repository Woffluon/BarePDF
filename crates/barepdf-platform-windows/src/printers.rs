pub use barepdf_platform::printing::InstalledPrinter;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use windows_sys::Win32::Foundation::{GetLastError, ERROR_INSUFFICIENT_BUFFER};
use windows_sys::Win32::Graphics::Printing::{
    EnumPrintersW, GetDefaultPrinterW, PRINTER_ENUM_CONNECTIONS, PRINTER_ENUM_LOCAL,
    PRINTER_INFO_4W,
};

const MAX_PRINTER_ENUM_BYTES: usize = 8 * 1024 * 1024;
const MAX_DEFAULT_PRINTER_CHARS: usize = 4096;
const MAX_PRINTER_ENUM_RETRIES: usize = 2;
const MAX_PRINTER_NAME_CHARS: usize = 1024;

fn allocate_printer_buffer(bytes_needed: u32) -> Option<Vec<usize>> {
    let byte_len = usize::try_from(bytes_needed).ok()?;
    if byte_len == 0 || byte_len > MAX_PRINTER_ENUM_BYTES {
        return None;
    }
    let word_len = byte_len.div_ceil(std::mem::size_of::<usize>());
    let mut buffer = Vec::new();
    buffer.try_reserve_exact(word_len).ok()?;
    buffer.resize(word_len, 0_usize);
    Some(buffer)
}

#[must_use]
pub fn enumerate_installed_printers() -> Vec<InstalledPrinter> {
    let default_name = get_default_printer_name();
    let mut printers = Vec::new();

    let flags = PRINTER_ENUM_LOCAL | PRINTER_ENUM_CONNECTIONS;
    let mut bytes_needed = 0u32;
    let mut count = 0u32;

    // First call to query required buffer size.
    // SAFETY: Querying size with null buffer is documented Win32 behavior.
    unsafe {
        EnumPrintersW(
            flags,
            std::ptr::null_mut(),
            4,
            std::ptr::null_mut(),
            0,
            &raw mut bytes_needed,
            &raw mut count,
        );
    }

    let mut buffer = None;
    let mut succeeded = false;
    for _ in 0..MAX_PRINTER_ENUM_RETRIES {
        let Some(mut candidate) = allocate_printer_buffer(bytes_needed) else {
            return printers;
        };
        // SAFETY: Buffer is appropriately sized according to `bytes_needed` and aligned to `usize`.
        let success = unsafe {
            EnumPrintersW(
                flags,
                std::ptr::null_mut(),
                4,
                candidate.as_mut_ptr().cast::<u8>(),
                bytes_needed,
                &raw mut bytes_needed,
                &raw mut count,
            )
        };
        if success != 0 {
            buffer = Some(candidate);
            succeeded = true;
            break;
        }
        // SAFETY: `GetLastError` reads calling-thread state immediately after `EnumPrintersW`.
        if unsafe { GetLastError() } != ERROR_INSUFFICIENT_BUFFER {
            return printers;
        }
    }

    if !succeeded {
        tracing::warn!(
            retries = MAX_PRINTER_ENUM_RETRIES,
            bytes_needed,
            "EnumPrintersW exhausted retries with ERROR_INSUFFICIENT_BUFFER"
        );
        return printers;
    }

    let Some(buffer) = buffer.filter(|_| count > 0) else {
        return printers;
    };
    let buffer_bytes = buffer.len() * std::mem::size_of::<usize>();

    let valid_count = (count as usize).min(buffer_bytes / std::mem::size_of::<PRINTER_INFO_4W>());
    let info_ptr = buffer.as_ptr().cast::<PRINTER_INFO_4W>();
    let buffer_start = buffer.as_ptr().addr();
    let buffer_end = buffer_start.saturating_add(buffer_bytes);
    for i in 0..valid_count {
        // SAFETY: `info_ptr` is valid for `valid_count` items of PRINTER_INFO_4W.
        let info = unsafe { &*info_ptr.add(i) };
        if !info.pPrinterName.is_null() {
            // SAFETY: `wide_ptr_to_string` verifies that `info.pPrinterName` and its
            // null-terminated UTF-16 sequence lie within `[buffer_start, buffer_end)`.
            let name = unsafe { wide_ptr_to_string(info.pPrinterName, buffer_start, buffer_end) };
            if !name.is_empty() {
                let is_default = default_name.as_deref() == Some(&name);
                printers.push(InstalledPrinter { name, is_default });
            }
        }
    }

    printers
}

fn get_default_printer_name() -> Option<String> {
    let mut size = 0u32;
    // SAFETY: First call to determine buffer size (in characters).
    unsafe {
        GetDefaultPrinterW(std::ptr::null_mut(), &raw mut size);
    }
    for _ in 0..MAX_PRINTER_ENUM_RETRIES {
        let char_len = usize::try_from(size).ok()?;
        if char_len == 0 || char_len > MAX_DEFAULT_PRINTER_CHARS {
            return None;
        }
        let mut buffer = Vec::new();
        buffer.try_reserve_exact(char_len).ok()?;
        buffer.resize(char_len, 0_u16);
        // SAFETY: Buffer has `size` characters as requested.
        let success = unsafe { GetDefaultPrinterW(buffer.as_mut_ptr(), &raw mut size) };
        if success != 0 && size > 0 {
            let len = usize::try_from(size.saturating_sub(1)).ok()?;
            let slice = buffer.get(..len)?;
            return Some(OsString::from_wide(slice).to_string_lossy().into_owned());
        }
        // SAFETY: `GetLastError` reads calling-thread state immediately after `GetDefaultPrinterW`.
        if unsafe { GetLastError() } != ERROR_INSUFFICIENT_BUFFER {
            return None;
        }
    }
    tracing::warn!(
        retries = MAX_PRINTER_ENUM_RETRIES,
        size,
        "GetDefaultPrinterW exhausted retries with ERROR_INSUFFICIENT_BUFFER"
    );
    None
}

unsafe fn wide_ptr_to_string(ptr: *const u16, buffer_start: usize, buffer_end: usize) -> String {
    if ptr.is_null() || !ptr.is_aligned() {
        return String::new();
    }
    let addr = ptr.addr();
    if addr < buffer_start || addr >= buffer_end {
        return String::new();
    }
    let remaining_chars = (buffer_end - addr) / std::mem::size_of::<u16>();
    let max_len = remaining_chars.min(MAX_PRINTER_NAME_CHARS);
    let mut len = 0;
    while len < max_len {
        // SAFETY: `ptr` is non-null, aligned, and `len < max_len` guarantees `ptr.add(len)`
        // stays within `[buffer_start, buffer_end)`.
        if unsafe { *ptr.add(len) } == 0 {
            // SAFETY: `ptr` is non-null, aligned, and verified readable for `len` contiguous `u16` units.
            let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
            return OsString::from_wide(slice).to_string_lossy().into_owned();
        }
        len += 1;
    }
    if max_len > 0 {
        tracing::warn!(
            max_chars = max_len,
            capped = remaining_chars > MAX_PRINTER_NAME_CHARS,
            "Printer name truncated or missing NUL terminator within buffer bounds"
        );
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_enumerate_printers_does_not_panic() {
        let printers = enumerate_installed_printers();
        // Even on machines with no printer, it should return an empty or valid list without crashing.
        for p in &printers {
            assert_ne!(p.name, "");
        }
    }

    #[test]
    fn installed_printer_properties_and_defaults_are_consistent() {
        let printers = enumerate_installed_printers();
        let default_count = printers.iter().filter(|p| p.is_default).count();
        // There can be at most one default printer in Windows.
        assert!(default_count <= 1);

        for p in &printers {
            assert_ne!(p.name.trim(), "");
            assert!(!p.name.contains('\0'));
        }

        let test_printer = InstalledPrinter {
            name: "Test Printer".to_string(),
            is_default: true,
        };
        assert_eq!(test_printer.clone(), test_printer);
        assert_eq!(test_printer.name, "Test Printer");
        assert!(test_printer.is_default);
    }

    #[test]
    fn wide_ptr_to_string_reads_valid_utf16_within_buffer_bounds() {
        let mut buffer: Vec<u16> = vec![0xFFFF, 0xFFFF];
        buffer.extend("BarePDF Printer".encode_utf16());
        buffer.push(0);
        buffer.extend([0xAAAA, 0xBBBB]);

        let buffer_start = buffer.as_ptr().addr();
        let buffer_end = buffer_start + buffer.len() * std::mem::size_of::<u16>();
        // SAFETY: Offsetting by 2 elements stays within `buffer`.
        let name_ptr = unsafe { buffer.as_ptr().add(2) };
        // SAFETY: `name_ptr` points inside `[buffer_start, buffer_end)` to a null-terminated UTF-16 string.
        let result = unsafe { wide_ptr_to_string(name_ptr, buffer_start, buffer_end) };
        assert_eq!(result, "BarePDF Printer");
    }

    #[test]
    fn wide_ptr_to_string_rejects_null_and_unaligned_pointers() {
        let buffer = [0x41u8, 0x00, 0x42u8, 0x00, 0x00, 0x00];
        let buffer_start = buffer.as_ptr().addr();
        let buffer_end = buffer_start + buffer.len();

        // SAFETY: `wide_ptr_to_string` explicitly checks for null before dereferencing.
        let null_res = unsafe { wide_ptr_to_string(std::ptr::null(), buffer_start, buffer_end) };
        assert_eq!(null_res, "");

        // Construct an odd address within `[buffer_start, buffer_end)` without casting from `*const u8`.
        let unaligned_addr = if buffer_start.is_multiple_of(2) {
            buffer_start + 1
        } else {
            buffer_start
        };
        let unaligned_ptr = std::ptr::without_provenance::<u16>(unaligned_addr);
        assert!(!unaligned_ptr.is_aligned());
        // SAFETY: `wide_ptr_to_string` explicitly checks alignment before dereferencing.
        let unaligned_res = unsafe { wide_ptr_to_string(unaligned_ptr, buffer_start, buffer_end) };
        assert_eq!(unaligned_res, "");
    }

    #[test]
    fn wide_ptr_to_string_rejects_out_of_bounds_and_unterminated_pointers() {
        let buffer: Vec<u16> = "Printer\0".encode_utf16().collect();
        let buffer_start = buffer.as_ptr().addr();
        let buffer_end = buffer_start + buffer.len() * std::mem::size_of::<u16>();

        // Pointer before buffer_start
        // SAFETY: `wide_ptr_to_string` rejects pointers below `buffer_start` before dereferencing.
        let before_start = unsafe {
            wide_ptr_to_string(
                buffer.as_ptr(),
                buffer_start + std::mem::size_of::<u16>(),
                buffer_end,
            )
        };
        assert_eq!(before_start, "");

        // Pointer at buffer_end (one past end)
        // SAFETY: `buffer.as_ptr().add(buffer.len())` is a valid one-past-end pointer and is not dereferenced.
        let one_past_end = unsafe { buffer.as_ptr().add(buffer.len()) };
        // SAFETY: `wide_ptr_to_string` rejects pointers `>= buffer_end` before dereferencing.
        let past_end_res = unsafe { wide_ptr_to_string(one_past_end, buffer_start, buffer_end) };
        assert_eq!(past_end_res, "");

        // Trailing 1-byte slice (insufficient for a single u16)
        // SAFETY: `wide_ptr_to_string` checks remaining byte length before dereferencing.
        let short_res =
            unsafe { wide_ptr_to_string(buffer.as_ptr(), buffer_start, buffer_start + 1) };
        assert_eq!(short_res, "");

        // Non-terminated buffer within bounds
        let non_terminated = [0x0041u16; 16];
        let nt_start = non_terminated.as_ptr().addr();
        let nt_end = nt_start + non_terminated.len() * std::mem::size_of::<u16>();
        // SAFETY: `non_terminated` is valid for `[nt_start, nt_end)`; missing null terminator is rejected safely.
        let nt_res = unsafe { wide_ptr_to_string(non_terminated.as_ptr(), nt_start, nt_end) };
        assert_eq!(nt_res, "");

        // Non-terminated buffer exceeding MAX_PRINTER_NAME_CHARS cap
        let oversized = vec![0x0041u16; MAX_PRINTER_NAME_CHARS * 2];
        let over_start = oversized.as_ptr().addr();
        let over_end = over_start + oversized.len() * std::mem::size_of::<u16>();
        // SAFETY: `oversized` is valid for `[over_start, over_end)`; missing null terminator within MAX_PRINTER_NAME_CHARS is rejected.
        let over_res = unsafe { wide_ptr_to_string(oversized.as_ptr(), over_start, over_end) };
        assert_eq!(over_res, "");

        // Terminated name just below MAX_PRINTER_NAME_CHARS succeeds, while exceeding MAX_PRINTER_NAME_CHARS fails.
        let mut max_valid = vec![0x0041u16; MAX_PRINTER_NAME_CHARS - 1];
        max_valid.push(0);
        let mv_start = max_valid.as_ptr().addr();
        let mv_end = mv_start + max_valid.len() * std::mem::size_of::<u16>();
        // SAFETY: `max_valid` is NUL-terminated within `MAX_PRINTER_NAME_CHARS`.
        let mv_res = unsafe { wide_ptr_to_string(max_valid.as_ptr(), mv_start, mv_end) };
        assert_eq!(mv_res.len(), MAX_PRINTER_NAME_CHARS - 1);

        let mut too_long = vec![0x0041u16; MAX_PRINTER_NAME_CHARS];
        too_long.push(0);
        let tl_start = too_long.as_ptr().addr();
        let tl_end = tl_start + too_long.len() * std::mem::size_of::<u16>();
        // SAFETY: `too_long` has NUL at index `MAX_PRINTER_NAME_CHARS`, which exceeds the cap.
        let tl_res = unsafe { wide_ptr_to_string(too_long.as_ptr(), tl_start, tl_end) };
        assert_eq!(tl_res, "");
    }

    #[test]
    fn buffer_allocation_and_valid_count_guard() {
        let bytes_needed = 100u32;
        let word_len = (bytes_needed as usize).div_ceil(std::mem::size_of::<usize>());
        let buffer = vec![0usize; word_len];
        assert_eq!(buffer.as_ptr() as usize % std::mem::align_of::<usize>(), 0);
        assert!(std::mem::align_of::<PRINTER_INFO_4W>() <= std::mem::align_of::<usize>());

        let buffer_bytes = buffer.len() * std::mem::size_of::<usize>();
        let reported_excessive_count = 10_000u32;
        let valid_count = (reported_excessive_count as usize)
            .min(buffer_bytes / std::mem::size_of::<PRINTER_INFO_4W>());
        assert!(valid_count <= buffer_bytes / std::mem::size_of::<PRINTER_INFO_4W>());
    }

    #[test]
    fn allocate_printer_buffer_rejects_zero_and_oversized_requests() {
        assert!(allocate_printer_buffer(0).is_none());
        let oversized = u32::try_from(MAX_PRINTER_ENUM_BYTES + 1).expect("oversized fits in u32");
        assert!(allocate_printer_buffer(oversized).is_none());
        assert!(allocate_printer_buffer(u32::MAX).is_none());
        assert!(allocate_printer_buffer(128).is_some());
    }
}
