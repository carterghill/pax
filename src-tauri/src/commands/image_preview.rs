//! Chat and viewer previews share a decode budget. Inspect the bytes after
//! decryption or thumbnail fallback, since either can return the original.
use std::io::{BufRead, BufReader, Cursor, Read, Seek};
use std::path::PathBuf;

use avatar_image::{
    codecs::{
        png::{PngDecoder, PngEncoder},
        webp::WebPDecoder,
    },
    imageops::FilterType,
    metadata::Orientation,
    DynamicImage, ImageDecoder, ImageEncoder, RgbImage,
};
use tokio::sync::Semaphore;

// Keep one decode in flight even if the requesting room is closed. The permit
// travels with the blocking task, which can outlive the async caller.
static RESIZE: Semaphore = Semaphore::const_new(1);
const MAX_DECODE: u64 = 64 * 1024 * 1024;

pub(super) enum Target {
    LongestEdge(u32),
    // A direct link has no height restriction. Shrinking a tall photo by its
    // long side would also shrink the width of its message in the timeline.
    DisplayWidth(u32),
}

impl Target {
    fn edge(self, bytes: &[u8]) -> Option<u32> {
        match self {
            Self::LongestEdge(edge) => Some(edge),
            Self::DisplayWidth(width) => {
                let (w, h) = avatar_image::ImageReader::new(Cursor::new(bytes))
                    .with_guessed_format()
                    .ok()?
                    .into_dimensions()
                    .ok()?;
                // Account for EXIF rotation without decoding the image twice.
                if w.min(h) <= width {
                    return None;
                }
                let edge = (u64::from(width) * u64::from(w.max(h))).div_ceil(u64::from(w.min(h)));
                (edge <= 4096).then_some(edge as u32)
            }
        }
    }
}

pub(super) async fn prepare(
    bytes: Vec<u8>,
    ext: &'static str,
    target: Target,
) -> Result<(Vec<u8>, &'static str), String> {
    if !matches!(ext, "jpg" | "png" | "webp") {
        return Ok((bytes, ext));
    }
    let slot = RESIZE
        .acquire()
        .await
        .expect("preview semaphore stays open");
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        match target
            .edge(&bytes)
            .and_then(|edge| thumbnail(&bytes, ext, edge))
        {
            Some(png) => (png, "png"),
            None => (bytes, ext),
        }
    })
    .await
    .map_err(|e| format!("Image preview worker failed: {e}"))
}

/// Read the verified, leased original directly from disk. A small image,
/// animation or unsupported format should use that same file in the viewer.
pub(super) async fn viewer_preview(
    path: PathBuf,
    edge: u32,
) -> Result<(Vec<u8>, &'static str), String> {
    let slot = RESIZE
        .acquire()
        .await
        .expect("preview semaphore stays open");
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
        let input = BufReader::new(std::fs::File::open(&path).map_err(|e| e.to_string())?);
        thumbnail_from(input, ext, edge)
            .map(|png| (png, "png"))
            .ok_or_else(|| "Use original image".to_string())
    })
    .await
    .map_err(|e| format!("Viewer preview worker failed: {e}"))?
}

struct Decoded {
    image: DynamicImage,
    orientation: Orientation,
    profile: Option<Vec<u8>>,
}

fn photo(input: impl Read, edge: u32) -> Option<Decoded> {
    let mut decoder = jpeg_decoder::Decoder::new(input);
    decoder.set_max_decoding_buffer_size(MAX_DECODE as usize);
    decoder.read_info().ok()?;
    let info = decoder.info()?;
    if u32::from(info.width.max(info.height)) <= edge
        || u64::from(info.width) * u64::from(info.height) > 32_000_000
        || info.pixel_format != jpeg_decoder::PixelFormat::RGB24
    {
        return None;
    }
    // The decoder chooses 1/8, 1/4, 1/2 or full size by the first axis that
    // meets the target. A square target therefore bounds the longer side.
    let (w, h) = decoder.scale(edge as u16, edge as u16).ok()?;
    let pixels = decoder.decode().ok()?;
    let image = RgbImage::from_raw(w.into(), h.into(), pixels)?;
    Some(Decoded {
        image: DynamicImage::ImageRgb8(image),
        orientation: decoder
            .exif_data()
            .and_then(Orientation::from_exif_chunk)
            .unwrap_or(Orientation::NoTransforms),
        profile: decoder.icc_profile(),
    })
}

