use crate::png_stream::{
    flush_deflate_block, write_streamed_chunk, StreamingAdler32, StreamingCrc32, MAX_DEFLATE_BLOCK,
};
use barepdf_core::{EncodedImageFormat, ImageEncodeError, ImageEncoder, RawBitmap};
use std::fs::{self, OpenOptions};
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, Default)]
pub struct LinuxImageEncoder;

impl ImageEncoder for LinuxImageEncoder {
    fn encode_rgba(
        &self,
        output: &Path,
        bitmap: &RawBitmap,
        format: EncodedImageFormat,
        dpi: u16,
    ) -> Result<(), ImageEncodeError> {
        if dpi == 0 {
            return Err(ImageEncodeError::new("image DPI must be greater than zero"));
        }
        match format {
            EncodedImageFormat::Png => {}
            EncodedImageFormat::Jpeg { quality } => {
                if !(1..=100).contains(&quality) {
                    return Err(ImageEncodeError::new(
                        "JPEG quality must be between 1 and 100",
                    ));
                }
                return Err(ImageEncodeError::new(
                    "JPEG encoding is not supported on Linux without an external codec; export as PNG instead",
                ));
            }
        }

        let (mut reservation, file) = OutputReservation::create(output)?;
        {
            let mut writer = BufWriter::with_capacity(64 * 1024, file);
            write_rgba_png(bitmap, dpi, &mut writer)?;
            writer
                .into_inner()
                .map_err(|err| ImageEncodeError::from_io(err.into_error()))?
                .sync_all()
                .map_err(ImageEncodeError::from_io)?;
        }
        reservation.commit();
        Ok(())
    }
}

struct OutputReservation {
    path: Option<PathBuf>,
}

