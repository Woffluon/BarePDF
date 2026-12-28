use crate::bitmap::{calculate_thumbnail_dimensions, create_32bit_dib_section};
use crate::pdfium_loader::{acquire_pdfium_session, PdfiumLoadError};
use crate::{add_active_object, remove_active_object};
use pdfium_render::prelude::*;
use std::error::Error as StdError;
use std::fmt;
use std::sync::atomic::{compiler_fence, Ordering};
use std::sync::Mutex;
use windows::core::{implement, Error, Result, HRESULT};
use windows::Win32::Foundation::{
    E_FAIL, E_INVALIDARG, E_OUTOFMEMORY, E_POINTER, E_UNEXPECTED, HMODULE,
};
use windows::Win32::Graphics::Gdi::HBITMAP;
use windows::Win32::System::Com::IStream;
use windows::Win32::UI::Shell::PropertiesSystem::{
    IInitializeWithStream, IInitializeWithStream_Impl,
};
use windows::Win32::UI::Shell::{
    IThumbnailProvider, IThumbnailProvider_Impl, WTSAT_ARGB, WTSAT_UNKNOWN, WTS_ALPHATYPE,
};
use zeroize::Zeroizing;

/// Max allowed PDF size for stream buffering in thumbnail handler (100 MiB).
const MAX_THUMBNAIL_PDF_BYTES: usize = 100 * 1024 * 1024;
const STREAM_CHUNK_BYTES: usize = 64 * 1024;
const MAX_THUMBNAIL_DIMENSION: u32 = 1024;

type ThumbnailResult<T> = std::result::Result<T, ThumbnailError>;

#[derive(Debug)]
enum ThumbnailError {
    InvalidArgument,
    StreamRead(HRESULT),
    InvalidStreamReadLength,
    StreamTooLarge,
    Allocation,
    EmptyStream,
    ProviderStatePoisoned,
    NotInitialized,
    PdfiumInitialization(PdfiumLoadError),
    DocumentLoad(PdfiumError),
    EmptyDocument,
    FirstPage(PdfiumError),
    InvalidPageDimensions,
    InvalidRenderDimensions,
    Render(PdfiumError),
    InvalidBitmapDimensions,
    BitmapCreation,
}

impl fmt::Display for ThumbnailError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let category = match self {
            Self::InvalidArgument => "invalid thumbnail argument",
            Self::StreamRead(_) => "thumbnail stream read failed",
            Self::InvalidStreamReadLength => "thumbnail stream reported an invalid read length",
            Self::StreamTooLarge => "thumbnail stream exceeds its byte limit",
            Self::Allocation => "thumbnail allocation failed",
            Self::EmptyStream => "thumbnail stream is empty",
            Self::ProviderStatePoisoned => "thumbnail provider state is poisoned",
            Self::NotInitialized => "thumbnail provider is not initialized",
            Self::PdfiumInitialization(_) => "PDFium initialization failed",
            Self::DocumentLoad(_) => "PDF document load failed",
            Self::EmptyDocument => "PDF document has no pages",
            Self::FirstPage(_) => "PDF first page access failed",
            Self::InvalidPageDimensions => "PDF page dimensions are invalid",
            Self::InvalidRenderDimensions => "thumbnail render dimensions are invalid",
            Self::Render(_) => "PDF thumbnail render failed",
            Self::InvalidBitmapDimensions => "rendered bitmap dimensions are invalid",
            Self::BitmapCreation => "thumbnail bitmap creation failed",
        };
        formatter.write_str(category)
    }
}

impl StdError for ThumbnailError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::PdfiumInitialization(source) => Some(source),
            Self::DocumentLoad(source) | Self::FirstPage(source) | Self::Render(source) => {
                Some(source)
            }
            _ => None,
        }
    }
}

impl ThumbnailError {
    fn into_com_error(self) -> Error {
        match self {
            Self::InvalidArgument => Error::from(E_INVALIDARG),
            Self::StreamRead(hresult) => Error::from(hresult),
            Self::InvalidStreamReadLength
            | Self::ProviderStatePoisoned
            | Self::InvalidRenderDimensions => Error::from(E_UNEXPECTED),
            Self::StreamTooLarge | Self::Allocation => Error::from(E_OUTOFMEMORY),
            Self::EmptyStream
            | Self::NotInitialized
            | Self::PdfiumInitialization(_)
            | Self::DocumentLoad(_)
            | Self::EmptyDocument
            | Self::FirstPage(_)
            | Self::InvalidPageDimensions
            | Self::Render(_)
            | Self::InvalidBitmapDimensions
            | Self::BitmapCreation => Error::from(E_FAIL),
        }
    }
}

