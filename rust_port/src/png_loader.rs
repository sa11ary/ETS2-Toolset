//! Minimal PNG loading for the bundled images.
//!
//! `egui::include_image!` only embeds bytes: egui has no image decoder unless a
//! backend (usually `egui_extras`) installs one.  All bundled pictures are
//! 8-bit RGBA PNGs, so a small decoder built on the already-present `flate2`
//! keeps the Rust EXE self-contained and makes the logo, Easter eggs and
//! window icon render exactly like the Python assets.

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use egui::load::{BytesLoader, BytesPoll, ImageLoadResult, ImageLoader, ImagePoll, LoadError};
use egui::{ColorImage, Context, IconData};

/// Decoded 8-bit RGBA bitmap.
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = a as i32 + b as i32 - c as i32;
    let pa = (p - a as i32).abs();
    let pb = (p - b as i32).abs();
    let pc = (p - c as i32).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

/// Decode a non-interlaced 8-bit RGB/RGBA PNG, rejecting anything else.
pub fn decode_png(bytes: &[u8]) -> Result<DecodedImage, String> {
    const SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
    if bytes.len() < 8 || bytes[..8] != SIGNATURE {
        return Err("not a PNG file".to_string());
    }

    let mut pos = 8usize;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut channels = 0usize;
    let mut seen_ihdr = false;
    let mut compressed = Vec::new();

    while pos + 12 <= bytes.len() {
        let len = u32::from_be_bytes([
            bytes[pos],
            bytes[pos + 1],
            bytes[pos + 2],
            bytes[pos + 3],
        ]) as usize;
        let kind = &bytes[pos + 4..pos + 8];
        let data_start = pos + 8;
        let data_end = data_start
            .checked_add(len)
            .ok_or_else(|| "PNG chunk is too large".to_string())?;
        let next = data_end
            .checked_add(4)
            .ok_or_else(|| "PNG chunk is too large".to_string())?;
        if next > bytes.len() {
            return Err("truncated PNG chunk".to_string());
        }
        let data = &bytes[data_start..data_end];
        match kind {
            b"IHDR" => {
                if data.len() != 13 {
                    return Err("malformed PNG IHDR".to_string());
                }
                width = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                height = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
                let depth = data[8];
                let color = data[9];
                if data[10] != 0 || data[11] != 0 || data[12] != 0 {
                    return Err("interlaced PNG is not supported".to_string());
                }
                channels = match (depth, color) {
                    (8, 2) => 3,
                    (8, 6) => 4,
                    _ => return Err("only 8-bit RGB/RGBA PNG is supported".to_string()),
                };
                seen_ihdr = true;
            }
            b"IDAT" => compressed.extend_from_slice(data),
            b"IEND" => break,
            _ => {}
        }
        pos = next;
    }

    if !seen_ihdr || width == 0 || height == 0 {
        return Err("PNG has no valid header".to_string());
    }
    if compressed.is_empty() {
        return Err("PNG has no image data".to_string());
    }
    if width as usize > usize::MAX / channels {
        return Err("PNG row is too large".to_string());
    }

    let stride = width as usize * channels;
    let rows = height as usize;
    let expected = rows
        .checked_mul(stride + 1)
        .ok_or_else(|| "PNG is too large".to_string())?;

    let mut raw = Vec::with_capacity(expected);
    flate2::read::ZlibDecoder::new(&compressed[..])
        .read_to_end(&mut raw)
        .map_err(|err| format!("cannot inflate PNG: {err}"))?;
    if raw.len() != expected {
        return Err(format!(
            "PNG data size mismatch: got {}, expected {expected}",
            raw.len()
        ));
    }

    // PNG stores unmultiplied RGBA; egui wants exactly that.
    let mut rgba = vec![0u8; rows * stride];
    let mut previous = vec![0u8; stride];
    for y in 0..rows {
        let line_start = y * (stride + 1);
        let filter = raw[line_start];
        let filtered = &raw[line_start + 1..line_start + stride + 1];
        let row = &mut rgba[y * stride..(y + 1) * stride];
        for x in 0..stride {
            let left = if x >= channels { row[x - channels] } else { 0 };
            let above = previous[x];
            let upper_left = if x >= channels {
                previous[x - channels]
            } else {
                0
            };
            let value = match filter {
                0 => filtered[x],
                1 => filtered[x].wrapping_add(left),
                2 => filtered[x].wrapping_add(above),
                3 => filtered[x].wrapping_add(((left as u16 + above as u16) / 2) as u8),
                4 => filtered[x].wrapping_add(paeth(left, above, upper_left)),
                other => return Err(format!("unsupported PNG filter {other}")),
            };
            row[x] = value;
        }
        previous.copy_from_slice(row);
    }

    if channels == 3 {
        // Promote RGB to RGBA with fully opaque pixels.
        let mut expanded = Vec::with_capacity(rows * width as usize * 4);
        for pixel in rgba.chunks_exact(3) {
            expanded.extend_from_slice(&[pixel[0], pixel[1], pixel[2], 255]);
        }
        rgba = expanded;
    }

    Ok(DecodedImage {
        width,
        height,
        rgba,
    })
}

