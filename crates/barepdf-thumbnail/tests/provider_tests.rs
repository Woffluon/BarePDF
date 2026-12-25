use barepdf_thumbnail::bitmap::{calculate_thumbnail_dimensions, create_32bit_dib_section};
use barepdf_thumbnail::provider::BarePdfThumbnailProvider;
use barepdf_thumbnail::CLSID_BAREPDF_THUMBNAIL;
use std::sync::{Arc, Barrier};
use windows::core::{Interface, GUID};
use windows::Win32::Foundation::{E_FAIL, HGLOBAL, HMODULE};
use windows::Win32::Graphics::Gdi::{DeleteObject, HBITMAP};
use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
use windows::Win32::System::Com::{IStream, STREAM_SEEK_SET};
use windows::Win32::UI::Shell::PropertiesSystem::IInitializeWithStream;
use windows::Win32::UI::Shell::{IThumbnailProvider, WTSAT_ARGB, WTSAT_UNKNOWN, WTS_ALPHATYPE};

const MINIMAL_PDF: &[u8] = b"%PDF-1.4\n\
1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n\
2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n\
3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] >>\nendobj\n\
xref\n0 4\n0000000000 65535 f \n0000000009 00000 n \n0000000058 00000 n \n0000000115 00000 n \n\
trailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n188\n%%EOF\n";

#[test]
fn test_clsid_is_stable_and_valid() {
    assert_ne!(CLSID_BAREPDF_THUMBNAIL, GUID::zeroed());
    assert_eq!(
        format!("{CLSID_BAREPDF_THUMBNAIL:?}"),
        "4F7B3E21-9C8D-4E15-A2B0-8E9D6F3C1A5B"
    );
}

#[test]
fn test_invalid_bitmap_inputs_return_none() {
    assert!(create_32bit_dib_section(0, 100, &[]).is_none());
    assert!(create_32bit_dib_section(100, 0, &[]).is_none());
    assert!(create_32bit_dib_section(10, 10, &[0u8; 10]).is_none()); // Insufficient pixels (need 400)
}

#[test]
fn test_aspect_ratio_clamping() {
    let (w, h) = calculate_thumbnail_dimensions(1000.0, 10.0, 256);
    assert_eq!(w, 256);
    assert_eq!(h, 3);
}

fn create_memory_stream(bytes: &[u8]) -> IStream {
    // SAFETY: `HGLOBAL::default()` allocates an empty global memory stream owned by COM.
    let stream = unsafe { CreateStreamOnHGlobal(HGLOBAL::default(), true) }
        .expect("CreateStreamOnHGlobal should succeed");
    let len = u32::try_from(bytes.len()).expect("test PDF fits in u32");
    let mut written = 0_u32;
    // SAFETY: `bytes` is valid for `len` bytes and `written` is a valid out-pointer.
    let write_hr = unsafe { stream.Write(bytes.as_ptr().cast(), len, Some(&raw mut written)) };
    assert!(write_hr.is_ok(), "IStream::Write failed: {write_hr:?}");
    assert_eq!(written, len);
    // SAFETY: Seeking back to stream start before passing to `Initialize`.
    unsafe { stream.Seek(0, STREAM_SEEK_SET, None) }.expect("IStream::Seek should succeed");
    stream
}

#[test]
fn test_concurrent_get_thumbnail_stress_8_threads() {
    const THREADS: usize = 8;
    const ITERATIONS: usize = 4;

    let barrier = Arc::new(Barrier::new(THREADS));
    let mut handles = Vec::with_capacity(THREADS);

    for _ in 0..THREADS {
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            barrier.wait();

            for _ in 0..ITERATIONS {
                let provider: IThumbnailProvider =
                    BarePdfThumbnailProvider::new(HMODULE(std::ptr::null_mut())).into();
                let init_stream: IInitializeWithStream =
                    provider.cast().expect("IInitializeWithStream");
                let stream = create_memory_stream(MINIMAL_PDF);

                // SAFETY: Valid `IStream` passed to COM `IInitializeWithStream::Initialize`.
                unsafe { init_stream.Initialize(&stream, 0) }.expect("Initialize should succeed");

                let mut hbmp = HBITMAP::default();
                let mut alpha: WTS_ALPHATYPE = WTSAT_UNKNOWN;
                // SAFETY: `hbmp` and `alpha` are valid stack out-pointers.
                let result = unsafe { provider.GetThumbnail(128, &raw mut hbmp, &raw mut alpha) };

                match result {
                    Ok(()) => {
                        assert!(!hbmp.is_invalid());
                        assert_eq!(alpha, WTSAT_ARGB);
                        // SAFETY: `hbmp` is owned by this test when `GetThumbnail` succeeds.
                        unsafe {
                            let _ = DeleteObject(hbmp.into());
                        }
                    }
                    Err(err) => {
                        assert_eq!(err.code(), E_FAIL);
                        assert!(hbmp.is_invalid());
                        assert_eq!(alpha, WTSAT_UNKNOWN);
                    }
                }
            }
        }));
    }

    for handle in handles {
        handle
            .join()
            .expect("thumbnail stress worker thread panicked");
    }
}
