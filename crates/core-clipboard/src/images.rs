//! Clipboard images have an explicit PNG or BMP signature. The transport retains
//! encoded bytes; only the interactive clipboard worker decodes pixels.
use std::io::{Cursor, Write};

use image::{
    DynamicImage, ImageDecoder, ImageEncoder, ImageFormat, ImageReader, Limits, RgbaImage,
};
use thiserror::Error;

pub const MAX_ENCODED_IMAGE_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_IMAGE_PIXELS: u64 = 32 * 1024 * 1024;
pub const MAX_IMAGE_DIMENSION: u32 = 16_384;
pub const MAX_DECODED_IMAGE_BYTES: usize = MAX_IMAGE_PIXELS as usize * 4;
pub const MAX_NATIVE_BITMAP_BYTES: usize = MAX_DECODED_IMAGE_BYTES + 4096;
pub const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardImageFormat {
    Png,
    Bmp,
}

#[derive(Debug, Error)]
pub enum ImageValidationError {
    #[error("clipboard image exceeds the 16 MiB encoded limit")]
    EncodedTooLarge,
    #[error("clipboard image exceeds 32 megapixels, 16384 pixels on one side, or 128 MiB decoded")]
    DimensionsTooLarge,
    #[error("clipboard image is invalid or uses an unsupported format")]
    InvalidImage,
}

pub fn validate_dimensions(width: u32, height: u32) -> Result<(), ImageValidationError> {
    if width == 0 || height == 0 {
        return Err(ImageValidationError::InvalidImage);
    }
    if width > MAX_IMAGE_DIMENSION
        || height > MAX_IMAGE_DIMENSION
        || u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS
    {
        return Err(ImageValidationError::DimensionsTooLarge);
    }
    Ok(())
}

fn dimensions_from_dib(bytes: &[u8]) -> Result<(u32, u32), ImageValidationError> {
    if bytes.len() < 40 {
        return Err(ImageValidationError::InvalidImage);
    }
    let read = |offset| u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
    if !matches!(read(0), 40 | 52 | 56 | 108 | 124) {
        return Err(ImageValidationError::InvalidImage);
    }
    let width = read(4) as i32;
    let height = read(8) as i32;
    if width <= 0 || height == i32::MIN {
        return Err(ImageValidationError::InvalidImage);
    }
    let dimensions = (width as u32, height.unsigned_abs());
    validate_dimensions(dimensions.0, dimensions.1)?;
    Ok(dimensions)
}

/// This inexpensive check is safe in transport/state code: it never decompresses.
/// Pixel decoding is separately required before native publication or capture.
pub fn validate_image_payload(bytes: &[u8]) -> Result<ClipboardImageFormat, ImageValidationError> {
    if bytes.len() > MAX_ENCODED_IMAGE_BYTES {
        return Err(ImageValidationError::EncodedTooLarge);
    }
    if bytes.starts_with(PNG_SIGNATURE) {
        if bytes.len() < 33 || bytes[8..16] != [0, 0, 0, 13, b'I', b'H', b'D', b'R'] {
            return Err(ImageValidationError::InvalidImage);
        }
        let width = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
        let height = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
        validate_dimensions(width, height)?;
        let sample_bytes = match bytes[24] {
            1 | 2 | 4 | 8 => 1u64,
            16 => 2,
            _ => return Err(ImageValidationError::InvalidImage),
        };
        let channels = match bytes[25] {
            0 => 1u64,
            2 => 3,
            3 => 4,
            4 => 2,
            6 => 4,
            _ => return Err(ImageValidationError::InvalidImage),
        };
        // Include a possible 16-bit intermediate, as well as the eventual RGBA
        // destination. HDR PNGs are supported within the same decoded bound.
        if u64::from(width) * u64::from(height) * (channels * sample_bytes).max(4)
            > MAX_DECODED_IMAGE_BYTES as u64
        {
            return Err(ImageValidationError::DimensionsTooLarge);
        }
        Ok(ClipboardImageFormat::Png)
    } else if bytes.starts_with(b"BM") {
        crate::validate_bmp_payload(bytes).map_err(|_| ImageValidationError::InvalidImage)?;
        dimensions_from_dib(&bytes[14..])?;
        Ok(ClipboardImageFormat::Bmp)
    } else {
        Err(ImageValidationError::InvalidImage)
    }
}