struct ZeroizingPdfBytes(Vec<u8>);

impl ZeroizingPdfBytes {
    fn as_slice(&self) -> &[u8] {
        &self.0
    }
}

impl Drop for ZeroizingPdfBytes {
    fn drop(&mut self) {
        zeroize_bytes(&mut self.0);
    }
}

fn zeroize_bytes(bytes: &mut [u8]) {
    for byte in bytes {
        // SAFETY: `byte` is a valid exclusively borrowed element; volatile writes prevent dead-store
        // elimination so sensitive PDF bytes are cleared before the allocation is returned.
        unsafe {
            std::ptr::write_volatile(byte, 0);
        }
    }
    compiler_fence(Ordering::SeqCst);
}

fn validate_rendered_dimensions(width: i32, height: i32) -> ThumbnailResult<(u32, u32)> {
    let width = u32::try_from(width)
        .ok()
        .filter(|&w| w > 0 && w <= MAX_THUMBNAIL_DIMENSION)
        .ok_or(ThumbnailError::InvalidBitmapDimensions)?;
    let height = u32::try_from(height)
        .ok()
        .filter(|&h| h > 0 && h <= MAX_THUMBNAIL_DIMENSION)
        .ok_or(ThumbnailError::InvalidBitmapDimensions)?;
    Ok((width, height))
}

/// Windows Shell Thumbnail Provider implementation for `BarePDF`.
#[implement(IInitializeWithStream, IThumbnailProvider)]
pub struct BarePdfThumbnailProvider {
    hinstance: HMODULE,
    pdf_bytes: Mutex<Option<ZeroizingPdfBytes>>,
}

impl BarePdfThumbnailProvider {
    #[must_use]
    pub fn new(hinstance: HMODULE) -> Self {
        add_active_object();
        Self {
            hinstance,
            pdf_bytes: Mutex::new(None),
        }
    }

    fn initialize(&self, stream: Option<&IStream>) -> ThumbnailResult<()> {
        let stream = stream.ok_or(ThumbnailError::InvalidArgument)?;
        let pdf_bytes = read_stream(stream);
        let mut stored_bytes = self
            .pdf_bytes
            .lock()
            .map_err(|_| ThumbnailError::ProviderStatePoisoned)?;

        match pdf_bytes {
            Ok(pdf_bytes) => {
                *stored_bytes = Some(pdf_bytes);
                Ok(())
            }
            Err(error) => {
                *stored_bytes = None;
                Err(error)
            }
        }
    }

    fn get_thumbnail(&self, cx: u32) -> ThumbnailResult<HBITMAP> {
        if cx == 0 {
            return Err(ThumbnailError::InvalidArgument);
        }

        let pdf_data = {
            let mut stored_bytes = self
                .pdf_bytes
                .lock()
                .map_err(|_| ThumbnailError::ProviderStatePoisoned)?;
            stored_bytes.take().ok_or(ThumbnailError::NotInitialized)?
        };

        let (width, height, rgba) = {
            let session = acquire_pdfium_session(self.hinstance)
                .map_err(ThumbnailError::PdfiumInitialization)?;
            let document = session
                .pdfium()
                .load_pdf_from_byte_slice(pdf_data.as_slice(), None)
                .map_err(ThumbnailError::DocumentLoad)?;
            let pages = document.pages();

            if pages.is_empty() {
                return Err(ThumbnailError::EmptyDocument);
            }

            let first_page = pages.get(0).map_err(ThumbnailError::FirstPage)?;
            let page_width = first_page.width().value;
            let page_height = first_page.height().value;

            if !page_width.is_finite()
                || !page_height.is_finite()
                || page_width <= 0.0
                || page_height <= 0.0
            {
                return Err(ThumbnailError::InvalidPageDimensions);
            }

            let requested_dimension = cx.min(MAX_THUMBNAIL_DIMENSION);
            let (target_width, target_height) =
                calculate_thumbnail_dimensions(page_width, page_height, requested_dimension);
            let target_width =
                i32::try_from(target_width).map_err(|_| ThumbnailError::InvalidRenderDimensions)?;
            let target_height = i32::try_from(target_height)
                .map_err(|_| ThumbnailError::InvalidRenderDimensions)?;

            let render_config = PdfRenderConfig::new()
                .set_target_width(target_width)
                .set_target_height(target_height)
                .limit_render_image_cache_size(true);
            let bitmap = first_page
                .render_with_config(&render_config)
                .map_err(ThumbnailError::Render)?;
            let (width, height) = validate_rendered_dimensions(bitmap.width(), bitmap.height())?;
            let rgba = Zeroizing::new(bitmap.as_rgba_bytes());
            (width, height, rgba)
        };

        let result =
            create_32bit_dib_section(width, height, &rgba).ok_or(ThumbnailError::BitmapCreation);
        drop(rgba);
        result
    }
}

