pub mod g00;

#[cfg(feature = "engine")]
use anyhow::{Context, Result, bail};
#[cfg(feature = "engine")]
use std::path::Path;

/// A decoded RGBA image.
#[derive(Clone, Debug)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    /// Image-space center metadata from formats that carry it (notably G00 cuts).
    /// Siglus OBJECT/PCT rendering applies this in the object render path only;
    /// helper textures keep this at zero and remain top-left positioned.
    pub center_x: i32,
    pub center_y: i32,
    /// length = width * height * 4
    pub rgba: Vec<u8>,
}

#[cfg(all(feature = "engine", not(all(target_arch = "wasm32", target_os = "unknown"))))]
fn decode_scoped_raster(
    mut source: impl std::io::Read + std::io::Seek,
    format: image::ImageFormat,
    max_encoded_bytes: u64,
) -> Result<image::DynamicImage> {
    use std::io::{BufReader, SeekFrom};

    let len = source.seek(SeekFrom::End(0))?;
    if len == 0 || len > max_encoded_bytes {
        bail!("scoped raster encoded size is zero or exceeds {max_encoded_bytes} bytes");
    }
    source.rewind()?;
    // Keep the filename-selected decoder and its normal decoding limits,
    // while avoiding a copy of the entire encoded document.
    Ok(image::io::Reader::with_format(BufReader::new(source), format).decode()?)
}

#[cfg(all(feature = "engine", not(all(target_arch = "wasm32", target_os = "unknown"))))]
fn load_native_raster(path: &Path) -> Result<image::DynamicImage> {
    let scoped = game_fs::scoped_provider_active();
    #[cfg(any(feature = "nfs", feature = "smb", feature = "host-storage"))]
    let scoped = scoped || game_network::fs::is_remote(path);
    if !scoped {
        return image::open(path).with_context(|| format!("decode image {:?}", path));
    }

    // A scoped game root is a capability, not an operating-system path. Do
    // not fall back to image::open if the active provider cannot supply it.
    const MAX_ENCODED_RASTER_BYTES: u64 = 256 * 1024 * 1024;
    let format = image::ImageFormat::from_path(path)?;
    let source =
        crate::resource::open_game_file(path).with_context(|| format!("read image {:?}", path))?;
    decode_scoped_raster(source, format, MAX_ENCODED_RASTER_BYTES)
        .with_context(|| format!("decode image {:?}", path))
}

#[cfg(feature = "engine")]
/// Load an image from the selected game resources.
///
/// Supported:
/// - .g00 (decoded by our g00 decoder)
/// - .png/.jpg/.bmp (decoded by `image` crate)
///
/// DDS is detected but not decoded in this stage.
pub fn load_image_any(path: &Path, g00_frame_index: usize) -> Result<RgbaImage> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    match ext.as_str() {
        "g00" => {
            let bytes = crate::resource::read_file_bytes(path)
                .with_context(|| format!("read {:?}", path))?;
            let decoded =
                g00::decode_g00(&bytes).with_context(|| format!("decode g00 {:?}", path))?;
            if decoded.frames.is_empty() {
                bail!("g00 has no frames: {:?}", path);
            }
            if g00_frame_index >= decoded.frames.len() {
                bail!(
                    "g00 frame index out of range: {:?} index={} count={}",
                    path,
                    g00_frame_index,
                    decoded.frames.len()
                );
            }
            Ok(decoded.frames[g00_frame_index].clone())
        }
        "png" | "jpg" | "jpeg" | "bmp" | "dds" => {
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            let img = {
                let bytes = crate::resource::read_file_bytes(path)
                    .with_context(|| format!("read image {:?}", path))?;
                image::load_from_memory(&bytes)
                    .with_context(|| format!("decode image {:?}", path))?
            };
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            let img = load_native_raster(path)?;
            let rgba = img.to_rgba8();
            let (w, h) = rgba.dimensions();
            Ok(RgbaImage {
                width: w,
                height: h,
                center_x: 0,
                center_y: 0,
                rgba: rgba.into_raw(),
            })
        }
        _ => {
            bail!("unsupported image extension: {:?}", path);
        }
    }
}

#[cfg(all(test, feature = "engine", not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod tests {
    use super::decode_scoped_raster;
    use image::{GenericImageView, ImageFormat, ImageOutputFormat};
    use std::io::Cursor;

    #[test]
    fn scoped_stream_keeps_format_and_bounds_encoded_input() {
        let rgb = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            3,
            2,
            image::Rgb([11, 31, 91]),
        ));
        for (format, encoder, wrong) in [
            (ImageFormat::Png, ImageOutputFormat::Png, ImageFormat::Jpeg),
            (
                ImageFormat::Jpeg,
                ImageOutputFormat::Jpeg(90),
                ImageFormat::Png,
            ),
        ] {
            let mut encoded = Cursor::new(Vec::new());
            rgb.write_to(&mut encoded, encoder).unwrap();
            let encoded = encoded.into_inner();
            let budget = encoded.len() as u64;
            let decoded = decode_scoped_raster(Cursor::new(&encoded), format, budget).unwrap();
            assert_eq!(decoded.dimensions(), (3, 2));
            if format == ImageFormat::Png {
                assert_eq!(decoded.to_rgb8(), rgb.to_rgb8());
            }
            assert!(decode_scoped_raster(Cursor::new(&encoded), wrong, budget).is_err());
            assert!(decode_scoped_raster(Cursor::new(&encoded[..4]), format, budget).is_err());
            assert!(decode_scoped_raster(Cursor::new(&[]), format, budget).is_err());
            let too_large = decode_scoped_raster(Cursor::new(&encoded), format, budget - 1)
                .unwrap_err()
                .to_string();
            assert!(too_large.contains("exceeds"), "{too_large}");
        }
    }
}
