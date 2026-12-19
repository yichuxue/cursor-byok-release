use std::io::Cursor;

use image::{
    codecs::{jpeg::JpegDecoder, png::PngDecoder, webp::WebPDecoder},
    DynamicImage, ImageDecoder, Limits,
};
use tokio::sync::Semaphore;

use crate::{
    model::{ContentPart, ModelRequest, ProjectedContent, Role},
    Error, Result,
};

const MAX_IMAGES: usize = 16;
const MAX_IMAGE_BYTES: usize = 1024 * 1024;
const MAX_PIXELS: u64 = 16 * 1024 * 1024;
const MAX_SIDE: u32 = 8192;
static DECODE_SLOTS: Semaphore = Semaphore::const_new(2);

fn single_png(data: &[u8]) -> Option<()> {
    let mut chunks = data.strip_prefix(b"\x89PNG\r\n\x1a\n")?;
    loop {
        let (length, rest) = chunks.split_first_chunk::<4>()?;
        let (kind, rest) = rest.split_first_chunk::<4>()?;
        let size = u32::from_be_bytes(*length) as usize;
        if kind == b"IEND" {
            return (size == 0 && rest == b"\xae\x42\x60\x82").then_some(());
        }
        chunks = rest.get(size..)?.get(4..)?;
    }
}

fn single_jpeg(data: &[u8]) -> Option<()> {
    let mut bytes = data.strip_prefix(b"\xff\xd8")?;
    loop {
        let offset = bytes.iter().position(|&byte| byte == 0xff)?;
        bytes = &bytes[offset..];
        while let Some(rest) = bytes.strip_prefix(&[0xff]) {
            bytes = rest;
        }
        let (&marker, rest) = bytes.split_first()?;
        bytes = match marker {
            0x00 | 0x01 | 0xd0..=0xd7 => rest,
            0xd8 => return None,
            0xd9 => return rest.is_empty().then_some(()),
            _ => {
                let (length, segment) = rest.split_first_chunk::<2>()?;
                let size = u16::from_be_bytes(*length).checked_sub(2)?;
                segment.get(usize::from(size)..)?
            }
        };
    }
}

#[derive(Default)]
pub(crate) struct ImageBudget {
    count: usize,
    bytes: usize,
    pixels: u64,
}

impl ImageBudget {
    pub(crate) fn reserve_base64(&mut self, encoded: &str) -> Result<()> {
        let padding = usize::from(encoded.ends_with('=')) + usize::from(encoded.ends_with("=="));
        self.reserve(base64::decoded_len_estimate(encoded.len()).saturating_sub(padding))
    }

    fn reserve(&mut self, bytes: usize) -> Result<()> {
        if bytes == 0 || bytes > MAX_IMAGE_BYTES - self.bytes || self.count >= MAX_IMAGES {
            return Err(Error::Protocol(
                "Gemini requires nonempty inline images, at most 16 and 1 MiB total".into(),
            ));
        }
        self.count += 1;
        self.bytes += bytes;
        Ok(())
    }

    fn image(&mut self, mime: &str, data: &[u8]) -> Result<()> {
        let reader = Cursor::new(data);
        let mut limits = Limits::default();
        limits.max_image_width = Some(MAX_SIDE);
        limits.max_image_height = Some(MAX_SIDE);
        limits.max_alloc = Some(64 * 1024 * 1024);
        match mime {
            "image/png" if single_png(data).is_some() => {
                let decoder = PngDecoder::with_limits(reader, limits.clone()).map_err(invalid)?;
                if decoder.is_apng().map_err(invalid)? {
                    return Err(unsupported());
                }
                self.decode(decoder, limits)
            }
            "image/jpeg" if single_jpeg(data).is_some() => {
                self.decode(JpegDecoder::new(reader).map_err(invalid)?, limits)
            }
            "image/webp"
                if data.len() >= 12 && data[4..8] == (data.len() as u32 - 8).to_le_bytes() =>
            {
                let decoder = WebPDecoder::new(reader).map_err(invalid)?;
                if decoder.has_animation() {
                    return Err(unsupported());
                }
                self.decode(decoder, limits)
            }
            _ => Err(unsupported()),
        }
    }

