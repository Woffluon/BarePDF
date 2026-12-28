use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::marker::PhantomData;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use barepdf_core::{EncodedImageFormat, ImageDecoder, ImageEncodeError, ImageEncoder, RawBitmap};
use windows::core::PWSTR;
use windows::Win32::Foundation::{HGLOBAL, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatJpeg, GUID_ContainerFormatPng,
    GUID_WICPixelFormat24bppBGR, GUID_WICPixelFormat32bppBGRA, GUID_WICPixelFormat32bppRGBA,
    IWICBitmapEncoder, IWICBitmapFrameEncode, IWICImagingFactory, IWICPalette,
    WICBitmapDitherTypeNone, WICBitmapEncoderNoCache, WICBitmapPaletteTypeCustom,
    WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
};
use windows::Win32::System::Com::StructuredStorage::{
    CreateStreamOnHGlobal, IPropertyBag2, PROPBAG2,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, IStream, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED, STREAM_SEEK_SET,
};
use windows::Win32::System::Variant::{VARIANT, VT_R4};

#[derive(Debug, Clone, Copy, Default)]
pub struct WindowsImageEncoder;

#[derive(Debug, Clone, Copy, Default)]
pub struct WindowsImageDecoder;

impl ImageDecoder for WindowsImageDecoder {
    fn decode_rgba(&self, path: &Path) -> Result<RawBitmap, ImageEncodeError> {
        decode_image_rgba(path)
    }
}

impl ImageEncoder for WindowsImageEncoder {
    fn encode_rgba(
        &self,
        output: &Path,
        bitmap: &RawBitmap,
        format: EncodedImageFormat,
        dpi: u16,
    ) -> Result<(), ImageEncodeError> {
        let format = WicFormat::try_from(format)?;
        if dpi == 0 {
            return Err(ImageEncodeError::new("image DPI must be greater than zero"));
        }

        let (mut reservation, mut file) = OutputReservation::create(output)?;
        let stream = encode_with_wic(bitmap, format, dpi)?;
        write_stream_to_file(&stream, &mut file)?;
        file.sync_all().map_err(ImageEncodeError::from_io)?;
        reservation.commit();
        Ok(())
    }
}

#[derive(Debug, Clone, Copy)]
enum WicFormat {
    Png,
    Jpeg { quality: u8 },
}

impl TryFrom<EncodedImageFormat> for WicFormat {
    type Error = ImageEncodeError;

    fn try_from(format: EncodedImageFormat) -> Result<Self, Self::Error> {
        match format {
            EncodedImageFormat::Png => Ok(Self::Png),
            EncodedImageFormat::Jpeg { quality } if (1..=100).contains(&quality) => {
                Ok(Self::Jpeg { quality })
            }
            EncodedImageFormat::Jpeg { .. } => Err(ImageEncodeError::new(
                "JPEG quality must be between 1 and 100",
            )),
        }
    }
}