fn decode_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
    limits.max_alloc = Some(MAX_DECODED_IMAGE_BYTES as u64);
    limits
}

fn decode_checked(mut decoder: impl ImageDecoder) -> Result<RgbaImage, ImageValidationError> {
    let (width, height) = decoder.dimensions();
    validate_dimensions(width, height)?;
    if decoder.total_bytes() > MAX_DECODED_IMAGE_BYTES as u64 {
        return Err(ImageValidationError::DimensionsTooLarge);
    }
    decoder
        .set_limits(decode_limits())
        .map_err(|_| ImageValidationError::InvalidImage)?;
    DynamicImage::from_decoder(decoder)
        .map(DynamicImage::into_rgba8)
        .map_err(|_| ImageValidationError::InvalidImage)
}

pub fn decode_image(bytes: &[u8]) -> Result<RgbaImage, ImageValidationError> {
    let format = match validate_image_payload(bytes)? {
        ClipboardImageFormat::Png => ImageFormat::Png,
        ClipboardImageFormat::Bmp => ImageFormat::Bmp,
    };
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(decode_limits());
    decode_checked(
        reader
            .into_decoder()
            .map_err(|_| ImageValidationError::InvalidImage)?,
    )
}

pub fn png_from_native_dib(bytes: &[u8]) -> Result<Vec<u8>, ImageValidationError> {
    if bytes.len() > MAX_NATIVE_BITMAP_BYTES {
        return Err(ImageValidationError::DimensionsTooLarge);
    }
    dimensions_from_dib(bytes)?;
    // A file header supplies the exact packed DIB pixel offset. In particular,
    // V4/V5 masks are inside their header, whereas INFOHEADER masks follow it.
    let read = |offset| u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
    let header_size = read(0) as usize;
    let bit_count = u16::from_le_bytes(bytes[14..16].try_into().unwrap());
    let palette_entries = if read(32) != 0 {
        read(32)
    } else if bit_count <= 8 {
        1u32 << bit_count
    } else {
        0
    };
    if palette_entries > 256 {
        return Err(ImageValidationError::InvalidImage);
    }
    let masks = if header_size == 40 && read(16) == 3 {
        12
    } else {
        0
    };
    let pixel_offset = 14 + header_size + masks + palette_entries as usize * 4;
    if pixel_offset >= bytes.len() + 14 {
        return Err(ImageValidationError::InvalidImage);
    }
    let mut bmp = Vec::with_capacity(14 + bytes.len());
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&((14 + bytes.len()) as u32).to_le_bytes());
    bmp.extend_from_slice(&[0; 4]);
    bmp.extend_from_slice(&(pixel_offset as u32).to_le_bytes());
    bmp.extend_from_slice(bytes);
    let decoder = image::codecs::bmp::BmpDecoder::new(Cursor::new(&bmp))
        .map_err(|_| ImageValidationError::InvalidImage)?;
    encode_png(&decode_checked(decoder)?)
}

pub fn png_from_native_bmp(bytes: &[u8]) -> Result<Vec<u8>, ImageValidationError> {
    if bytes.len() > MAX_NATIVE_BITMAP_BYTES {
        return Err(ImageValidationError::DimensionsTooLarge);
    }
    crate::validate_bmp_payload(bytes).map_err(|_| ImageValidationError::InvalidImage)?;
    dimensions_from_dib(&bytes[14..])?;
    let decoder = image::codecs::bmp::BmpDecoder::new(Cursor::new(bytes))
        .map_err(|_| ImageValidationError::InvalidImage)?;
    encode_png(&decode_checked(decoder)?)
}

