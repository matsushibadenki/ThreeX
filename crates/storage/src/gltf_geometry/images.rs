use super::{
    GltfGeometryBudget, GltfGeometryError, base_color_command, embedded_buffer, ktx2,
    parse_external_gltf, parse_glb,
};
use crate::{DocumentStore, asset_revision::stage};
use image::{ImageDecoder, ImageFormat, ImageReader, Limits};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Cursor, Read},
    sync::Arc,
};
use threex_core::{
    asset_pages::page_hash,
    texture_mips::{MipDescriptor, MipLayout, TextureMaterial},
};

const MAX_IMAGE_EDGE: u32 = 2048;
const MAX_IMPORT_MIP_BYTES: usize = 64 << 20;

#[derive(Debug)]
pub enum GltfTextureImportError {
    Geometry(GltfGeometryError),
    Sidecar(io::Error),
}

/// Import embedded PNG/JPEG base colors and publish the immutable detailed mip
/// sidecars before returning the Document edit. The caller commits the edit.
pub fn import_glb_textures(
    bytes: &[u8],
    store: &DocumentStore,
    budget: GltfGeometryBudget,
) -> Result<Vec<u8>, GltfTextureImportError> {
    let geometry = GltfTextureImportError::Geometry;
    let gltf = parse_glb(bytes, budget).map_err(geometry)?;
    let blob = embedded_buffer(&gltf).map_err(geometry)?;
    import_textures(&gltf, &[blob], &BTreeMap::new(), store, budget)
}

/// Import a JSON glTF with caller-supplied buffers in document order and
/// image bytes keyed by the exact URI in the JSON. Never opens a source URI.
pub fn import_gltf_textures(
    json: &[u8],
    buffers: &[&[u8]],
    images: &BTreeMap<&str, &[u8]>,
    store: &DocumentStore,
    mut budget: GltfGeometryBudget,
) -> Result<Vec<u8>, GltfTextureImportError> {
    let geometry = GltfTextureImportError::Geometry;
    budget.file_bytes = images
        .values()
        .try_fold(budget.file_bytes, |remaining, bytes| {
            remaining.checked_sub(bytes.len())
        })
        .ok_or_else(|| geometry(GltfGeometryError::Limit))?;
    let (gltf, buffers) = parse_external_gltf(json, buffers, budget).map_err(geometry)?;
    import_textures(&gltf, &buffers, images, store, budget)
}

fn import_textures(
    gltf: &gltf::Gltf,
    buffers: &[&[u8]],
    images: &BTreeMap<&str, &[u8]>,
    store: &DocumentStore,
    budget: GltfGeometryBudget,
) -> Result<Vec<u8>, GltfTextureImportError> {
    let geometry = GltfTextureImportError::Geometry;
    let mut sources = BTreeMap::new();
    let mut sidecars = BTreeMap::new();
    let mut remaining = MAX_IMPORT_MIP_BYTES;
    let command = base_color_command(gltf, buffers, budget, |texture, factor| {
        let source = texture.source();
        let [r, g, b, _] = factor;
        let key = (source.index(), [r, g, b].map(f32::to_bits));
        if let Some(material) = sources.get(&key) {
            return Ok(Arc::clone(material));
        }
        let (material, pages) = decode(source, buffers, images, factor, &mut remaining)?;
        let material = Arc::new(material);
        if material.layout.count() > 1 {
            sidecars.entry(material.source).or_insert(pages);
        }
        sources.insert(key, material.clone());
        Ok(material)
    })
    .map_err(geometry)?;

    if !sidecars.is_empty() {
        fs::create_dir_all(&store.root).map_err(GltfTextureImportError::Sidecar)?;
    }
    for (source, pages) in sidecars {
        publish(store, source, &pages).map_err(GltfTextureImportError::Sidecar)?;
    }
    Ok(command)
}

