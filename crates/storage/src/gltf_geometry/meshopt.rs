use super::{GltfGeometryBudget, GltfGeometryError, ktx2};
use GltfGeometryError::{Format, Limit, Unsupported};
use meshopt::ffi;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

const EXT: &str = "EXT_meshopt_compression";
const KHR: &str = "KHR_meshopt_compression";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CompressedView<'a> {
    buffer: usize,
    #[serde(default)]
    byte_offset: usize,
    byte_length: usize,
    byte_stride: usize,
    count: usize,
    mode: &'a str,
    filter: Option<&'a str>,
}

pub(super) fn prepare(
    json_bytes: &[u8],
    mut sources: Vec<Vec<u8>>,
    bin: Option<&[u8]>,
    images: &BTreeMap<&str, &[u8]>,
    budget: GltfGeometryBudget,
) -> Result<(gltf::Gltf, Vec<Vec<u8>>), GltfGeometryError> {
    let input_bytes = sources
        .iter()
        .try_fold(json_bytes.len(), |size, source| {
            size.checked_add(source.len())
        })
        .and_then(|size| size.checked_add(bin.map_or(0, <[u8]>::len)))
        .ok_or(Limit)?;
    if input_bytes > budget.file_bytes {
        return Err(Limit);
    }
    let mut document: Value = serde_json::from_slice(json_bytes).map_err(|_| Format)?;
    let root = document.as_object_mut().ok_or(Format)?;
    let mut basis_required = false;
    if let Some(required) = root.get_mut("extensionsRequired") {
        let required = required.as_array_mut().ok_or(Format)?;
        for name in required.iter() {
            match name.as_str().ok_or(Format)? {
                EXT | KHR | "KHR_mesh_quantization" | "KHR_texture_transform" => {}
                ktx2::EXTENSION => basis_required = true,
                _ => return Err(Unsupported),
            }
        }
        required.clear();
    }

    ktx2::select_sources(root, images, basis_required)?;
    let buffers = root.entry("buffers").or_insert_with(|| json!([]));
    let buffers = buffers.as_array_mut().ok_or(Format)?;
    let lengths = buffers
        .iter()
        .map(|buffer| number(&buffer["byteLength"]))
        .collect::<Result<Vec<_>, _>>()?;
    if let Some(bytes) = bin {
        if buffers.is_empty() || buffers[0].get("uri").is_some() {
            return Err(Format);
        }
        sources = vec![Vec::new(); buffers.len()];
        sources[0] = bytes.get(..lengths[0]).ok_or(Format)?.to_vec();
    } else if sources.len() != buffers.len() {
        return Err(Format);
    }

    for (index, (buffer, source)) in buffers.iter().zip(&mut sources).enumerate() {
        let fallback = [EXT, KHR]
            .iter()
            .any(|name| buffer["extensions"][*name]["fallback"].as_bool() == Some(true));
        if source.is_empty()
            && (fallback || buffer.get("uri").is_none() && !(bin.is_some() && index == 0))
        {
            continue;
        }
        if source.len() < lengths[index] || (bin.is_none() && buffer["uri"].as_str().is_none()) {
            return Err(Format);
        }
        source.truncate(lengths[index]);
    }

    let expanded_index = buffers.len();
    let mut expanded = Vec::new();
    if let Some(views) = root.get_mut("bufferViews") {
        for view in views.as_array_mut().ok_or(Format)? {
            let buffer = number(&view["buffer"])?;
            let length = number(&view["byteLength"])?;
            let offset = view.get("byteOffset").map(number).transpose()?.unwrap_or(0);
            let end = offset.checked_add(length).ok_or(Format)?;
            if end > *lengths.get(buffer).ok_or(Format)? {
                return Err(Format);
            }
            let ext = view["extensions"].get(EXT);
            let khr = view["extensions"].get(KHR);
            let Some(extension) = khr.or(ext) else {
                sources[buffer].get(offset..end).ok_or(Format)?;
                continue;
            };
            let compressed = CompressedView::deserialize(extension).map_err(|_| Format)?;
            let stride = view.get("byteStride").map(number).transpose()?;
            if stride.is_some_and(|stride| stride != compressed.byte_stride) {
                return Err(Format);
            }
            let start = expanded.len().checked_add(3).ok_or(Limit)? & !3;
            let expanded_end = start.checked_add(length).ok_or(Limit)?;
            if expanded_end > budget.file_bytes {
                return Err(Limit);
            }
            expanded
                .try_reserve(expanded_end - expanded.len())
                .map_err(|_| Limit)?;
            expanded.resize(start, 0);
            decode(&compressed, &sources, length, khr.is_some(), &mut expanded)?;
            view["buffer"] = json!(expanded_index);
            view["byteOffset"] = json!(start);
        }
    }
    if !expanded.is_empty() {
        root["buffers"]
            .as_array_mut()
            .ok_or(Format)?
            .push(json!({"byteLength": expanded.len()}));
        sources.push(expanded);
    }
    let root = serde_json::from_value(document).map_err(|_| Format)?;
    let gltf = gltf::Gltf {
        document: gltf::Document::from_json(root).map_err(|_| Format)?,
        blob: None,
    };
    Ok((gltf, sources))
}