struct EncodedWriter(Vec<u8>);
impl Write for EncodedWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if data.len() > MAX_ENCODED_IMAGE_BYTES.saturating_sub(self.0.len()) {
            return Err(std::io::Error::other("clipboard encoded image limit"));
        }
        self.0.extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub fn encode_png(image: &RgbaImage) -> Result<Vec<u8>, ImageValidationError> {
    validate_dimensions(image.width(), image.height())?;
    let mut output = EncodedWriter(Vec::new());
    image::codecs::png::PngEncoder::new_with_quality(
        &mut output,
        image::codecs::png::CompressionType::Default,
        image::codecs::png::FilterType::Adaptive,
    )
    .write_image(
        image.as_raw(),
        image.width(),
        image.height(),
        image::ExtendedColorType::Rgba8,
    )
    .map_err(|_| ImageValidationError::EncodedTooLarge)?;
    Ok(output.0)
}

/// BITMAPV5HEADER followed by top-down BGRA pixels, preserving screenshot alpha.
pub fn dib_v5_from_rgba(image: &RgbaImage) -> Result<Vec<u8>, ImageValidationError> {
    validate_dimensions(image.width(), image.height())?;
    let mut output = vec![0u8; 124 + image.as_raw().len()];
    for (offset, value) in [
        (0, 124),
        (4, image.width()),
        (8, (-(image.height() as i32)) as u32),
        (16, 3),
        (20, image.as_raw().len() as u32),
        (40, 0x00ff_0000),
        (44, 0x0000_ff00),
        (48, 0x0000_00ff),
        (52, 0xff00_0000),
        (56, 0x7352_4742),
        (108, 4),
    ] {
        output[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    output[12..14].copy_from_slice(&1u16.to_le_bytes());
    output[14..16].copy_from_slice(&32u16.to_le_bytes());
    let (bgra, _) = output[124..].as_chunks_mut::<4>();
    let (rgba, _) = image.as_raw().as_chunks::<4>();
    for (destination, &[r, g, b, a]) in bgra.iter_mut().zip(rgba) {
        *destination = [b, g, r, a];
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn high_resolution_screenshot_round_trips_png_and_dib_with_alpha() {
        let source = RgbaImage::from_pixel(3840, 2160, image::Rgba([17, 42, 91, 128]));
        assert!(source.as_raw().len() > 8 * 1024 * 1024);
        let png = encode_png(&source).unwrap();
        assert!(png.len() < MAX_ENCODED_IMAGE_BYTES);
        assert_eq!(decode_image(&png).unwrap(), source);
        let dib = dib_v5_from_rgba(&source).unwrap();
        let recaptured = png_from_native_dib(&dib).unwrap();
        assert_eq!(decode_image(&recaptured).unwrap(), source);
    }
    #[test]
    fn rejects_bomb_dimensions_before_decoding() {
        let mut png = encode_png(&RgbaImage::new(1, 1)).unwrap();
        png[16..20].copy_from_slice(&100_000u32.to_be_bytes());
        assert!(matches!(
            decode_image(&png),
            Err(ImageValidationError::DimensionsTooLarge)
        ));
        assert!(matches!(
            validate_dimensions(8192, 8192),
            Err(ImageValidationError::DimensionsTooLarge)
        ));
    }
    #[test]
    fn rejects_truncated_and_unknown_image_data() {
        let mut png = encode_png(&RgbaImage::new(2, 2)).unwrap();
        png.truncate(33);
        assert!(decode_image(&png).is_err());
        assert!(decode_image(b"GIF89a").is_err());
        assert!(validate_image_payload(&vec![0; MAX_ENCODED_IMAGE_BYTES + 1]).is_err());
    }

    #[test]
    fn screenshot_with_compressed_payload_above_old_limit_is_supported() {
        let mut source = RgbaImage::from_pixel(3840, 2160, image::Rgba([255, 255, 255, 255]));
        let mut seed = 0x725a_4931u32;
        // Half a 4K screenshot is deterministic RGB noise, the other half is
        // a white document: a real PNG above 8 MiB without a checked-in image.
        for pixel in source.as_mut()[..3840 * 1080 * 4].as_chunks_mut::<4>().0 {
            for channel in &mut pixel[..3] {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                *channel = seed as u8;
            }
        }
        let png = encode_png(&source).expect("bounded high resolution PNG");
        assert!(png.len() > 8 * 1024 * 1024);
        assert!(png.len() <= MAX_ENCODED_IMAGE_BYTES);
        assert_eq!(decode_image(&png).unwrap(), source);
    }
}
