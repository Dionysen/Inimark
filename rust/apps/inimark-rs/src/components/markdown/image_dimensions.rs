//! 图片头部尺寸探测与有界元数据缓存。

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use super::image::ImageResolvedSource;

const MAX_IMAGE_DIMENSION_ENTRIES: usize = 1024;

#[derive(Default)]
struct ImageDimensionCache {
    entries: HashMap<PathBuf, Option<(u32, u32)>>,
    least_to_most_recent: VecDeque<PathBuf>,
}

static IMAGE_DIMENSION_CACHE: OnceLock<Mutex<ImageDimensionCache>> = OnceLock::new();

/// 取图片固有尺寸；本地文件只读文件头，内嵌图片使用解析时缓存的尺寸。
pub(crate) fn dimensions_for_source(source: &ImageResolvedSource) -> Option<(u32, u32)> {
    match source {
        ImageResolvedSource::Local(path) => cached_local_dimensions(path),
        ImageResolvedSource::Embedded { dimensions, .. } => *dimensions,
        ImageResolvedSource::Remote(_) => None,
    }
}

fn cached_local_dimensions(path: &Path) -> Option<(u32, u32)> {
    let cache = IMAGE_DIMENSION_CACHE.get_or_init(|| Mutex::new(ImageDimensionCache::default()));
    let mut cache = cache.lock().unwrap_or_else(|error| error.into_inner());

    if let Some(dimensions) = cache.entries.get(path).copied() {
        cache.least_to_most_recent.retain(|entry| entry != path);
        cache.least_to_most_recent.push_back(path.to_path_buf());
        return dimensions;
    }

    let dimensions = read_local_dimensions(path);
    cache.entries.insert(path.to_path_buf(), dimensions);
    cache.least_to_most_recent.push_back(path.to_path_buf());
    while cache.entries.len() > MAX_IMAGE_DIMENSION_ENTRIES {
        let Some(oldest) = cache.least_to_most_recent.pop_front() else {
            break;
        };
        cache.entries.remove(&oldest);
    }
    dimensions
}

fn read_local_dimensions(path: &Path) -> Option<(u32, u32)> {
    let mut file = File::open(path).ok()?;
    let mut header = Vec::with_capacity(4096);
    std::io::Read::by_ref(&mut file)
        .take(4096)
        .read_to_end(&mut header)
        .ok()?;

    if let Some(dimensions) = extract_image_dimensions(&header) {
        return Some(dimensions);
    }
    if header.len() < 4096 {
        return None;
    }

    // 少数 JPEG 的 EXIF 段较大，首段未读到 SOF 时最多再扩读 60 KiB。
    let mut extended = header;
    extended.reserve(60 * 1024);
    std::io::Read::by_ref(&mut file)
        .take(60 * 1024)
        .read_to_end(&mut extended)
        .ok()?;
    extract_image_dimensions(&extended)
}

/// 从 PNG、JPEG、GIF、WebP 或 BMP 头部提取像素尺寸。
pub(crate) fn extract_image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes.len() >= 24 {
        return nonzero_dimensions(
            u32::from_be_bytes(bytes[16..20].try_into().ok()?),
            u32::from_be_bytes(bytes[20..24].try_into().ok()?),
        );
    }

    if (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) && bytes.len() >= 10 {
        return nonzero_dimensions(
            u16::from_le_bytes(bytes[6..8].try_into().ok()?) as u32,
            u16::from_le_bytes(bytes[8..10].try_into().ok()?) as u32,
        );
    }

    if bytes.starts_with(b"RIFF") && bytes.len() >= 16 && &bytes[8..12] == b"WEBP" {
        let tag = &bytes[12..16];
        let dimensions = if tag == b"VP8 " && bytes.len() >= 30 {
            (
                (u16::from_le_bytes(bytes[26..28].try_into().ok()?) & 0x3FFF) as u32,
                (u16::from_le_bytes(bytes[28..30].try_into().ok()?) & 0x3FFF) as u32,
            )
        } else if tag == b"VP8L" && bytes.len() >= 25 {
            let b0 = bytes[21] as u32;
            let b1 = bytes[22] as u32;
            let b2 = bytes[23] as u32;
            let b3 = bytes[24] as u32;
            (
                1 + (b0 | ((b1 & 0x3F) << 8)),
                1 + ((b1 >> 6) | (b2 << 2) | ((b3 & 0x0F) << 10)),
            )
        } else if tag == b"VP8X" && bytes.len() >= 30 {
            (
                1 + bytes[24] as u32 + ((bytes[25] as u32) << 8) + ((bytes[26] as u32) << 16),
                1 + bytes[27] as u32 + ((bytes[28] as u32) << 8) + ((bytes[29] as u32) << 16),
            )
        } else {
            return None;
        };
        return nonzero_dimensions(dimensions.0, dimensions.1);
    }

    if bytes.starts_with(&[0xFF, 0xD8])
        && let Some(dimensions) = jpeg_dimensions(bytes)
    {
        return nonzero_dimensions(dimensions.0, dimensions.1);
    }

    if bytes.starts_with(b"BM") && bytes.len() >= 26 {
        let width = i32::from_le_bytes(bytes[18..22].try_into().ok()?).unsigned_abs();
        let height = i32::from_le_bytes(bytes[22..26].try_into().ok()?).unsigned_abs();
        return nonzero_dimensions(width, height);
    }

    None
}

fn jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut index = 2;
    while index < bytes.len() {
        if bytes[index] != 0xFF {
            index += 1;
            continue;
        }
        while index < bytes.len() && bytes[index] == 0xFF {
            index += 1;
        }
        let marker = *bytes.get(index)?;
        index += 1;

        if marker == 0xDA || marker == 0xD9 {
            return None;
        }
        if marker == 0x00 || (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            continue;
        }

        let length = u16::from_be_bytes(bytes.get(index..index + 2)?.try_into().ok()?) as usize;
        if length < 2 {
            return None;
        }
        if matches!(marker, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) && length >= 7 {
            let height =
                u16::from_be_bytes(bytes.get(index + 3..index + 5)?.try_into().ok()?) as u32;
            let width =
                u16::from_be_bytes(bytes.get(index + 5..index + 7)?.try_into().ok()?) as u32;
            return Some((width, height));
        }
        index = index.checked_add(length)?;
    }
    None
}

fn nonzero_dimensions(width: u32, height: u32) -> Option<(u32, u32)> {
    (width > 0 && height > 0).then_some((width, height))
}