fn encode_with_wic(
    bitmap: &RawBitmap,
    format: WicFormat,
    dpi: u16,
) -> Result<IStream, ImageEncodeError> {
    let _apartment = ComApartment::initialize()?;
    let factory: IWICImagingFactory = unsafe {
        // SAFETY: COM is initialized for this thread. The CLSID and requested interface are the
        // documented in-process Windows Imaging Component factory pair, with no outer aggregate.
        CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
    }
    .map_err(|error| wic_error("could not create the WIC imaging factory", &error))?;

    // SAFETY: `HGLOBAL::default()` allocates a COM-owned in-memory stream so the caller's
    // `CREATE_NEW` file handle is never closed and reopened by filename (eliminating TOCTOU).
    let stream = unsafe { CreateStreamOnHGlobal(HGLOBAL::default(), true) }
        .map_err(|error| wic_error("could not create the WIC output stream", &error))?;

    let container = match format {
        WicFormat::Png => &GUID_ContainerFormatPng,
        WicFormat::Jpeg { .. } => &GUID_ContainerFormatJpeg,
    };
    let encoder = unsafe {
        // SAFETY: `factory` is live; both GUID pointers remain valid for the duration of the call.
        factory.CreateEncoder(container, std::ptr::null())
    }
    .map_err(|error| wic_error("could not create the requested WIC encoder", &error))?;
    unsafe {
        // SAFETY: `encoder` and `stream` are live COM interfaces owned by this thread.
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)
    }
    .map_err(|error| wic_error("could not initialize the WIC encoder", &error))?;

    let (frame, options) = create_frame(&encoder)?;
    if let WicFormat::Jpeg { quality } = format {
        set_jpeg_quality(&options, quality)?;
    }
    unsafe {
        // SAFETY: `options` was returned for this exact frame and remains live through the call.
        frame.Initialize(&options)
    }
    .map_err(|error| wic_error("could not initialize the WIC frame", &error))?;
    unsafe {
        // SAFETY: Bitmap dimensions were validated by RawBitmap construction and are passed
        // unchanged to the frame created above.
        frame.SetSize(bitmap.width(), bitmap.height())
    }
    .map_err(|error| wic_error("could not set the WIC frame size", &error))?;
    unsafe {
        // SAFETY: The finite integer DPI value is converted losslessly to f64 for WIC metadata.
        frame.SetResolution(f64::from(dpi), f64::from(dpi))
    }
    .map_err(|error| wic_error("could not set the WIC frame resolution", &error))?;

    write_bitmap(&frame, bitmap, format)?;
    unsafe {
        // SAFETY: All frame metadata and pixel rows have been supplied successfully.
        frame.Commit()
    }
    .map_err(|error| wic_error("could not commit the WIC frame", &error))?;
    unsafe {
        // SAFETY: The encoder owns exactly the committed frame and live output stream above.
        encoder.Commit()
    }
    .map_err(|error| wic_error("could not commit the WIC image", &error))?;
    Ok(stream)
}

fn write_stream_to_file(stream: &IStream, file: &mut File) -> Result<(), ImageEncodeError> {
    const CHUNK_SIZE: usize = 64 * 1024;
    // SAFETY: `stream` is a live COM memory stream positioned at end-of-write.
    unsafe { stream.Seek(0, STREAM_SEEK_SET, None) }
        .map_err(|error| wic_error("could not rewind the WIC output stream", &error))?;
    let mut chunk = vec![0_u8; CHUNK_SIZE];
    loop {
        let mut read_bytes = 0_u32;
        let max_len = u32::try_from(chunk.len()).unwrap_or(u32::MAX);
        // SAFETY: `chunk` is writable for `max_len` bytes and `read_bytes` is a valid out-pointer.
        let hr = unsafe {
            stream.Read(
                chunk.as_mut_ptr().cast(),
                max_len,
                Some(&raw mut read_bytes),
            )
        };
        if hr.is_err() {
            return Err(wic_error(
                "could not read the WIC output stream",
                &windows::core::Error::from_hresult(hr),
            ));
        }
        let read_len = usize::try_from(read_bytes)
            .map_err(|_| ImageEncodeError::new("WIC stream reported invalid read length"))?;
        if read_len == 0 {
            break;
        }
        if read_len > chunk.len() {
            return Err(ImageEncodeError::new(
                "WIC stream reported read length exceeding chunk size",
            ));
        }
        file.write_all(&chunk[..read_len])
            .map_err(ImageEncodeError::from_io)?;
    }
    Ok(())
}

fn create_frame(
    encoder: &IWICBitmapEncoder,
) -> Result<(IWICBitmapFrameEncode, IPropertyBag2), ImageEncodeError> {
    let mut frame = None;
    let mut options = None;
    unsafe {
        // SAFETY: Both out-parameters point to initialized Option storage and `encoder` is live.
        encoder.CreateNewFrame(&raw mut frame, &raw mut options)
    }
    .map_err(|error| wic_error("could not create the WIC image frame", &error))?;
    let frame = frame.ok_or_else(|| ImageEncodeError::new("WIC returned no image frame"))?;
    let options = options.ok_or_else(|| ImageEncodeError::new("WIC returned no frame options"))?;
    Ok((frame, options))
}