/// Workshop mod icons are usually JPEGs.  `image` is only used for those;
/// PNGs keep going through the dependency-free decoder above.
fn decode_jpeg(bytes: &[u8]) -> Result<DecodedImage, String> {
    let decoded = image::load_from_memory_with_format(bytes, image::ImageFormat::Jpeg)
        .map_err(|error| error.to_string())?;
    let rgba = decoded.to_rgba8();
    Ok(DecodedImage {
        width: rgba.width(),
        height: rgba.height(),
        rgba: rgba.into_raw(),
    })
}

#[derive(Default)]
struct PngImageLoader {
    cache: Mutex<HashMap<String, ImagePoll>>,
}

impl ImageLoader for PngImageLoader {
    fn id(&self) -> &str {
        concat!(module_path!(), "::PngImageLoader")
    }

    fn load(&self, ctx: &Context, uri: &str, _size_hint: egui::load::SizeHint) -> ImageLoadResult {
        let bare = uri.split('?').next().unwrap_or(uri).to_ascii_lowercase();
        let is_picture = bare.ends_with(".png")
            || bare.ends_with(".jpg")
            || bare.ends_with(".jpeg");
        let is_mod_icon = bare.starts_with("bytes://mod/");
        if !is_picture && !is_mod_icon {
            return Err(LoadError::NotSupported);
        }
        if let Some(poll) = self
            .cache
            .lock()
            .map_err(|_| LoadError::Loading("PNG cache is poisoned".into()))?
            .get(uri)
        {
            return Ok(poll.clone());
        }

        let bytes = if let Some(path) = uri.strip_prefix("file://") {
            let path = PathBuf::from(path);
            let bytes = fs::read(&path)
                .map_err(|error| LoadError::Loading(format!("{}: {}", path.display(), error)))?;
            egui::load::Bytes::Shared(Arc::from(bytes))
        } else {
            let loaders = ctx.loaders();
            match loaders.include.load(ctx, uri)? {
                BytesPoll::Ready { bytes, .. } => bytes,
                BytesPoll::Pending { .. } => return Ok(ImagePoll::Pending { size: None }),
            }
        };
        let raw: &[u8] = &bytes;
        let image = if raw.starts_with(&[0xff, 0xd8, 0xff]) {
            decode_jpeg(raw).map_err(LoadError::Loading)?
        } else {
            decode_png(raw).map_err(LoadError::Loading)?
        };
        let color = ColorImage::from_rgba_unmultiplied(
            [image.width as usize, image.height as usize],
            &image.rgba,
        );
        let poll = ImagePoll::Ready {
            image: Arc::new(color),
        };
        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(uri.to_string(), poll.clone());
        }
        Ok(poll)
    }

    fn forget(&self, uri: &str) {
        if let Ok(mut cache) = self.cache.lock() {
            cache.remove(uri);
        }
    }

    fn forget_all(&self) {
        if let Ok(mut cache) = self.cache.lock() {
            cache.clear();
        }
    }

    fn byte_size(&self) -> usize {
        self.cache
            .lock()
            .map(|cache| {
                cache
                    .values()
                    .map(|poll| match poll {
                        ImagePoll::Ready { image } => image.pixels.len() * 4,
                        ImagePoll::Pending { .. } => 0,
                    })
                    .sum()
            })
            .unwrap_or(0)
    }
}