impl OutputReservation {
    fn create(path: &Path) -> Result<(Self, fs::File), ImageEncodeError> {
        let file = OpenOptions::new()
            .read(true)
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

fn write_rgba_png<W: Write + Seek>(
    bitmap: &RawBitmap,
    dpi: u16,
    writer: &mut W,
) -> Result<(), ImageEncodeError> {
    let width = bitmap.width();
    let height = bitmap.height();
    let row_bytes = usize::try_from(width)
        .ok()
        .and_then(|w| w.checked_mul(4))
        .ok_or_else(|| ImageEncodeError::new("PNG row stride overflow"))?;
    let filtered_row_len = row_bytes
        .checked_add(1)
        .ok_or_else(|| ImageEncodeError::new("PNG filtered row overflow"))?;
    let height_usize =
        usize::try_from(height).map_err(|_| ImageEncodeError::new("PNG height overflow"))?;
    let total_filtered_len = height_usize
        .checked_mul(filtered_row_len)
        .ok_or_else(|| ImageEncodeError::new("PNG image size overflow"))?;

    write_png_headers(writer, width, height, dpi)?;
    write_png_idat(
        writer,
        bitmap.pixels(),
        height_usize,
        row_bytes,
        filtered_row_len,
        total_filtered_len,
    )?;
    write_streamed_chunk(writer, *b"IEND", &[]).map_err(ImageEncodeError::from_io)?;
    Ok(())
}

fn write_png_headers<W: Write>(
    writer: &mut W,
    width: u32,
    height: u32,
    dpi: u16,
) -> Result<(), ImageEncodeError> {
    writer
        .write_all(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A])
        .map_err(ImageEncodeError::from_io)?;

    let mut ihdr = [0_u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 6; // RGBA color type
    write_streamed_chunk(writer, *b"IHDR", &ihdr).map_err(ImageEncodeError::from_io)?;

    // Convert DPI (dots per inch) to pixels per meter: round(dpi / 0.0254)
    let ppm = (u32::from(dpi) * 10_000 + 127) / 254;
    let mut phys = [0_u8; 9];
    phys[0..4].copy_from_slice(&ppm.to_be_bytes());
    phys[4..8].copy_from_slice(&ppm.to_be_bytes());
    phys[8] = 1; // meters
    write_streamed_chunk(writer, *b"pHYs", &phys).map_err(ImageEncodeError::from_io)
}

fn write_png_idat<W: Write + Seek>(
    writer: &mut W,
    rgba: &[u8],
    height_usize: usize,
    row_bytes: usize,
    filtered_row_len: usize,
    total_filtered_len: usize,
) -> Result<(), ImageEncodeError> {
    let idat_len_pos = writer
        .stream_position()
        .map_err(ImageEncodeError::from_io)?;
    writer
        .write_all(&[0_u8; 4])
        .map_err(ImageEncodeError::from_io)?;
    writer
        .write_all(b"IDAT")
        .map_err(ImageEncodeError::from_io)?;

    let mut idat_crc = StreamingCrc32::new();
    idat_crc.update(b"IDAT");
    let mut adler = StreamingAdler32::new();
    let mut idat_len = 0_u64;

    let zlib_header = [0x78_u8, 0x01_u8];
    writer
        .write_all(&zlib_header)
        .map_err(ImageEncodeError::from_io)?;
    idat_crc.update(&zlib_header);
    idat_len += 2;

    let mut block_buf = Vec::new();
    block_buf
        .try_reserve_exact(MAX_DEFLATE_BLOCK)
        .map_err(|_| ImageEncodeError::new("insufficient memory for PNG DEFLATE block"))?;
    let mut row_buf = Vec::new();
    row_buf
        .try_reserve_exact(filtered_row_len)
        .map_err(|_| ImageEncodeError::new("insufficient memory for PNG scanline"))?;

    let mut emitted_filtered = 0_usize;
    for row in 0..height_usize {
        row_buf.clear();
        row_buf.push(0_u8); // filter type None
        let start = row * row_bytes;
        row_buf.extend_from_slice(&rgba[start..start + row_bytes]);
        adler.update(&row_buf);

        let mut slice = row_buf.as_slice();
        while !slice.is_empty() {
            let space = MAX_DEFLATE_BLOCK - block_buf.len();
            let take = space.min(slice.len());
            block_buf.extend_from_slice(&slice[..take]);
            slice = &slice[take..];
            emitted_filtered += take;
            if block_buf.len() == MAX_DEFLATE_BLOCK {
                let is_last = emitted_filtered == total_filtered_len;
                flush_deflate_block(
                    &mut block_buf,
                    is_last,
                    writer,
                    &mut idat_crc,
                    &mut idat_len,
                )
                .map_err(ImageEncodeError::from_io)?;
            }
        }
    }
    flush_deflate_block(&mut block_buf, true, writer, &mut idat_crc, &mut idat_len)
        .map_err(ImageEncodeError::from_io)?;

    let adler_bytes = adler.finalize().to_be_bytes();
    writer
        .write_all(&adler_bytes)
        .map_err(ImageEncodeError::from_io)?;
    idat_crc.update(&adler_bytes);
    idat_len += 4;

    let idat_crc_bytes = idat_crc.finalize().to_be_bytes();
    writer
        .write_all(&idat_crc_bytes)
        .map_err(ImageEncodeError::from_io)?;

    let end_pos = writer
        .stream_position()
        .map_err(ImageEncodeError::from_io)?;
    let idat_len_u32 =
        u32::try_from(idat_len).map_err(|_| ImageEncodeError::new("PNG IDAT chunk overflow"))?;
    writer
        .seek(SeekFrom::Start(idat_len_pos))
        .map_err(ImageEncodeError::from_io)?;
    writer
        .write_all(&idat_len_u32.to_be_bytes())
        .map_err(ImageEncodeError::from_io)?;
    writer
        .seek(SeekFrom::Start(end_pos))
        .map_err(ImageEncodeError::from_io)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn encodes_valid_rgba_png_with_ihdr_phys_and_iend() {
        let dir = tempdir().expect("tempdir");
        let output = dir.path().join("page.png");
        let bitmap = RawBitmap::new(
            2,
            2,
            vec![
                255, 0, 0, 255, 0, 255, 0, 128, 0, 0, 255, 255, 255, 255, 255, 64,
            ],
        )
        .expect("bitmap");

        LinuxImageEncoder
            .encode_rgba(&output, &bitmap, EncodedImageFormat::Png, 150)
            .expect("png encoding succeeds");

        let bytes = fs::read(&output).expect("read png");
        assert!(bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]));
        assert_eq!(&bytes[12..16], b"IHDR");
        assert_eq!(
            u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]),
            2
        );
        assert_eq!(
            u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]),
            2
        );
        assert_eq!(bytes[24], 8);
        assert_eq!(bytes[25], 6);
        assert!(bytes.windows(4).any(|w| w == b"pHYs"));
        assert!(bytes.windows(4).any(|w| w == b"IDAT"));
        assert_eq!(
            &bytes[bytes.len() - 12..],
            &[0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82]
        );
    }

    #[test]
    fn rejects_zero_dpi_existing_output_and_jpeg_format() {
        let dir = tempdir().expect("tempdir");
        let bitmap = RawBitmap::new(1, 1, vec![0, 0, 0, 255]).expect("bitmap");

        let zero_dpi_path = dir.path().join("zero_dpi.png");
        assert!(LinuxImageEncoder
            .encode_rgba(&zero_dpi_path, &bitmap, EncodedImageFormat::Png, 0)
            .is_err());

        let existing_path = dir.path().join("existing.png");
        fs::write(&existing_path, b"keep").expect("write existing");
        assert!(LinuxImageEncoder
            .encode_rgba(&existing_path, &bitmap, EncodedImageFormat::Png, 150)
            .is_err());
        assert_eq!(fs::read(&existing_path).expect("read"), b"keep");

        let jpeg_path = dir.path().join("page.jpg");
        assert!(LinuxImageEncoder
            .encode_rgba(
                &jpeg_path,
                &bitmap,
                EncodedImageFormat::Jpeg { quality: 90 },
                150
            )
            .is_err());
        assert!(!jpeg_path.exists());
    }
}