impl Drop for BarePdfThumbnailProvider {
    fn drop(&mut self) {
        remove_active_object();
    }
}

fn read_stream(stream: &IStream) -> ThumbnailResult<ZeroizingPdfBytes> {
    let mut buffer = ZeroizingPdfBytes(Vec::new());
    let mut chunk = Vec::new();
    chunk
        .try_reserve_exact(STREAM_CHUNK_BYTES)
        .map_err(|_| ThumbnailError::Allocation)?;
    chunk.resize(STREAM_CHUNK_BYTES, 0);

    loop {
        let mut read_bytes = 0_u32;
        // SAFETY: COM supplies a valid `IStream`; `chunk` is writable for exactly its length.
        let hresult = unsafe {
            stream.Read(
                chunk.as_mut_ptr().cast(),
                u32::try_from(chunk.len()).map_err(|_| ThumbnailError::InvalidStreamReadLength)?,
                Some(&raw mut read_bytes),
            )
        };

        if hresult.is_err() {
            return Err(ThumbnailError::StreamRead(hresult));
        }

        let read_length =
            usize::try_from(read_bytes).map_err(|_| ThumbnailError::InvalidStreamReadLength)?;
        if read_length == 0 {
            break;
        }
        if read_length > chunk.len() {
            return Err(ThumbnailError::InvalidStreamReadLength);
        }

        let new_length = buffer
            .0
            .len()
            .checked_add(read_length)
            .ok_or(ThumbnailError::StreamTooLarge)?;
        if new_length > MAX_THUMBNAIL_PDF_BYTES {
            return Err(ThumbnailError::StreamTooLarge);
        }

        buffer
            .0
            .try_reserve(read_length)
            .map_err(|_| ThumbnailError::Allocation)?;
        buffer.0.extend_from_slice(&chunk[..read_length]);
    }

    (!buffer.0.is_empty())
        .then_some(buffer)
        .ok_or(ThumbnailError::EmptyStream)
}

impl IInitializeWithStream_Impl for BarePdfThumbnailProvider_Impl {
    fn Initialize(&self, pstream: windows_core::Ref<'_, IStream>, _grfmode: u32) -> Result<()> {
        std::panic::catch_unwind(|| {
            self.initialize(pstream.as_ref())
                .map_err(ThumbnailError::into_com_error)
        })
        .unwrap_or_else(|_panic| {
            #[cfg(debug_assertions)]
            crate::debug_log("BarePdfThumbnailProvider::Initialize panicked");
            Err(Error::from(E_UNEXPECTED))
        })
    }
}