    fn decode(&mut self, mut decoder: impl ImageDecoder, mut limits: Limits) -> Result<()> {
        let (width, height) = decoder.dimensions();
        let pixels = u64::from(width) * u64::from(height);
        if pixels == 0 || pixels > MAX_PIXELS - self.pixels {
            return Err(unsupported());
        }
        self.pixels += pixels;
        limits.reserve(decoder.total_bytes()).map_err(invalid)?;
        decoder.set_limits(limits).map_err(invalid)?;
        DynamicImage::from_decoder(decoder).map_err(invalid)?;
        Ok(())
    }
}

fn images(request: &ModelRequest) -> impl Iterator<Item = (&Role, &str, &[u8])> {
    request.history.iter().flat_map(|message| {
        let parts: &[_] = match &message.content {
            ProjectedContent::Parts(parts) => parts,
            _ => &[],
        };
        parts.iter().filter_map(move |part| match part {
            ContentPart::Image { mime_type, data } => {
                Some((&message.role, mime_type.as_str(), data.as_slice()))
            }
            ContentPart::Text { .. } => None,
        })
    })
}

pub(crate) async fn validate_images(request: ModelRequest) -> Result<ModelRequest> {
    let mut budget = ImageBudget::default();
    for (role, _, data) in images(&request) {
        if *role != Role::User {
            return Err(unsupported());
        }
        budget.reserve(data.len())?;
    }
    if budget.count == 0 {
        return Ok(request);
    }
    let permit = DECODE_SLOTS.acquire().await.map_err(|_| Error::Cancelled)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        for (_, mime, data) in images(&request) {
            budget.image(mime, data)?;
        }
        Ok(request)
    })
    .await
    .map_err(|_| Error::Provider("Gemini image validation failed".into()))?
}

fn invalid(_: image::ImageError) -> Error {
    unsupported()
}

fn unsupported() -> Error {
    Error::Protocol("Gemini requires a valid static PNG, JPEG or WebP user image within the size limits and matching its MIME type".into())
}

#[cfg(test)]
mod tests {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use image::{ImageFormat, RgbImage};

    use super::*;

    #[test]
    fn padded_base64_and_raw_bytes_share_exact_limits() {
        let mut encoded = ImageBudget::default();
        let mut decoded = ImageBudget::default();
        for size in [MAX_IMAGE_BYTES - 3, 2, 1] {
            encoded
                .reserve_base64(&STANDARD.encode(vec![0; size]))
                .unwrap();
            decoded.reserve(size).unwrap();
        }
        assert!(encoded.reserve_base64("AA==").is_err());
        assert!(decoded.reserve(1).is_err());
        let mut budget = ImageBudget::default();
        for _ in 0..MAX_IMAGES {
            budget.reserve(1).unwrap();
        }
        assert!(budget.reserve(1).is_err());
    }

    #[test]
    fn intact_headers_do_not_make_truncated_images_valid() {
        for format in [ImageFormat::Png, ImageFormat::Jpeg, ImageFormat::WebP] {
            let mut buffer = Cursor::new(Vec::new());
            RgbImage::new(2, 1).write_to(&mut buffer, format).unwrap();
            let mut bytes = buffer.into_inner();
            bytes.pop();
            assert!(
                ImageBudget::default()
                    .image(format.to_mime_type(), &bytes)
                    .is_err(),
                "{format:?}"
            );
        }
    }

    #[test]
    fn pixel_and_dimension_limits_apply_before_decoding() {
        let mut buffer = Cursor::new(Vec::new());
        RgbImage::new(MAX_SIDE + 1, 1)
            .write_to(&mut buffer, ImageFormat::Png)
            .unwrap();
        assert!(ImageBudget::default()
            .image("image/png", buffer.get_ref())
            .is_err());
        let mut budget = ImageBudget {
            pixels: MAX_PIXELS - 1,
            ..Default::default()
        };
        let mut buffer = Cursor::new(Vec::new());
        RgbImage::new(1, 1)
            .write_to(&mut buffer, ImageFormat::Png)
            .unwrap();
        budget.image("image/png", buffer.get_ref()).unwrap();
        assert!(budget.image("image/png", buffer.get_ref()).is_err());
    }
}
