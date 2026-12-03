//! Bounded static glTF / GLB triangle meshes for the hierarchy builder.
mod animation;
mod deform;
mod environment;
pub use environment::{HdrEnvironmentError, HdrEnvironmentOptions, generate_hdr_environment};
mod images;
mod ktx2;
mod meshopt;
mod playback;
pub use playback::GltfAnimationPlayback;
mod skin;
pub use animation::{import_glb_animated_geometry, import_gltf_animated_geometry};
pub use images::{GltfTextureImportError, import_glb_textures, import_gltf_textures};

use crate::hierarchy_builder::BuildInput;
use std::{collections::BTreeMap, sync::Arc};
use threex_core::texture_mips::{
    MipDescriptor, MipLayout, TextureMaterial, TextureScene, TexturedMesh, TexturedVertex,
    texture_scene_command,
};
use threex_core::{AssetId, AssetRef, asset_pages::page_hash, identity, multiply};

#[derive(Debug, Clone, Copy)]
pub struct GltfGeometryBudget {
    pub file_bytes: usize,
    pub node_visits: usize,
    pub vertices: usize,
    pub triangles: usize,
}

impl Default for GltfGeometryBudget {
    fn default() -> Self {
        Self {
            file_bytes: 8 << 20,
            node_visits: 4096,
            vertices: 16_384,
            triangles: 16_384,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GltfGeometryError {
    Format,
    Unsupported,
    Limit,
}

/// Import the default scene (or first scene) of a static, embedded GLB.
/// Bake node transforms and emit triangle lists in metres.
pub fn import_glb_geometry(
    bytes: &[u8],
    id: AssetId,
    revision: u64,
    budget: GltfGeometryBudget,
) -> Result<BuildInput, GltfGeometryError> {
    use GltfGeometryError::Format;
    let gltf = parse_glb(bytes, budget)?;
    let blob = embedded_buffer(&gltf)?;
    let reference = AssetRef::new(id, revision, page_hash(bytes)).ok_or(Format)?;
    import_geometry(&gltf, &[blob], reference, budget, None)
}

/// Import JSON glTF geometry with caller-supplied, decoded buffer bytes in
/// document order. URI resolution and I/O belong to the caller.
pub fn import_gltf_geometry(
    json: &[u8],
    sources: &[&[u8]],
    id: AssetId,
    revision: u64,
    budget: GltfGeometryBudget,
) -> Result<BuildInput, GltfGeometryError> {
    use GltfGeometryError::Format;
    use sha2::{Digest, Sha256};
    let (gltf, buffers) = parse_external_gltf(json, sources, budget)?;
    let mut hash = Sha256::new();
    hash.update(b"ThreeX glTF geometry v1");
    hash.update((json.len() as u64).to_le_bytes());
    hash.update(json);
    for bytes in &buffers {
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    }
    let reference = AssetRef::new(id, revision, hash.finalize().into()).ok_or(Format)?;
    import_geometry(&gltf, &buffers, reference, budget, None)
}

fn parse_external_gltf<'a>(
    json: &[u8],
    sources: &[&'a [u8]],
    budget: GltfGeometryBudget,
) -> Result<(gltf::Gltf, Vec<&'a [u8]>), GltfGeometryError> {
    use GltfGeometryError::{Format, Limit, Unsupported};
    let total = sources
        .iter()
        .try_fold(json.len(), |size, bytes| size.checked_add(bytes.len()))
        .ok_or(Limit)?;
    if total > budget.file_bytes {
        return Err(Limit);
    }
    let gltf = gltf::Gltf::from_slice(json).map_err(|_| Format)?;
    if gltf.blob.is_some() || gltf.buffers().len() != sources.len() {
        return Err(Format);
    }
    let buffers = gltf
        .buffers()
        .zip(sources)
        .map(|(buffer, source)| {
            if !matches!(buffer.source(), gltf::buffer::Source::Uri(_)) {
                return Err(Unsupported);
            }
            source.get(..buffer.length()).ok_or(Format)
        })
        .collect::<Result<_, _>>()?;
    Ok((gltf, buffers))
}

fn parse_glb(bytes: &[u8], budget: GltfGeometryBudget) -> Result<gltf::Gltf, GltfGeometryError> {
    use GltfGeometryError::{Format, Limit};
    if bytes.len() > budget.file_bytes {
        return Err(Limit);
    }
    if !bytes.starts_with(b"glTF") {
        return Err(Format);
    }
    gltf::Gltf::from_slice(bytes).map_err(|_| Format)
}

fn embedded_buffer(gltf: &gltf::Gltf) -> Result<&[u8], GltfGeometryError> {
    use GltfGeometryError::{Format, Unsupported};
    let blob = gltf.blob.as_deref().ok_or(Format)?;
    let mut buffers = gltf.buffers();
    let buffer = buffers.next().ok_or(Format)?;
    if buffers.next().is_some() || !matches!(buffer.source(), gltf::buffer::Source::Bin) {
        return Err(Unsupported);
    }
    blob.get(..buffer.length()).ok_or(Format)
}

/// Encode an opaque GLB's base-color materials and UV meshes as a Document edit.
/// The resolver supplies authenticated RGBA8 mip materials for textured glTF
/// materials, including their baked base-color factor and document-local sidecars.
/// The resolver receives the base-color texture index and linear RGBA factor.
pub fn import_glb_base_color_command(
    bytes: &[u8],
    budget: GltfGeometryBudget,
    mut resolve: impl FnMut(usize, [f32; 4]) -> Result<Arc<TextureMaterial>, GltfGeometryError>,
) -> Result<Vec<u8>, GltfGeometryError> {
    let gltf = parse_glb(bytes, budget)?;
    base_color_command(
        &gltf,
        &[embedded_buffer(&gltf)?],
        budget,
        |texture, factor| resolve(texture.index(), factor),
    )
}

fn base_color_command(
    gltf: &gltf::Gltf,
    buffers: &[&[u8]],
    budget: GltfGeometryBudget,
    mut resolve: impl FnMut(
        gltf::Texture<'_>,
        [f32; 4],
    ) -> Result<Arc<TextureMaterial>, GltfGeometryError>,
) -> Result<Vec<u8>, GltfGeometryError> {
    let scene = base_color_scene(
        gltf,
        buffers,
        budget,
        None,
        |texture, factor, _| resolve(texture, factor),
        |_, _| Ok(()),
    )?;
    texture_scene_command(&scene).map_err(|error| match error {
        threex_core::texture_mips::MipError::Budget => GltfGeometryError::Limit,
        _ => GltfGeometryError::Format,
    })
}

fn base_color_scene(
    gltf: &gltf::Gltf,
    buffers: &[&[u8]],
    mut budget: GltfGeometryBudget,
    pose: Option<&animation::Pose>,
    mut resolve: impl FnMut(
        gltf::Texture<'_>,
        [f32; 4],
        bool,
    ) -> Result<Arc<TextureMaterial>, GltfGeometryError>,
    mut prepare_mesh: impl FnMut(&gltf::Primitive<'_>, usize) -> Result<(), GltfGeometryError>,
) -> Result<TextureScene, GltfGeometryError> {
    use GltfGeometryError::{Format, Limit, Unsupported};
    let mut remaining = 16usize << 20;
    budget.vertices = budget.vertices.min(remaining / size_of::<TexturedVertex>());
    budget.triangles = budget.triangles.min(remaining / size_of::<[u32; 3]>());
    let mut scene = TextureScene::default();
    let mut materials = BTreeMap::new();
    visit_geometry(
        gltf,
        buffers,
        budget,
        pose,
        |primitive, positions, triangles| {
            if scene.meshes.len() >= 4096 {
                return Err(Limit);
            }
            remaining = remaining
                .checked_sub(positions.len() * size_of::<TexturedVertex>())
                .and_then(|left| left.checked_sub(triangles.len() * size_of::<[u32; 3]>()))
                .ok_or(Limit)?;
            let material = primitive.material();
            let transparent = material.alpha_mode() != gltf::material::AlphaMode::Opaque;
            if transparent && pose.is_none() {
                return Err(Unsupported);
            }
            let pbr = material.pbr_metallic_roughness();
            let info = pbr.base_color_texture();
            let slot = if let Some(&slot) = materials.get(&material.index()) {
                slot
            } else {
                if scene.materials.len() >= 256 {
                    return Err(Limit);
                }
                let factor = pbr.base_color_factor();
                if factor
                    .iter()
                    .any(|component| !(0.0..=1.0).contains(component))
                {
                    return Err(Format);
                }
                let entry = if let Some(info) = &info {
                    resolve(info.texture(), factor, transparent)?
                } else {
                    solid_material(factor)?
                };
                let slot = scene.materials.len();
                remaining = remaining.checked_sub(entry.coarse.len()).ok_or(Limit)?;
                scene.materials.push(entry);
                materials.insert(material.index(), slot);
                slot
            };
            let uv = if let Some(info) = info {
                read_uv(
                    &primitive,
                    buffers,
                    info.tex_coord(),
                    info.extension_value("KHR_texture_transform"),
                    positions.len(),
                )?
            } else {
                vec![[0.; 2]; positions.len()]
            };
            prepare_mesh(&primitive, positions.len())?;
            let vertices: Vec<_> = positions
                .into_iter()
                .zip(uv)
                .map(|(position, uv)| TexturedVertex { position, uv })
                .collect();
            scene.meshes.push(Arc::new(TexturedMesh {
                material: slot,
                vertices: vertices.into(),
                indices: triangles.into_iter().flatten().collect(),
            }));
            Ok(())
        },
    )?;
    Ok(scene)
}

#[derive(serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct UvTransform {
    offset: [f32; 2],
    rotation: f32,
    scale: [f32; 2],
    tex_coord: Option<u32>,
}

impl Default for UvTransform {
    fn default() -> Self {
        Self {
            offset: [0.; 2],
            rotation: 0.,
            scale: [1.; 2],
            tex_coord: None,
        }
    }
}

fn read_uv(
    primitive: &gltf::Primitive<'_>,
    buffers: &[&[u8]],
    set: u32,
    transform: Option<&serde_json::Value>,
    count: usize,
) -> Result<Vec<[f32; 2]>, GltfGeometryError> {
    use GltfGeometryError::{Format, Unsupported};
    use gltf::accessor::Dimensions;
    let transform = transform
        .map(<UvTransform as serde::Deserialize>::deserialize)
        .transpose()
        .map_err(|_| Format)?
        .unwrap_or_default();
    let accessor = primitive
        .get(&gltf::Semantic::TexCoords(
            transform.tex_coord.unwrap_or(set),
        ))
        .ok_or(Format)?;
    if accessor.sparse().is_some() || accessor.dimensions() != Dimensions::Vec2 {
        return Err(Unsupported);
    }
    if accessor.count() != count || !accessor_fits(&accessor, buffers) {
        return Err(Format);
    }
    let mut uv = read_vectors(accessor, buffers)?;
    let (sin, cos) = transform.rotation.sin_cos();
    for value in &mut uv {
        let u = value[0] * transform.scale[0];
        let v = value[1] * transform.scale[1];
        *value = [
            cos * u - sin * v + transform.offset[0],
            sin * u + cos * v + transform.offset[1],
        ];
    }
    if uv.len() != count || uv.iter().flatten().any(|value| !value.is_finite()) {
        return Err(Format);
    }
    Ok(uv)
}

fn read_vectors<const N: usize>(
    accessor: gltf::Accessor<'_>,
    buffers: &[&[u8]],
) -> Result<Vec<[f32; N]>, GltfGeometryError>
where
    [f32; N]: gltf::accessor::Item,
    [i8; N]: gltf::accessor::Item,
    [u8; N]: gltf::accessor::Item,
    [i16; N]: gltf::accessor::Item,
    [u16; N]: gltf::accessor::Item,
{
    use GltfGeometryError::{Format, Unsupported};
    use gltf::accessor::{DataType, Iter};
    let source = |buffer: gltf::Buffer<'_>| buffers.get(buffer.index()).copied();
    let normalize = accessor.normalized();
    macro_rules! integer {
        ($ty:ty) => {
            Iter::<[$ty; N]>::new(accessor, source)
                .ok_or(Format)?
                .map(|vector| {
                    vector.map(|component| {
                        if normalize {
                            (f32::from(component) / f32::from(<$ty>::MAX)).max(-1.)
                        } else {
                            f32::from(component)
                        }
                    })
                })
                .collect()
        };
    }
    Ok(match accessor.data_type() {
        DataType::F32 if !normalize => Iter::<[f32; N]>::new(accessor, source)
            .ok_or(Format)?
            .collect(),
        DataType::I8 => integer!(i8),
        DataType::U8 => integer!(u8),
        DataType::I16 => integer!(i16),
        DataType::U16 => integer!(u16),
        _ => return Err(Unsupported),
    })
}

fn solid_material(factor: [f32; 4]) -> Result<Arc<TextureMaterial>, GltfGeometryError> {
    let [r, g, b, _] = factor;
    let coarse = vec![
        (r * 255.).round() as u8,
        (g * 255.).round() as u8,
        (b * 255.).round() as u8,
        255,
    ];
    let hash = page_hash(&coarse);
    let layout = MipLayout::new([1, 1], &[MipDescriptor { offset: 0, hash }], 4)
        .map_err(|_| GltfGeometryError::Format)?;
    Ok(Arc::new(TextureMaterial {
        source: hash,
        layout,
        coarse,
    }))
}

fn import_geometry(
    gltf: &gltf::Gltf,
    buffers: &[&[u8]],
    reference: AssetRef,
    budget: GltfGeometryBudget,
    pose: Option<&animation::Pose>,
) -> Result<BuildInput, GltfGeometryError> {
    let mut vertices = Vec::new();
    let mut triangles = Vec::new();
    visit_geometry(
        gltf,
        buffers,
        budget,
        pose,
        |_, positions, local_triangles| {
            let base = vertices.len() as u32;
            vertices.extend(positions);
            triangles.extend(
                local_triangles
                    .into_iter()
                    .map(|triangle| triangle.map(|index| base + index)),
            );
            Ok(())
        },
    )?;
    Ok(BuildInput {
        reference,
        vertices: vertices.into_boxed_slice(),
        triangles: triangles.into_boxed_slice(),
        locks: Box::new([]),
    })
}

type NodeWorld<'a> = (gltf::Node<'a>, [[f32; 4]; 4]);

fn scene_nodes<'a>(
    gltf: &'a gltf::Gltf,
    mut visits_left: usize,
    pose: Option<&animation::Pose>,
) -> Result<Vec<NodeWorld<'a>>, GltfGeometryError> {
    use GltfGeometryError::{Format, Limit};
    let scene = gltf
        .default_scene()
        .or_else(|| gltf.scenes().next())
        .ok_or(Format)?;
    let mut stack = Vec::new();
    for node in scene.nodes() {
        visits_left = visits_left.checked_sub(1).ok_or(Limit)?;
        stack.push((node, identity()));
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut instances = Vec::new();
    while let Some((node, parent)) = stack.pop() {
        let local = match pose {
            Some(pose) => pose.transform(&node)?,
            None => node.transform().matrix(),
        };
        let world = multiply(parent, local);
        if world.iter().flatten().any(|value| !value.is_finite())
            || world.map(|column| column[3]) != [0., 0., 0., 1.]
        {
            return Err(Format);
        }
        if !seen.insert(node.index()) {
            return Err(Format);
        }
        for child in node.children() {
            visits_left = visits_left.checked_sub(1).ok_or(Limit)?;
            stack.push((child, world));
        }
        instances.push((node, world));
    }
    Ok(instances)
}

fn visit_geometry(
    gltf: &gltf::Gltf,
    buffers: &[&[u8]],
    budget: GltfGeometryBudget,
    pose: Option<&animation::Pose>,
    mut visit: impl FnMut(
        gltf::Primitive<'_>,
        Vec<[f32; 3]>,
        Vec<[u32; 3]>,
    ) -> Result<(), GltfGeometryError>,
) -> Result<(), GltfGeometryError> {
    use GltfGeometryError::{Format, Limit, Unsupported};
    if gltf.extensions_required().next().is_some()
        || (pose.is_none() && gltf.animations().next().is_some())
    {
        return Err(Unsupported);
    }
    let instances = scene_nodes(gltf, budget.node_visits, pose)?;
    let worlds = instances
        .iter()
        .map(|(node, world)| (node.index(), *world))
        .collect();
    let mut vertices_left = budget.vertices.min(u32::MAX as usize);
    let mut triangles_left = budget.triangles;
    let mut seen_triangles = false;
    for (node, world) in instances {
        if let Some(mesh) = node.mesh() {
            let palette = node
                .skin()
                .map(|skin| skin::palette(skin, buffers, &worlds))
                .transpose()?;
            let target_count = morph_target_count(&mesh)?;
            let weights = pose
                .and_then(|pose| pose.weights(node.index()))
                .or_else(|| node.weights())
                .or_else(|| mesh.weights());
            if weights.is_some_and(|values| {
                values.len() != target_count || values.iter().any(|weight| !weight.is_finite())
            }) {
                return Err(Format);
            }
            let [x, y, z] = world[..3].try_into().unwrap();
            let [x, y, z] = [x, y, z].map(|column: [f32; 4]| column.map(f64::from));
            let determinant = x[0] * (y[1] * z[2] - y[2] * z[1])
                - x[1] * (y[0] * z[2] - y[2] * z[0])
                + x[2] * (y[0] * z[1] - y[1] * z[0]);
            for primitive in mesh.primitives() {
                if primitive.mode() != gltf::mesh::Mode::Triangles {
                    return Err(Unsupported);
                }
                let positions = primitive.get(&gltf::Semantic::Positions).ok_or(Format)?;
                let indices = primitive.indices();
                if positions.sparse().is_some()
                    || indices
                        .as_ref()
                        .is_some_and(|index| index.sparse().is_some())
                {
                    return Err(Unsupported);
                }
                use gltf::accessor::{DataType, Dimensions};
                if positions.dimensions() != Dimensions::Vec3
                    || indices.as_ref().is_some_and(|index| {
                        !matches!(
                            index.data_type(),
                            DataType::U8 | DataType::U16 | DataType::U32
                        ) || index.dimensions() != Dimensions::Scalar
                    })
                {
                    return Err(Unsupported);
                }
                if !accessor_fits(&positions, buffers)
                    || indices
                        .as_ref()
                        .is_some_and(|index| !accessor_fits(index, buffers))
                {
                    return Err(Format);
                }
                let count = positions.count();
                let index_count = indices.as_ref().map_or(count, gltf::Accessor::count);
                if count == 0 || index_count == 0 || !index_count.is_multiple_of(3) {
                    return Err(Format);
                }
                vertices_left = vertices_left.checked_sub(count).ok_or(Limit)?;
                triangles_left = triangles_left.checked_sub(index_count / 3).ok_or(Limit)?;
                let mut triangles = Vec::with_capacity(index_count / 3);
                let reader = primitive.reader(|buffer| buffers.get(buffer.index()).copied());
                let mut vertices = read_vectors(positions, buffers)?;
                if vertices.len() != count {
                    return Err(Format);
                }
                apply_position_morphs(&primitive, buffers, weights, &mut vertices)?;
                if let Some(palette) = &palette {
                    skin::apply(&primitive, buffers, palette, &mut vertices)?;
                } else {
                    for value in &mut vertices {
                        *value = skin::transform_position(world, *value);
                    }
                }
                if vertices.iter().flatten().any(|value| !value.is_finite()) {
                    return Err(Format);
                }
                let mut indices: Box<dyn Iterator<Item = u32>> = if indices.is_some() {
                    Box::new(reader.read_indices().ok_or(Format)?.into_u32())
                } else {
                    Box::new(0..count as u32)
                };
                for _ in 0..index_count / 3 {
                    let mut triangle = [0; 3];
                    for index in &mut triangle {
                        let local = indices.next().ok_or(Format)?;
                        if local as usize >= count {
                            return Err(Format);
                        }
                        *index = local;
                    }
                    if palette.is_none() && determinant < 0. {
                        triangle.swap(1, 2);
                    }
                    triangles.push(triangle);
                }
                if indices.next().is_some() {
                    return Err(Format);
                }
                visit(primitive, vertices, triangles)?;
                seen_triangles = true;
            }
        }
    }
    if !seen_triangles {
        return Err(Format);
    }
    Ok(())
}

fn morph_target_count(mesh: &gltf::Mesh<'_>) -> Result<usize, GltfGeometryError> {
    use GltfGeometryError::{Format, Limit};
    let mut primitives = mesh.primitives();
    let count = primitives.next().ok_or(Format)?.morph_targets().len();
    if count > 64 {
        return Err(Limit);
    }
    if primitives.any(|primitive| primitive.morph_targets().len() != count) {
        return Err(Format);
    }
    Ok(count)
}

fn apply_position_morphs(
    primitive: &gltf::Primitive<'_>,
    buffers: &[&[u8]],
    weights: Option<&[f32]>,
    vertices: &mut [[f32; 3]],
) -> Result<(), GltfGeometryError> {
    use GltfGeometryError::Format;
    use gltf::accessor::Dimensions;
    for (index, target) in primitive.morph_targets().enumerate() {
        let Some(accessor) = target.positions() else {
            continue;
        };
        if accessor.dimensions() != Dimensions::Vec3
            || accessor.count() != vertices.len()
            || !accessor_fits(&accessor, buffers)
        {
            return Err(Format);
        }
        let weight = weights.map_or(0., |values| values[index]);
        if weight == 0. {
            continue;
        }
        let offsets = read_vectors::<3>(accessor, buffers)?;
        if offsets.len() != vertices.len() {
            return Err(Format);
        }
        for (vertex, delta) in vertices.iter_mut().zip(offsets) {
            for axis in 0..3 {
                vertex[axis] = weight.mul_add(delta[axis], vertex[axis]);
            }
        }
    }
    Ok(())
}

fn accessor_fits(accessor: &gltf::Accessor<'_>, buffers: &[&[u8]]) -> bool {
    let element = accessor.size();
    let count = accessor.count();
    if count == 0 {
        return false;
    }
    let sparse = accessor.sparse();
    if let Some(view) = accessor.view() {
        let stride = view.stride().unwrap_or(element);
        let end = (count - 1)
            .checked_mul(stride)
            .and_then(|offset| offset.checked_add(accessor.offset()))
            .and_then(|offset| offset.checked_add(element));
        if stride < element
            || end.is_none_or(|end| end > view.length())
            || buffer_view_bytes(&view, buffers).is_none()
        {
            return false;
        }
    } else if sparse.is_none() || accessor.offset() != 0 {
        return false;
    }

    let Some(sparse) = sparse else { return true };
    let sparse_count = sparse.count();
    if sparse_count == 0 || sparse_count > count {
        return false;
    }
    let indices = sparse.indices();
    let index_size = indices.index_type().size();
    let Some(index_bytes) = packed_sparse_bytes(
        &indices.view(),
        indices.offset(),
        sparse_count,
        index_size,
        index_size,
        buffers,
    ) else {
        return false;
    };
    let values = sparse.values();
    if packed_sparse_bytes(
        &values.view(),
        values.offset(),
        sparse_count,
        element,
        accessor.data_type().size(),
        buffers,
    )
    .is_none()
    {
        return false;
    }
    let mut previous = None;
    for bytes in index_bytes.chunks_exact(index_size) {
        let mut index = [0; 4];
        index[..index_size].copy_from_slice(bytes);
        let index = u32::from_le_bytes(index) as usize;
        if index >= count || previous.is_some_and(|previous| index <= previous) {
            return false;
        }
        previous = Some(index);
    }
    true
}

fn buffer_view_bytes<'a>(view: &gltf::buffer::View<'_>, buffers: &[&'a [u8]]) -> Option<&'a [u8]> {
    let blob = buffers.get(view.buffer().index())?;
    blob.get(view.offset()..view.offset().checked_add(view.length())?)
}

fn packed_sparse_bytes<'a>(
    view: &gltf::buffer::View<'_>,
    offset: usize,
    count: usize,
    element: usize,
    alignment: usize,
    buffers: &[&'a [u8]],
) -> Option<&'a [u8]> {
    if view.stride().is_some()
        || view.target().is_some()
        || !offset.is_multiple_of(alignment)
        || !view.offset().checked_add(offset)?.is_multiple_of(alignment)
    {
        return None;
    }
    let end = offset.checked_add(count.checked_mul(element)?)?;
    buffer_view_bytes(view, buffers)?.get(offset..end)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(index: u16) -> Vec<u8> {
        let mut json = br#"{
            "asset":{"version":"2.0"},"scene":0,
            "scenes":[{"nodes":[0]}],
            "nodes":[{"translation":[3,0,0],"children":[1]},{"mesh":0,"scale":[-1,1,1]}],
            "meshes":[{"primitives":[{"attributes":{"POSITION":0},"indices":1}]}],
            "buffers":[{"byteLength":44}],
            "bufferViews":[{"buffer":0,"byteOffset":0,"byteLength":36},{"buffer":0,"byteOffset":36,"byteLength":6}],
            "accessors":[
                {"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","min":[0,0,0],"max":[1,1,0]},
                {"bufferView":1,"componentType":5123,"count":3,"type":"SCALAR"}
            ]
        }"#.to_vec();
        json.resize(json.len().next_multiple_of(4), b' ');
        let mut bin = Vec::new();
        for position in [[0f32, 0., 0.], [1., 0., 0.], [0., 1., 0.]] {
            for component in position {
                bin.extend(component.to_le_bytes());
            }
        }
        for index in [0u16, 1, index, 0] {
            bin.extend(index.to_le_bytes());
        }
        let mut file = b"glTF".to_vec();
        file.extend(2u32.to_le_bytes());
        file.extend(((28 + json.len() + bin.len()) as u32).to_le_bytes());
        file.extend((json.len() as u32).to_le_bytes());
        file.extend(b"JSON");
        file.extend(json);
        file.extend((bin.len() as u32).to_le_bytes());
        file.extend(b"BIN\0");
        file.extend(bin);
        file
    }