impl IThumbnailProvider_Impl for BarePdfThumbnailProvider_Impl {
    /// # Safety
    /// COM guarantees that non-null output pointers are writable for their pointed-to types for
    /// this call. Arbitrary non-null pointers cannot be validated by Rust or Windows.
    #[allow(
        clippy::not_unsafe_ptr_arg_deref,
        reason = "IThumbnailProvider's generated COM ABI exposes required raw out-pointers"
    )]
    fn GetThumbnail(
        &self,
        cx: u32,
        phbmp: *mut HBITMAP,
        pdwalpha: *mut WTS_ALPHATYPE,
    ) -> Result<()> {
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if !crate::is_aligned_mut_ptr(phbmp) || !crate::is_aligned_mut_ptr(pdwalpha) {
                return Err(Error::from(E_POINTER));
            }

            // SAFETY: COM caller contract documented above guarantees both non-null, aligned outputs are valid.
            unsafe {
                *phbmp = HBITMAP::default();
                *pdwalpha = WTSAT_UNKNOWN;
            }

            let hbitmap = self
                .get_thumbnail(cx)
                .map_err(ThumbnailError::into_com_error)?;
            // SAFETY: COM caller contract documented above guarantees both outputs remain valid.
            unsafe {
                *phbmp = hbitmap;
                *pdwalpha = WTSAT_ARGB;
            }
            Ok(())
        }));

        res.unwrap_or_else(|_panic| {
            #[cfg(debug_assertions)]
            crate::debug_log("BarePdfThumbnailProvider::GetThumbnail panicked");
            Err(Error::from(E_UNEXPECTED))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn get_thumbnail_rejects_null_and_misaligned_pointers() {
        let provider: IThumbnailProvider =
            BarePdfThumbnailProvider::new(HMODULE(std::ptr::null_mut())).into();

        // Null pointers
        // SAFETY: Testing that GetThumbnail rejects null output pointers with E_POINTER before dereferencing.
        let res = unsafe { provider.GetThumbnail(256, std::ptr::null_mut(), std::ptr::null_mut()) };
        assert_eq!(res.unwrap_err().code(), E_POINTER);

        // Misaligned non-null pointer for phbmp (never dereferenced)
        let mut alpha: WTS_ALPHATYPE = WTSAT_UNKNOWN;
        let misaligned_phbmp = std::ptr::without_provenance_mut::<HBITMAP>(1);
        // SAFETY: Testing that GetThumbnail rejects misaligned `phbmp` with E_POINTER before dereferencing.
        let res = unsafe { provider.GetThumbnail(256, misaligned_phbmp, &raw mut alpha) };
        assert_eq!(res.unwrap_err().code(), E_POINTER);

        // Misaligned non-null pointer for pdwalpha (never dereferenced)
        let mut hbmp: HBITMAP = HBITMAP::default();
        let misaligned_pdwalpha = std::ptr::without_provenance_mut::<WTS_ALPHATYPE>(1);
        // SAFETY: Testing that GetThumbnail rejects misaligned `pdwalpha` with E_POINTER before dereferencing.
        let res = unsafe { provider.GetThumbnail(256, &raw mut hbmp, misaligned_pdwalpha) };
        assert_eq!(res.unwrap_err().code(), E_POINTER);
    }

    #[test]
    fn get_thumbnail_releases_pdf_bytes_buffer_after_call() {
        let provider = BarePdfThumbnailProvider::new(HMODULE(std::ptr::null_mut()));
        let payload = ZeroizingPdfBytes(vec![b'%'; 4096]);

        {
            let mut guard = provider.pdf_bytes.lock().unwrap();
            *guard = Some(payload);
        }

        // Calling get_thumbnail consumes the buffer via `Option::take` and drops it.
        let _ = provider.get_thumbnail(256);

        assert!(provider.pdf_bytes.lock().unwrap().is_none());
    }

    #[test]
    fn zeroize_bytes_clears_sensitive_payload() {
        let mut payload = vec![0xAB_u8; 64];
        zeroize_bytes(&mut payload);
        assert!(payload.iter().all(|&b| b == 0));
    }

    #[test]
    fn validate_rendered_dimensions_enforces_positive_and_max_cap() {
        let max_dim_i32 = i32::try_from(MAX_THUMBNAIL_DIMENSION).expect("max dim fits in i32");
        assert!(matches!(
            validate_rendered_dimensions(0, 128),
            Err(ThumbnailError::InvalidBitmapDimensions)
        ));
        assert!(matches!(
            validate_rendered_dimensions(-1, 128),
            Err(ThumbnailError::InvalidBitmapDimensions)
        ));
        assert!(matches!(
            validate_rendered_dimensions(128, 0),
            Err(ThumbnailError::InvalidBitmapDimensions)
        ));
        assert!(matches!(
            validate_rendered_dimensions(max_dim_i32 + 1, 128),
            Err(ThumbnailError::InvalidBitmapDimensions)
        ));
        assert!(matches!(
            validate_rendered_dimensions(128, max_dim_i32 + 1),
            Err(ThumbnailError::InvalidBitmapDimensions)
        ));
        assert_eq!(
            validate_rendered_dimensions(1, 1).expect("1x1 valid"),
            (1, 1)
        );
        assert_eq!(
            validate_rendered_dimensions(max_dim_i32, max_dim_i32).expect("max cap valid"),
            (MAX_THUMBNAIL_DIMENSION, MAX_THUMBNAIL_DIMENSION)
        );
    }
}
