use barepdf_core::{ImageDecoder, ImageEncodeError, RawBitmap};
use std::path::Path;

#[derive(Debug, Clone, Copy, Default)]
pub struct LinuxImageDecoder;

/// Decodes an image file into a 32-bit RGBA [`RawBitmap`].
///
/// # Errors
///
/// Returns [`ImageEncodeError`] because external image decoding is not configured on Linux.
pub fn decode_image_rgba(path: &Path) -> Result<RawBitmap, ImageEncodeError> {
    LinuxImageDecoder.decode_rgba(path)
}

impl ImageDecoder for LinuxImageDecoder {
    fn decode_rgba(&self, path: &Path) -> Result<RawBitmap, ImageEncodeError> {
        Err(ImageEncodeError::new(format!(
            "decoding '{}' to RGBA is not supported without an external codec on Linux; JPEG files are embedded directly",
            path.display()
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_image_rgba_reports_unsupported_linux_codec() {
        let err = decode_image_rgba(Path::new("signature.png"))
            .expect_err("Linux image decoding should fail without an external codec");
        let message = err.to_string();
        assert!(message.contains("not supported"));
        assert!(message.contains("JPEG"));
    }
}