    #[test]
    fn imports_baked_glb_triangles_and_reversed_winding() {
        let id = AssetId::from_bytes([1; 16]).unwrap();
        let bytes = fixture(2);
        let input = import_glb_geometry(&bytes, id, 7, Default::default()).unwrap();
        assert_eq!(*input.vertices, [[3., 0., 0.], [2., 0., 0.], [3., 1., 0.]]);
        assert_eq!(*input.triangles, [[0, 2, 1]]);
        assert_eq!(
            input.reference,
            AssetRef::new(id, 7, page_hash(&bytes)).unwrap()
        );
        let invalid = fixture(3);
        assert!(matches!(
            import_glb_geometry(&invalid, id, 7, Default::default()),
            Err(GltfGeometryError::Format)
        ));
        for budget in [
            GltfGeometryBudget {
                file_bytes: bytes.len() - 1,
                ..Default::default()
            },
            GltfGeometryBudget {
                node_visits: 1,
                ..Default::default()
            },
            GltfGeometryBudget {
                vertices: 2,
                ..Default::default()
            },
            GltfGeometryBudget {
                triangles: 0,
                ..Default::default()
            },
        ] {
            assert!(matches!(
                import_glb_geometry(&bytes, id, 7, budget),
                Err(GltfGeometryError::Limit)
            ));
        }
    }
    #[test]
    fn json_gltf_uses_only_supplied_buffers_and_hashes_the_data() {
        let id = AssetId::from_bytes([2; 16]).unwrap();
        let bytes = fixture(2);
        let json_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        let json = std::str::from_utf8(&bytes[20..20 + json_len])
            .unwrap()
            .replace(
                r#""byteLength":44"#,
                r#""byteLength":44,"uri":"fixture.bin""#,
            );
        let bin = &bytes[28 + json_len..];
        let input =
            import_gltf_geometry(json.as_bytes(), &[bin], id, 1, Default::default()).unwrap();
        assert_eq!(*input.triangles, [[0, 2, 1]]);
        assert!(matches!(
            import_gltf_geometry(json.as_bytes(), &[], id, 1, Default::default()),
            Err(GltfGeometryError::Format)
        ));
        let mut changed = bin.to_vec();
        changed[..4].copy_from_slice(&0.5f32.to_le_bytes());
        let other =
            import_gltf_geometry(json.as_bytes(), &[&changed], id, 1, Default::default()).unwrap();
        assert_ne!(input.reference, other.reference);
        assert_eq!(other.vertices[0], [2.5, 0., 0.]);
    }
    #[test]
    fn imported_glb_publishes_and_reopens_as_hierarchy_asset() {
        use crate::hierarchy_asset::HierarchyAssetReader;
        use crate::hierarchy_builder::{BuildSettings, HierarchyBuilder};
        use threex_core::{
            cluster_builder::{ClusterBudget, ParentGeometryBudget},
            simplify::SimplifyBudget,
        };
        let temp = crate::tests::Temp::new();
        let input = import_glb_geometry(
            &fixture(2),
            AssetId::from_bytes([3; 16]).unwrap(),
            1,
            Default::default(),
        )
        .unwrap();
        let settings = BuildSettings {
            cluster: ClusterBudget {
                leaf_triangles: 1,
                max_triangles: 1,
                max_nodes: 1,
            },
            parents: ParentGeometryBudget {
                simplify: SimplifyBudget {
                    target_triangles: 1,
                    max_error: 1.,
                    max_attempts: 1,
                    max_input_triangles: 1,
                },
                max_source_vertices: 3,
                max_stored_triangles: 1,
                max_total_attempts: 1,
            },
        };
        let builder =
            HierarchyBuilder::start_persistent(temp.0.join("cache"), Default::default()).unwrap();
        let output = temp.0.join("import.threex");
        let artifact = builder
            .try_submit(std::sync::Arc::new(input), settings, output.clone())
            .unwrap()
            .wait(std::time::Duration::from_secs(5))
            .unwrap();
        let mut reader = HierarchyAssetReader::open(output, artifact.reference()).unwrap();
        let page = reader.read_page(artifact.reference(), 0).unwrap();
        assert_eq!(page.vertex_bytes().len(), 36);
        assert_eq!(page.index_bytes().len(), 12);
    }
}