fn set_jpeg_quality(options: &IPropertyBag2, quality: u8) -> Result<(), ImageEncodeError> {
    let mut name = "ImageQuality\0".encode_utf16().collect::<Vec<_>>();
    let property = PROPBAG2 {
        vt: VT_R4,
        pstrName: PWSTR(name.as_mut_ptr()),
        ..PROPBAG2::default()
    };
    let value = VARIANT::from(f32::from(quality) / 100.0);
    unsafe {
        // SAFETY: The property name and VARIANT remain live for the synchronous write. WIC owns
        // neither pointer after the call returns.
        options.Write(1, &raw const property, &raw const value)
    }
    .map_err(|error| wic_error("could not set WIC JPEG quality", &error))
}

fn write_bitmap(
    frame: &IWICBitmapFrameEncode,
    bitmap: &RawBitmap,
    format: WicFormat,
) -> Result<(), ImageEncodeError> {
    match format {
        WicFormat::Png => write_png_rows(frame, bitmap),
        WicFormat::Jpeg { .. } => write_jpeg_rows(frame, bitmap),
    }
}

fn write_png_rows(
    frame: &IWICBitmapFrameEncode,
    bitmap: &RawBitmap,
) -> Result<(), ImageEncodeError> {
    let mut pixel_format = GUID_WICPixelFormat32bppBGRA;
    unsafe {
        // SAFETY: WIC may update the live GUID to its negotiated format.
        frame.SetPixelFormat(&raw mut pixel_format)
    }
    .map_err(|error| wic_error("could not set the WIC PNG pixel format", &error))?;
    if pixel_format != GUID_WICPixelFormat32bppBGRA {
        return Err(ImageEncodeError::new(
            "the WIC PNG encoder does not support BGRA pixels",
        ));
    }

    let stride = bitmap
        .width()
        .checked_mul(4)
        .ok_or_else(|| ImageEncodeError::new("PNG row stride overflow"))?;
    let stride_len = usize::try_from(stride)
        .map_err(|_| ImageEncodeError::new("PNG output row is too large"))?;
    let mut output_row = vec![0_u8; stride_len];
    for source_row in bitmap.pixels().chunks_exact(stride_len) {
        for (rgba, bgra) in source_row
            .as_chunks::<4>()
            .0
            .iter()
            .zip(output_row.as_chunks_mut::<4>().0.iter_mut())
        {
            *bgra = [rgba[2], rgba[1], rgba[0], rgba[3]];
        }
        unsafe {
            // SAFETY: `output_row` contains exactly one tightly packed BGRA row and WIC consumes
            // it synchronously before the next iteration.
            frame.WritePixels(1, stride, &output_row)
        }
        .map_err(|error| wic_error("could not write WIC PNG pixels", &error))?;
    }
    Ok(())
}

fn write_jpeg_rows(
    frame: &IWICBitmapFrameEncode,
    bitmap: &RawBitmap,
) -> Result<(), ImageEncodeError> {
    let mut pixel_format = GUID_WICPixelFormat24bppBGR;
    unsafe {
        // SAFETY: WIC may update the live GUID to its negotiated format.
        frame.SetPixelFormat(&raw mut pixel_format)
    }
    .map_err(|error| wic_error("could not set the WIC JPEG pixel format", &error))?;
    if pixel_format != GUID_WICPixelFormat24bppBGR {
        return Err(ImageEncodeError::new(
            "the WIC JPEG encoder does not support BGR pixels",
        ));
    }

    let source_stride = usize::try_from(bitmap.width())
        .ok()
        .and_then(|width| width.checked_mul(4))
        .ok_or_else(|| ImageEncodeError::new("JPEG source row stride overflow"))?;
    let output_stride = bitmap
        .width()
        .checked_mul(3)
        .ok_or_else(|| ImageEncodeError::new("JPEG output row stride overflow"))?;
    let output_len = usize::try_from(output_stride)
        .map_err(|_| ImageEncodeError::new("JPEG output row is too large"))?;
    let mut output_row = vec![0_u8; output_len];

    for source_row in bitmap.pixels().chunks_exact(source_stride) {
        for (rgba, bgr) in source_row
            .as_chunks::<4>()
            .0
            .iter()
            .zip(output_row.as_chunks_mut::<3>().0.iter_mut())
        {
            *bgr = [rgba[2], rgba[1], rgba[0]];
        }
        unsafe {
            // SAFETY: `output_row` contains exactly one tightly packed BGR row with the stride
            // negotiated above; WIC consumes it synchronously before the next iteration.
            frame.WritePixels(1, output_stride, &output_row)
        }
        .map_err(|error| wic_error("could not write WIC JPEG pixels", &error))?;
    }
    Ok(())
}

