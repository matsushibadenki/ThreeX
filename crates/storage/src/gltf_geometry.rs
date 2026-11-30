//! Bounded static glTF / GLB triangle meshes for the hierarchy builder.
use crate::hierarchy_builder::BuildInput;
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
    use GltfGeometryError::{Format, Limit, Unsupported};
    if bytes.len() > budget.file_bytes {
        return Err(Limit);
    }
    if !bytes.starts_with(b"glTF") {
        return Err(Format);
    }
    let gltf = gltf::Gltf::from_slice(bytes).map_err(|_| Format)?;
    let blob = gltf.blob.as_deref().ok_or(Format)?;
    let mut buffers = gltf.buffers();
    let buffer = buffers.next().ok_or(Format)?;
    if buffers.next().is_some() || !matches!(buffer.source(), gltf::buffer::Source::Bin) {
        return Err(Unsupported);
    }
    let blob = blob.get(..buffer.length()).ok_or(Format)?;
    let reference = AssetRef::new(id, revision, page_hash(bytes)).ok_or(Format)?;
    import_geometry(&gltf, &[blob], reference, budget)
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
    use GltfGeometryError::{Format, Limit, Unsupported};
    use sha2::{Digest, Sha256};
    if json.len() > budget.file_bytes {
        return Err(Limit);
    }
    let gltf = gltf::Gltf::from_slice(json).map_err(|_| Format)?;
    if gltf.blob.is_some() || gltf.buffers().len() != sources.len() {
        return Err(Format);
    }
    let total = sources
        .iter()
        .try_fold(json.len(), |size, bytes| size.checked_add(bytes.len()))
        .ok_or(Limit)?;
    if total > budget.file_bytes {
        return Err(Limit);
    }
    let mut buffers = Vec::with_capacity(sources.len());
    let mut hash = Sha256::new();
    hash.update(b"ThreeX glTF geometry v1");
    hash.update((json.len() as u64).to_le_bytes());
    hash.update(json);
    for (buffer, source) in gltf.buffers().zip(sources) {
        if !matches!(buffer.source(), gltf::buffer::Source::Uri(_)) {
            return Err(Unsupported);
        }
        let bytes = source.get(..buffer.length()).ok_or(Format)?;
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
        buffers.push(bytes);
    }
    let reference = AssetRef::new(id, revision, hash.finalize().into()).ok_or(Format)?;
    import_geometry(&gltf, &buffers, reference, budget)
}

fn import_geometry(
    gltf: &gltf::Gltf,
    buffers: &[&[u8]],
    reference: AssetRef,
    budget: GltfGeometryBudget,
) -> Result<BuildInput, GltfGeometryError> {
    use GltfGeometryError::{Format, Limit, Unsupported};
    if gltf.extensions_required().next().is_some() || gltf.animations().next().is_some() {
        return Err(Unsupported);
    }
    let scene = gltf
        .default_scene()
        .or_else(|| gltf.scenes().next())
        .ok_or(Format)?;
    let mut stack = Vec::new();
    let mut visits_left = budget.node_visits;
    for node in scene.nodes() {
        visits_left = visits_left.checked_sub(1).ok_or(Limit)?;
        stack.push((node, identity()));
    }
    let mut vertices = Vec::new();
    let mut triangles = Vec::new();
    while let Some((node, parent)) = stack.pop() {
        let world = multiply(parent, node.transform().matrix());
        if world.iter().flatten().any(|value| !value.is_finite())
            || world.map(|column| column[3]) != [0., 0., 0., 1.]
        {
            return Err(Format);
        }
        if node.skin().is_some() {
            return Err(Unsupported);
        }
        if let Some(mesh) = node.mesh() {
            let [x, y, z] = world[..3].try_into().unwrap();
            let [x, y, z] = [x, y, z].map(|column: [f32; 4]| column.map(f64::from));
            let determinant = x[0] * (y[1] * z[2] - y[2] * z[1])
                - x[1] * (y[0] * z[2] - y[2] * z[0])
                + x[2] * (y[0] * z[1] - y[1] * z[0]);
            for primitive in mesh.primitives() {
                if primitive.mode() != gltf::mesh::Mode::Triangles
                    || primitive.morph_targets().len() != 0
                {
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
                if positions.data_type() != DataType::F32
                    || positions.dimensions() != Dimensions::Vec3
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
                if count > budget.vertices.saturating_sub(vertices.len())
                    || index_count / 3 > budget.triangles.saturating_sub(triangles.len())
                    || count > (u32::MAX as usize).saturating_sub(vertices.len())
                {
                    return Err(Limit);
                }
                let base = vertices.len() as u32;
                let reader = primitive.reader(|buffer| buffers.get(buffer.index()).copied());
                let positions = reader.read_positions().ok_or(Format)?;
                for value in positions {
                    let transformed = std::array::from_fn(|row| {
                        world[0][row] * value[0]
                            + world[1][row] * value[1]
                            + world[2][row] * value[2]
                            + world[3][row]
                    });
                    if transformed.iter().any(|value| !value.is_finite()) {
                        return Err(Format);
                    }
                    vertices.push(transformed);
                }
                if vertices.len() != base as usize + count {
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
                        *index = base + local;
                    }
                    if determinant < 0. {
                        triangle.swap(1, 2);
                    }
                    triangles.push(triangle);
                }
                if indices.next().is_some() {
                    return Err(Format);
                }
            }
        }
        for child in node.children() {
            visits_left = visits_left.checked_sub(1).ok_or(Limit)?;
            stack.push((child, world));
        }
    }
    if triangles.is_empty() {
        return Err(Format);
    }
    Ok(BuildInput {
        reference,
        vertices: vertices.into_boxed_slice(),
        triangles: triangles.into_boxed_slice(),
        locks: Box::new([]),
    })
}

fn accessor_fits(accessor: &gltf::Accessor<'_>, buffers: &[&[u8]]) -> bool {
    let Some(view) = accessor.view() else {
        return false;
    };
    let Some(blob) = buffers.get(view.buffer().index()) else {
        return false;
    };
    let element = accessor.size();
    let stride = view.stride().unwrap_or(element);
    if stride < element
        || view
            .offset()
            .checked_add(view.length())
            .is_none_or(|end| end > blob.len())
    {
        return false;
    }
    accessor
        .count()
        .checked_sub(1)
        .and_then(|count| count.checked_mul(stride))
        .and_then(|offset| offset.checked_add(accessor.offset()))
        .and_then(|offset| offset.checked_add(element))
        .is_some_and(|end| end <= view.length())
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