fn still(input: impl BufRead + Seek, ext: &str, edge: u32) -> Option<Decoded> {
    let mut decoder: Box<dyn ImageDecoder + '_> = match ext {
        "png" => {
            let png = PngDecoder::new(input).ok()?;
            if png.is_apng().ok()? {
                return None;
            }
            Box::new(png)
        }
        "webp" => {
            let webp = WebPDecoder::new(input).ok()?;
            if webp.has_animation() {
                return None;
            }
            Box::new(webp)
        }
        _ => return None,
    };
    let (w, h) = decoder.dimensions();
    if w.max(h) <= edge || decoder.total_bytes() > MAX_DECODE {
        return None;
    }
    Some(Decoded {
        orientation: decoder.orientation().ok()?,
        profile: decoder.icc_profile().ok()?,
        image: DynamicImage::from_decoder(decoder).ok()?,
    })
}

// Resampling straight RGBA lets invisible RGB values bleed into the edges
// of stickers. Filter premultiplied pixels and restore straight alpha for PNG.
fn adjust_alpha(image: &mut DynamicImage, premultiply: bool) {
    let Some(rgba) = image.as_mut_rgba8() else {
        return;
    };
    for pixel in rgba.pixels_mut() {
        let alpha = u32::from(pixel[3]);
        if alpha == 255 {
            continue;
        }
        for channel in &mut pixel.0[..3] {
            let color = u32::from(*channel);
            *channel = if premultiply || alpha == 0 {
                ((color * alpha + 127) / 255) as u8
            } else {
                ((color * 255 + alpha / 2) / alpha).min(255) as u8
            };
        }
    }
}

fn thumbnail(bytes: &[u8], ext: &str, edge: u32) -> Option<Vec<u8>> {
    thumbnail_from(Cursor::new(bytes), ext, edge)
}

