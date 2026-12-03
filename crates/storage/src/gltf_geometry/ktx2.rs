use super::GltfGeometryError;
use GltfGeometryError::{Format, Limit, Unsupported};
use basisu::{
    DecodeFlags, TargetFormat, Transcoder,
    ktx2::{BasisFormat, Ktx2Header},
};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

pub(super) const EXTENSION: &str = "KHR_texture_basisu";
pub(super) const MIME: &str = "image/ktx2";
pub(super) const MAGIC: &[u8] = b"\xABKTX 20\xBB\r\n\x1A\n";

// Material readers use core texture indices after JSON validation.
pub(super) fn select_sources(
    root: &mut Map<String, Value>,
    images: &BTreeMap<&str, &[u8]>,
    required: bool,
) -> Result<(), GltfGeometryError> {
    let Some(textures) = root.get("textures") else {
        return Ok(());
    };
    let replacements = textures
        .as_array()
        .ok_or(Format)?
        .iter()
        .map(|texture| {
            let Some(extension) = texture["extensions"].get(EXTENSION) else {
                return Ok(None);
            };
            let source = extension["source"].as_u64().ok_or(Format)?;
            let index = usize::try_from(source).map_err(|_| Format)?;
            let image = root["images"].get(index).ok_or(Format)?;
            if !required
                && texture.get("source").is_some()
                && image["uri"]
                    .as_str()
                    .is_some_and(|uri| !images.contains_key(uri))
            {
                return Ok(None);
            }
            Ok(Some(source))
        })
        .collect::<Result<Vec<_>, _>>()?;
    for (texture, source) in root["textures"]
        .as_array_mut()
        .ok_or(Format)?
        .iter_mut()
        .zip(replacements)
    {
        if let Some(source) = source {
            texture["source"] = Value::from(source);
        } else if let Some(extensions) =
            texture.get_mut("extensions").and_then(Value::as_object_mut)
        {
            extensions.remove(EXTENSION);
        }
    }
    Ok(())
}

pub(super) fn inspect(bytes: &[u8], max_edge: u32) -> Result<Ktx2Header, GltfGeometryError> {
    let header = Ktx2Header::parse(bytes).ok_or(Format)?;
    if header.width.max(header.height) > max_edge {
        return Err(Limit);
    }
    if header.layer_count != 0
        || header.face_count != 1
        || header.has_anim_key
        || !matches!(
            (header.format, header.supercompression),
            (BasisFormat::Etc1s, 1) | (BasisFormat::Uastc, 0 | 2)
        )
    {
        return Err(Unsupported);
    }
    if header.supercompression == 2 {
        for (level, entry) in header.levels.iter().enumerate() {
            let blocks = |edge: u32| u64::from((edge >> level).max(1).div_ceil(4));
            let expected = blocks(header.width) * blocks(header.height) * 16;
            if entry.uncompressed_byte_length != expected {
                return Err(Format);
            }
            let end = entry
                .byte_offset
                .checked_add(entry.byte_length)
                .ok_or(Format)?;
            let start = usize::try_from(entry.byte_offset).map_err(|_| Format)?;
            let end = usize::try_from(end).map_err(|_| Format)?;
            let mut data = bytes.get(start..end).ok_or(Format)?;
            let (frame, _) = ruzstd::frame::read_frame_header(&mut data).map_err(|_| Format)?;
            if frame.header.window_size().map_err(|_| Format)? > u64::from(max_edge).pow(2) * 4 {
                return Err(Limit);
            }
        }
    }
    Ok(header)
}

pub(super) fn decode_level(
    transcoder: &Transcoder<'_>,
    level: u32,
    size: [u32; 2],
) -> Result<Vec<u8>, GltfGeometryError> {
    let mut pixels = vec![0; (size[0] * size[1] * 4) as usize];
    let format = TargetFormat::Rgba32;
    if transcoder.output_size(level, format).ok() != Some(pixels.len()) {
        return Err(Format);
    }
    transcoder
        .transcode_into(level, format, DecodeFlags::default(), &mut pixels)
        .map_err(|_| Format)?;
    Ok(pixels)
}