fn wic_error(operation: &'static str, error: &windows::core::Error) -> ImageEncodeError {
    tracing::warn!(operation, hresult = ?error.code(), "WIC imaging operation failed");
    ImageEncodeError::with_source(format!("{operation}: {error}"), error.clone())
}

struct OutputReservation {
    path: Option<PathBuf>,
}

impl OutputReservation {
    fn create(path: &Path) -> Result<(Self, File), ImageEncodeError> {
        // Reserve the target path atomically with `CREATE_NEW` (`create_new(true)`) and retain
        // the open handle until encoding and `sync_all()` complete, avoiding filename TOCTOU.
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(ImageEncodeError::from_io)?;
        Ok((
            Self {
                path: Some(path.to_owned()),
            },
            file,
        ))
    }

    fn commit(&mut self) {
        self.path = None;
    }
}

impl Drop for OutputReservation {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_file(path);
        }
    }
}

struct ComApartment {
    uninitialize: bool,
    _not_send_or_sync: PhantomData<*mut ()>,
}

impl ComApartment {
    fn initialize() -> Result<Self, ImageEncodeError> {
        let result = unsafe {
            // SAFETY: Null reserved pointer is required. Uses STA to match `window_chrome`
            // (`ITaskbarList2`); WIC supports both STA and MTA, and `RPC_E_CHANGED_MODE` is handled
            // gracefully when called from an already-initialized MTA worker thread.
            CoInitializeEx(None, COINIT_APARTMENTTHREADED)
        };
        if result.is_ok() {
            Ok(Self {
                uninitialize: true,
                _not_send_or_sync: PhantomData,
            })
        } else if result == RPC_E_CHANGED_MODE {
            Ok(Self {
                uninitialize: false,
                _not_send_or_sync: PhantomData,
            })
        } else {
            tracing::warn!(hresult = ?result, "Failed to initialize COM apartment for WIC");
            let error = windows::core::Error::from_hresult(result);
            Err(ImageEncodeError::with_source(
                format!("could not initialize COM for WIC: {error}"),
                error,
            ))
        }
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.uninitialize {
            unsafe {
                // SAFETY: This guard records one successful CoInitializeEx call on this thread and
                // is dropped on the same stack before the thread can terminate.
                CoUninitialize();
            }
        }
    }
}

const MAX_DECODE_IMAGE_FILE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_DECODED_RGBA_BYTES: usize = 64 * 1024 * 1024;

fn allocate_decoded_rgba_buffer(
    width: u32,
    height: u32,
) -> Result<(u32, Vec<u8>), ImageEncodeError> {
    if width == 0 || height == 0 || width > 8192 || height > 8192 {
        return Err(ImageEncodeError::new(
            "decoded image dimensions are invalid or exceed 8192x8192",
        ));
    }

    let stride = width
        .checked_mul(4)
        .ok_or_else(|| ImageEncodeError::new("decoded image row stride overflow"))?;
    let total_bytes = usize::try_from(stride)
        .ok()
        .and_then(|s| usize::try_from(height).ok()?.checked_mul(s))
        .ok_or_else(|| ImageEncodeError::new("decoded image buffer size overflow"))?;
    if total_bytes > MAX_DECODED_RGBA_BYTES {
        return Err(ImageEncodeError::new(
            "decoded RGBA image exceeds the 64 MiB memory limit",
        ));
    }

    let mut rgba_pixels = Vec::new();
    rgba_pixels.try_reserve_exact(total_bytes).map_err(|_| {
        ImageEncodeError::new("insufficient memory to allocate decoded image buffer")
    })?;
    rgba_pixels.resize(total_bytes, 0_u8);
    Ok((stride, rgba_pixels))
}