pub(super) fn decode(
    image: gltf::Image<'_>,
    buffers: &[&[u8]],
    images: &BTreeMap<&str, &[u8]>,
    factor: [f32; 4],
    remaining: &mut usize,
) -> Result<(TextureMaterial, Vec<u8>), GltfGeometryError> {
    decode_pages(image, buffers, images, Some(factor), false, remaining)
}

pub(super) fn decode_pages(
    image: gltf::Image<'_>,
    buffers: &[&[u8]],
    images: &BTreeMap<&str, &[u8]>,
    factor: Option<[f32; 4]>,
    preserve_alpha: bool,
    remaining: &mut usize,
) -> Result<(TextureMaterial, Vec<u8>), GltfGeometryError> {
    use GltfGeometryError::{Format, Unsupported};
    let (bytes, mime_type) = match image.source() {
        gltf::image::Source::View { view, mime_type } => {
            let buffer = buffers.get(view.buffer().index()).ok_or(Format)?;
            let end = view.offset().checked_add(view.length()).ok_or(Format)?;
            (
                buffer.get(view.offset()..end).ok_or(Format)?,
                Some(mime_type),
            )
        }
        gltf::image::Source::Uri { uri, mime_type } => {
            let bytes = images.get(uri).copied().ok_or(Unsupported)?;
            (bytes, mime_type)
        }
    };
    if mime_type == Some(ktx2::MIME) || (mime_type.is_none() && bytes.starts_with(ktx2::MAGIC)) {
        let header = ktx2::inspect(bytes, MAX_IMAGE_EDGE)?;
        return pack_mips(
            [header.width, header.height],
            header.level_count,
            factor,
            preserve_alpha,
            remaining,
            {
                let mut transcoder = None;
                move |level, size| {
                    if transcoder.is_none() {
                        transcoder = Some(basisu::Transcoder::new(bytes).map_err(|_| Format)?);
                    }
                    ktx2::decode_level(transcoder.as_ref().ok_or(Format)?, level, size)
                }
            },
        );
    }
    let format = match mime_type {
        Some("image/png") => ImageFormat::Png,
        Some("image/jpeg") => ImageFormat::Jpeg,
        Some(_) => return Err(Unsupported),
        None => match image::guess_format(bytes).map_err(image_error)? {
            format @ (ImageFormat::Png | ImageFormat::Jpeg) => format,
            _ => return Err(Unsupported),
        },
    };
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_EDGE);
    limits.max_image_height = Some(MAX_IMAGE_EDGE);
    limits.max_alloc = Some(64 << 20);
    reader.limits(limits);
    let decoder = reader.into_decoder().map_err(image_error)?;
    let (width, height) = decoder.dimensions();
    let mut decoder = Some(decoder);
    pack_mips(
        [width, height],
        1,
        factor,
        preserve_alpha,
        remaining,
        |_, _| {
            Ok(
                image::DynamicImage::from_decoder(decoder.take().ok_or(Format)?)
                    .map_err(image_error)?
                    .into_rgba8()
                    .into_raw(),
            )
        },
    )
}