fn thumbnail_from(input: impl BufRead + Seek, ext: &str, edge: u32) -> Option<Vec<u8>> {
    let Decoded {
        mut image,
        orientation,
        profile,
    } = match ext {
        "jpg" => photo(input, edge)?,
        _ => still(input, ext, edge)?,
    };
    let mut preview = if image.width().max(image.height()) <= edge {
        image
    } else {
        // The filtered resizer uses a width × output-height RGBA32F scratch
        // buffer. Use area sampling instead for large intermediate buffers.
        let scratch = u64::from(image.width()) * u64::from(edge.min(image.height())) * 16;
        adjust_alpha(&mut image, true);
        let mut resized = if scratch > 32 * 1024 * 1024 {
            image.thumbnail(edge, edge)
        } else {
            image.resize(edge, edge, FilterType::Triangle)
        };
        drop(image);
        adjust_alpha(&mut resized, false);
        resized
    };
    preview.apply_orientation(orientation);
    // Lossless output avoids another lossy JPEG generation and preserves alpha.
    let mut output = Vec::new();
    let mut encoder = PngEncoder::new(&mut output);
    if let Some(icc) = profile {
        encoder.set_icc_profile(icc).ok()?;
    }
    preview.write_with_encoder(encoder).ok()?;
    Some(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use avatar_image::{codecs::jpeg::JpegEncoder, GenericImageView, ImageFormat, Rgba, RgbaImage};

    #[tokio::test]
    async fn portrait_links_keep_their_display_width() {
        let mut bytes = Cursor::new(Vec::new());
        DynamicImage::new_rgb8(512, 1024)
            .write_to(&mut bytes, ImageFormat::Png)
            .unwrap();
        let (output, _) = prepare(bytes.into_inner(), "png", Target::DisplayWidth(192))
            .await
            .unwrap();
        assert_eq!(
            avatar_image::load_from_memory(&output)
                .unwrap()
                .dimensions(),
            (192, 384)
        );
    }

    #[test]
    fn large_photo_is_decoded_small_and_exif_is_applied_once() {
        let mut bytes = Vec::new();
        let mut encoder = JpegEncoder::new(&mut bytes);
        // Little endian TIFF with orientation 6 (rotate 90 degrees).
        encoder
            .set_exif_metadata(vec![
                73, 73, 42, 0, 8, 0, 0, 0, 1, 0, 18, 1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0,
            ])
            .unwrap();
        encoder.encode_image(&RgbImage::new(1024, 768)).unwrap();
        let scaled = photo(bytes.as_slice(), 192).unwrap();
        assert_eq!(scaled.image.dimensions(), (256, 192));
        let preview = thumbnail(&bytes, "jpg", 192).unwrap();
        assert_eq!(
            avatar_image::load_from_memory(&preview)
                .unwrap()
                .dimensions(),
            (144, 192)
        );
        assert!(thumbnail(&bytes, "jpg", 1024).is_none());
    }

    #[test]
    fn static_previews_keep_transparency_and_aspect_ratio() {
        let image = RgbaImage::from_pixel(120, 360, Rgba([45, 140, 39, 121]));
        for (format, ext) in [(ImageFormat::Png, "png"), (ImageFormat::WebP, "webp")] {
            let mut data = Cursor::new(Vec::new());
            image.write_to(&mut data, format).unwrap();
            let preview = thumbnail(data.get_ref(), ext, 192).unwrap();
            let result = avatar_image::load_from_memory(&preview).unwrap();
            assert_eq!(result.dimensions(), (64, 192));
            assert_eq!(result.get_pixel(10, 10)[3], 121);
            assert!(thumbnail(data.get_ref(), ext, 400).is_none());
        }
    }

    #[tokio::test]
    async fn untouched_files_keep_their_bytes_and_type() {
        for (ext, bytes) in [("gif", b"GIF89a".to_vec()), ("jpg", vec![0xff, 0xd8, 0xff])] {
            assert_eq!(
                prepare(bytes.clone(), ext, Target::LongestEdge(64))
                    .await
                    .unwrap(),
                (bytes, ext)
            );
        }
    }

    #[test]
    fn transparent_pixels_do_not_tint_the_visible_sticker_edge() {
        let image = RgbaImage::from_fn(128, 128, |x, _| {
            if x % 2 == 0 {
                Rgba([255, 0, 0, 0])
            } else {
                Rgba([0, 0, 255, 255])
            }
        });
        let mut data = Cursor::new(Vec::new());
        image.write_to(&mut data, ImageFormat::Png).unwrap();
        let preview = thumbnail(data.get_ref(), "png", 64).unwrap();
        let pixel = avatar_image::load_from_memory(&preview)
            .unwrap()
            .get_pixel(32, 32);
        assert_eq!(pixel.0[..3], [0, 0, 255]);
        assert!((127..=128).contains(&pixel[3]));
    }

    #[cfg(any(target_os = "windows", target_os = "linux"))]
    #[test]
    fn animated_png_is_not_flattened() {
        let mut data = Vec::new();
        let mut encoder = png::Encoder::new(&mut data, 128, 128);
        encoder.set_animated(2, 0).unwrap();
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[0; 128 * 128]).unwrap();
        writer.write_image_data(&[255; 128 * 128]).unwrap();
        writer.finish().unwrap();
        assert!(thumbnail(&data, "png", 64).is_none());
    }
}