/// Install a decoder for every `*.png` byte URI created by `include_image!`.
pub fn install(ctx: &Context) {
    ctx.add_image_loader(Arc::new(PngImageLoader::default()));
}

/// RGBA bytes for the packaged app icon, used for the native window icon.
pub fn app_icon() -> IconData {
    match decode_png(include_bytes!("../../assets/app_icon.png")) {
        Ok(image) => IconData {
            rgba: image.rgba,
            width: image.width,
            height: image.height,
        },
        Err(_) => IconData::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::{app_icon, decode_png, install};

    #[test]
    fn decodes_every_bundled_image() {
        let cases: [(&[u8], u32, u32); 7] = [
            (include_bytes!("../../assets/app_icon.png"), 256, 256),
            (
                include_bytes!("../../assets/easter_4308_big.png"),
                322,
                700,
            ),
            (
                include_bytes!("../../assets/easter_4308_preview.png"),
                320,
                360,
            ),
            (
                include_bytes!("../../assets/easter_4308_thumb.png"),
                128,
                128,
            ),
            (
                include_bytes!("../../assets/easter_4343_preview.png"),
                320,
                360,
            ),
            (
                include_bytes!("../../assets/easter_4343_thumb.png"),
                128,
                128,
            ),
            (include_bytes!("../../assets/truck_photo.png"), 128, 128),
        ];
        for (bytes, width, height) in cases {
            let image = decode_png(bytes).expect("bundled PNG must decode");
            assert_eq!(image.width, width);
            assert_eq!(image.height, height);
            assert_eq!(image.rgba.len(), (width as usize) * (height as usize) * 4);
            assert!(image.rgba.iter().any(|byte| *byte != 0));
        }
    }

    #[test]
    fn app_icon_has_native_icon_dimensions() {
        let icon = app_icon();
        assert_eq!(icon.width, 256);
        assert_eq!(icon.height, 256);
        assert_eq!(icon.rgba.len(), 256 * 256 * 4);
    }

    #[test]
    fn decoded_pixels_match_the_bundled_icon() {
        let image = decode_png(include_bytes!("../../assets/app_icon.png")).unwrap();
        let first = ((32 * 4)..(32 * 4 + 4))
            .map(|index| image.rgba[index])
            .collect::<Vec<_>>();
        let center = ((128 * 256 + 128) * 4..((128 * 256 + 128) * 4 + 4))
            .map(|index| image.rgba[index])
            .collect::<Vec<_>>();
        assert_eq!(first, vec![156, 140, 89, 255]);
        assert_eq!(center, vec![116, 117, 107, 255]);
    }

    #[test]
    fn rejects_non_png_bytes() {
        assert!(decode_png(b"not a png").is_err());
    }

    #[test]
    fn include_image_widget_loads_after_install() {
        let ctx = egui::Context::default();
        install(&ctx);
        let image = egui::Image::new(egui::include_image!("../../assets/app_icon.png"))
            .fit_to_exact_size(egui::vec2(34.0, 34.0));
        let loaded = image
            .load_for_size(&ctx, egui::vec2(34.0, 34.0))
            .expect("bundled logo must load through the installed decoder");
        assert!(loaded.is_ready());
    }

    #[test]
    fn include_image_widget_uploads_a_texture_when_painted() {
        let ctx = egui::Context::default();
        install(&ctx);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.add(
                egui::Image::new(egui::include_image!("../../assets/app_icon.png"))
                    .fit_to_exact_size(egui::vec2(34.0, 34.0)),
            );
        });
        assert!(
            !output.textures_delta.set.is_empty(),
            "painted image must upload a texture"
        );
        output.textures_delta.clear();
    }
}