fn pack_mips(
    size: [u32; 2],
    authored_levels: u32,
    factor: Option<[f32; 4]>,
    preserve_alpha: bool,
    remaining: &mut usize,
    mut decode: impl FnMut(u32, [u32; 2]) -> Result<Vec<u8>, GltfGeometryError>,
) -> Result<(TextureMaterial, Vec<u8>), GltfGeometryError> {
    use GltfGeometryError::{Format, Limit};
    let [width, height] = size;
    if size.contains(&0) {
        return Err(Format);
    }
    if width.max(height) > MAX_IMAGE_EDGE {
        return Err(Limit);
    }
    let levels = 1 + width.max(height).ilog2();
    let byte_count: usize = (0..levels)
        .map(|level| (width >> level).max(1) as usize * (height >> level).max(1) as usize * 4)
        .sum();
    *remaining = remaining.checked_sub(byte_count).ok_or(Limit)?;

    if !(1..=levels).contains(&authored_levels) {
        return Err(Format);
    }
    let tables: Option<[[u8; 256]; 3]> = factor.map(|factor| {
        std::array::from_fn(|channel| {
            std::array::from_fn(|index| {
                let srgb = index as f32 / 255.;
                let linear = if srgb <= 0.04045 {
                    srgb / 12.92
                } else {
                    ((srgb + 0.055) / 1.055).powf(2.4)
                };
                (linear * factor[channel] * 255.).round() as u8
            })
        })
    });
    let mut pages = Vec::with_capacity(byte_count);
    let mut descriptors = Vec::with_capacity(levels as usize);
    let mut pixels = Vec::new();
    let mut previous = size;
    for level in 0..levels {
        let current = size.map(|edge| (edge >> level).max(1));
        if level < authored_levels {
            pixels = decode(level, current)?;
            if pixels.len() != (current[0] * current[1] * 4) as usize {
                return Err(Format);
            }
            for rgba in pixels.chunks_exact_mut(4) {
                if let Some(tables) = &tables {
                    for channel in 0..3 {
                        rgba[channel] = tables[channel][rgba[channel] as usize];
                    }
                }
                if !preserve_alpha {
                    rgba[3] = 255;
                }
            }
        } else {
            pixels = downsample(&pixels, previous, current);
        }
        descriptors.push(MipDescriptor {
            offset: pages.len() as u64,
            hash: page_hash(&pixels),
        });
        pages.extend_from_slice(&pixels);
        previous = current;
    }
    let layout = MipLayout::new(size, &descriptors, pages.len() as u64).map_err(|_| Format)?;
    Ok((
        TextureMaterial {
            source: page_hash(&pages),
            layout,
            coarse: pixels,
        },
        pages,
    ))
}

fn image_error(error: image::ImageError) -> GltfGeometryError {
    match error {
        image::ImageError::Limits(_) => GltfGeometryError::Limit,
        _ => GltfGeometryError::Format,
    }
}

fn downsample(source: &[u8], [width, height]: [u32; 2], [w, h]: [u32; 2]) -> Vec<u8> {
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        let rows = y * height / h..(y + 1) * height / h;
        for x in 0..w {
            let columns = x * width / w..(x + 1) * width / w;
            let count = rows.len() as u32 * columns.len() as u32;
            let mut rgb = [0u32; 3];
            let mut alpha = 0u32;
            for row in rows.clone() {
                for column in columns.clone() {
                    let index = ((row * width + column) * 4) as usize;
                    let opacity = u32::from(source[index + 3]);
                    alpha += opacity;
                    for channel in 0..3 {
                        rgb[channel] += u32::from(source[index + channel]) * opacity;
                    }
                }
            }
            out.extend(rgb.map(|value| ((value + alpha / 2) / alpha.max(1)) as u8));
            out.push(((alpha + count / 2) / count) as u8);
        }
    }
    out
}

fn publish(store: &DocumentStore, source: [u8; 32], pages: &[u8]) -> io::Result<()> {
    let target = store.texture_path(source);
    match matching_sidecar(&target, pages) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let staged = stage(&store.root, pages)?;
            match fs::hard_link(&staged.0, &target) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    matching_sidecar(&target, pages)?;
                }
                Err(error) => return Err(error),
            }
        }
        Err(error) => return Err(error),
    }
    #[cfg(unix)]
    File::open(&store.root)?.sync_all()?;
    Ok(())
}

fn matching_sidecar(path: &std::path::Path, pages: &[u8]) -> io::Result<()> {
    let mut file = File::open(path)?;
    let mismatch = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "texture sidecar content mismatch",
        )
    };
    if file.metadata()?.len() != pages.len() as u64 {
        return Err(mismatch());
    }
    let mut buffer = [0; 8192];
    for expected in pages.chunks(buffer.len()) {
        let actual = &mut buffer[..expected.len()];
        file.read_exact(actual)?;
        if actual != expected {
            return Err(mismatch());
        }
    }
    Ok(())
}