/// Decodes a PNG or JPEG image file into a 32-bit RGBA [`RawBitmap`] using Windows WIC.
///
/// # Errors
///
/// Returns [`ImageEncodeError`] when COM/WIC initialization, image decoding, pixel format
/// conversion, or buffer allocation fails.
pub fn decode_image_rgba(path: &Path) -> Result<RawBitmap, ImageEncodeError> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
        .map_err(|error| {
            ImageEncodeError::with_source(format!("could not open image file: {error}"), error)
        })?;
    let metadata = file.metadata().map_err(|error| {
        ImageEncodeError::with_source(format!("could not inspect image file: {error}"), error)
    })?;
    if !metadata.is_file()
        || (metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0
        || metadata.len() > MAX_DECODE_IMAGE_FILE_BYTES
    {
        return Err(ImageEncodeError::new(
            "image file is not a regular non-reparse file or exceeds the 64 MiB limit",
        ));
    }

    // Read from the single opened handle so the 64 MiB limit and reparse check cannot be bypassed
    // via a path-swap TOCTOU race between validation and WIC decoding.
    let expected_len = usize::try_from(metadata.len())
        .map_err(|_| ImageEncodeError::new("image file exceeds address space"))?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(expected_len)
        .map_err(|_| ImageEncodeError::new("insufficient memory to read image file"))?;
    file.take(MAX_DECODE_IMAGE_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(ImageEncodeError::from_io)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_DECODE_IMAGE_FILE_BYTES {
        return Err(ImageEncodeError::new("image file exceeds the 64 MiB limit"));
    }

    let _apartment = ComApartment::initialize()?;
    let factory: IWICImagingFactory = unsafe {
        // SAFETY: COM is initialized for this thread; CLSID and interface match in-process WIC.
        CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
    }
    .map_err(|error| wic_error("could not create the WIC imaging factory", &error))?;

    let stream = unsafe {
        // SAFETY: `factory` is a live WIC factory on this thread.
        factory.CreateStream()
    }
    .map_err(|error| wic_error("could not create the WIC input stream", &error))?;
    unsafe {
        // SAFETY: `bytes` remains alive and unmodified until after `decoder`, `frame`, and
        // `converter` finish reading and are dropped at the end of this function.
        stream.InitializeFromMemory(&bytes)
    }
    .map_err(|error| wic_error("could not initialize the WIC input stream", &error))?;

    let decoder = unsafe {
        // SAFETY: `factory` and `stream` are live COM interfaces on this thread.
        factory.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
    }
    .map_err(|error| wic_error("could not decode the selected image file", &error))?;

    let frame = unsafe {
        // SAFETY: `decoder` is a live WIC decoder on this thread.
        decoder.GetFrame(0)
    }
    .map_err(|error| wic_error("could not read the first image frame", &error))?;

    let converter = unsafe {
        // SAFETY: `factory` is a live WIC factory on this thread.
        factory.CreateFormatConverter()
    }
    .map_err(|error| wic_error("could not create the WIC format converter", &error))?;

    unsafe {
        // SAFETY: `frame` and `converter` are live COM interfaces; GUID pointer is static.
        converter.Initialize(
            &frame,
            &GUID_WICPixelFormat32bppRGBA,
            WICBitmapDitherTypeNone,
            None::<&IWICPalette>,
            0.0,
            WICBitmapPaletteTypeCustom,
        )
    }
    .map_err(|error| wic_error("could not initialize RGBA format conversion", &error))?;

    let mut width = 0_u32;
    let mut height = 0_u32;
    unsafe {
        // SAFETY: Out-pointers reference valid stack u32 variables.
        converter.GetSize(&raw mut width, &raw mut height)
    }
    .map_err(|error| wic_error("could not read decoded image dimensions", &error))?;

    let (stride, mut rgba_pixels) = allocate_decoded_rgba_buffer(width, height)?;
    unsafe {
        // SAFETY: `rgba_pixels` has exact capacity `stride * height` for all rows of the frame.
        converter.CopyPixels(std::ptr::null(), stride, &mut rgba_pixels)
    }
    .map_err(|error| wic_error("could not copy decoded RGBA pixels", &error))?;

    RawBitmap::new(width, height, rgba_pixels)
        .map_err(|error| ImageEncodeError::with_source(error.to_string(), error))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn encode_and_decode_png_roundtrips_rgba_pixels() {
        let dir = tempdir().unwrap();
        let png_path = dir.path().join("sig.png");
        let original = RawBitmap::new(
            2,
            2,
            vec![
                10, 20, 30, 255, 40, 50, 60, 128, 70, 80, 90, 255, 200, 150, 100, 64,
            ],
        )
        .unwrap();

        WindowsImageEncoder
            .encode_rgba(&png_path, &original, EncodedImageFormat::Png, 150)
            .unwrap();

        let decoded = decode_image_rgba(&png_path).unwrap();
        assert_eq!(decoded, original);
    }

    #[test]
    fn com_apartment_initializes_and_is_thread_bound() {
        // Verify PhantomData<*mut ()> is zero-sized and ComApartment initializes/drops cleanly
        assert_eq!(
            std::mem::size_of::<ComApartment>(),
            std::mem::size_of::<bool>()
        );
        let apt1 = ComApartment::initialize().expect("first COM apartment init succeeds");
        let apt2 = ComApartment::initialize().expect("nested COM apartment init succeeds");
        drop(apt2);
        drop(apt1);
    }

    #[test]
    fn output_reservation_releases_handle_for_wic_and_cleans_up_on_drop() {
        let dir = tempdir().unwrap();
        let reserved_path = dir.path().join("reserved.png");

        let reservation = OutputReservation::create(&reserved_path).unwrap();
        assert!(reserved_path.exists());
        // Verify a second create_new on the same path fails while reserved
        assert!(OutputReservation::create(&reserved_path).is_err());

        // Dropping uncommitted reservation removes the file
        drop(reservation);
        assert!(!reserved_path.exists());
    }

    #[test]
    fn decode_image_rgba_rejects_files_exceeding_64_mib() {
        let dir = tempdir().unwrap();
        let oversized_path = dir.path().join("oversized.png");
        let file = fs::File::create(&oversized_path).unwrap();
        file.set_len(MAX_DECODE_IMAGE_FILE_BYTES + 1).unwrap();
        drop(file);

        let err = decode_image_rgba(&oversized_path).unwrap_err();
        assert!(err.to_string().contains("64 MiB"));
    }

    #[test]
    fn allocate_decoded_rgba_buffer_enforces_64_mib_cap() {
        assert!(allocate_decoded_rgba_buffer(8192, 8192).is_err());
        assert!(allocate_decoded_rgba_buffer(4097, 4096).is_err());
        let (stride, pixels) = allocate_decoded_rgba_buffer(16, 16).unwrap();
        assert_eq!(stride, 64);
        assert_eq!(pixels.len(), 1024);
    }

    #[test]
    fn decode_image_rgba_rejects_symlink_reparse_point_when_supported() {
        let dir = tempdir().unwrap();
        let real_path = dir.path().join("real.png");
        let link_path = dir.path().join("link.png");
        let original = RawBitmap::new(1, 1, vec![10, 20, 30, 255]).unwrap();
        WindowsImageEncoder
            .encode_rgba(&real_path, &original, EncodedImageFormat::Png, 96)
            .unwrap();

        match std::os::windows::fs::symlink_file(&real_path, &link_path) {
            Ok(()) => {
                assert!(decode_image_rgba(&link_path).is_err());
            }
            Err(err) if err.raw_os_error() == Some(1314) => {
                // ERROR_PRIVILEGE_NOT_HELD: creating symlinks requires Developer Mode or admin.
            }
            Err(err) => panic!("unexpected symlink error: {err}"),
        }
    }

    #[test]
    fn image_encode_error_preserves_source_chain_for_io_and_wic_errors() {
        use std::error::Error;

        let dir = tempdir().unwrap();
        let missing = dir.path().join("missing.png");
        let io_err = decode_image_rgba(&missing).unwrap_err();
        assert!(io_err.to_string().contains("could not open image file"));
        let source = io_err.source().expect("io source error must be preserved");
        assert!(source.downcast_ref::<std::io::Error>().is_some());

        let com_err = windows::core::Error::from_hresult(windows::core::HRESULT(-2147467259));
        let wic = wic_error("could not decode test image", &com_err);
        assert!(wic.to_string().contains("could not decode test image"));
        let wic_source = wic.source().expect("WIC source error must be preserved");
        assert!(wic_source.downcast_ref::<windows::core::Error>().is_some());
    }
}