fn number(value: &Value) -> Result<usize, GltfGeometryError> {
    usize::try_from(value.as_u64().ok_or(Format)?).map_err(|_| Limit)
}

fn decode(
    view: &CompressedView<'_>,
    sources: &[Vec<u8>],
    length: usize,
    khr: bool,
    expanded: &mut Vec<u8>,
) -> Result<(), GltfGeometryError> {
    let stride = view.byte_stride;
    let count = view.count;
    if count == 0 || count.checked_mul(stride) != Some(length) || view.byte_length == 0 {
        return Err(Format);
    }
    let filter: Option<unsafe extern "C" fn(*mut std::ffi::c_void, usize, usize)> =
        match (view.mode, view.filter.unwrap_or("NONE")) {
            (_, "NONE") => None,
            ("ATTRIBUTES", "OCTAHEDRAL") if matches!(stride, 4 | 8) => {
                Some(ffi::meshopt_decodeFilterOct)
            }
            ("ATTRIBUTES", "QUATERNION") if stride == 8 => Some(ffi::meshopt_decodeFilterQuat),
            ("ATTRIBUTES", "EXPONENTIAL") if stride.is_multiple_of(4) => {
                Some(ffi::meshopt_decodeFilterExp)
            }
            ("ATTRIBUTES", "COLOR") if khr && matches!(stride, 4 | 8) => {
                Some(ffi::meshopt_decodeFilterColor)
            }
            _ => return Err(Format),
        };
    let decoder = match view.mode {
        "ATTRIBUTES" if (4..=256).contains(&stride) && stride.is_multiple_of(4) => {
            ffi::meshopt_decodeVertexBuffer
        }
        "TRIANGLES" if matches!(stride, 2 | 4) && count.is_multiple_of(3) => {
            ffi::meshopt_decodeIndexBuffer
        }
        "INDICES" if matches!(stride, 2 | 4) => ffi::meshopt_decodeIndexSequence,
        _ => return Err(Format),
    };
    let end = view
        .byte_offset
        .checked_add(view.byte_length)
        .ok_or(Format)?;
    let encoded = sources
        .get(view.buffer)
        .and_then(|source| source.get(view.byte_offset..end))
        .ok_or(Format)?;
    // The native codec writes typed indices and filter components into this allocation.
    let mut words = Vec::<u32>::new();
    let word_count = length.div_ceil(4);
    words.try_reserve_exact(word_count).map_err(|_| Limit)?;
    words.resize(word_count, 0);
    let output = &mut bytemuck::cast_slice_mut::<_, u8>(&mut words)[..length];
    let destination = output.as_mut_ptr().cast();
    // The validated mode fixes the required stride and the destination holds count * stride bytes.
    if unsafe { decoder(destination, count, stride, encoded.as_ptr(), encoded.len()) } != 0 {
        return Err(Format);
    }
    if let Some(filter) = filter {
        // Reject zero divisors in the native octahedral and color filters.
        let zero_component = |component: usize| {
            let width = stride / 4;
            output.chunks_exact(stride).any(|element| {
                element[component * width..(component + 1) * width]
                    .iter()
                    .all(|&byte| byte == 0)
            })
        };
        if matches!(view.filter, Some("OCTAHEDRAL")) && zero_component(2)
            || matches!(view.filter, Some("COLOR")) && zero_component(3)
        {
            return Err(Format);
        }
        // Filter-specific strides were checked above, and filters operate in place.
        unsafe { filter(destination, count, stride) };
    }
    expanded.extend_from_slice(output);
    Ok(())
}
