use super::{
    GltfGeometryBudget, GltfGeometryError, accessor_fits, animation::Pose, read_vectors,
    scene_nodes, skin,
};
use GltfGeometryError::{Format, Limit};
use std::collections::BTreeMap;

type Matrix = [[f32; 4]; 4];
type Bounds = [[f32; 3]; 2];
type Words = [u32; 4];

const MAX_GEOMETRY_BYTES: usize = 64 << 20;

pub(super) struct MeshDeform {
    pub geometry: Vec<Words>,
    vertex_count: usize,
    node: usize,
    bounds: Bounds,
    targets: Vec<Bounds>,
    default_weights: Option<Vec<f32>>,
    joints: usize,
}

pub(super) fn prepare(
    gltf: &gltf::Gltf,
    buffers: &[&[u8]],
    budget: GltfGeometryBudget,
    pose: &Pose,
) -> Result<Vec<MeshDeform>, GltfGeometryError> {
    let nodes = scene_nodes(gltf, budget.node_visits, Some(pose))?;
    let mut remaining = MAX_GEOMETRY_BYTES / size_of::<Words>();
    let mut meshes = Vec::new();
    for (node, _) in nodes {
        let Some(mesh) = node.mesh() else { continue };
        let joints = node.skin().map_or(0, |skin| skin.joints().len());
        for primitive in mesh.primitives() {
            let accessor = primitive.get(&gltf::Semantic::Positions).ok_or(Format)?;
            let vertex_count = accessor.count();
            let targets = primitive.morph_targets().len();
            let fixed = vertex_count.checked_mul(targets + 1).ok_or(Limit)?;
            remaining = remaining.checked_sub(fixed).ok_or(Limit)?;
            let mut geometry = Vec::with_capacity(fixed);
            let bounds = append_positions(read_vectors::<3>(accessor, buffers)?, &mut geometry)?;
            let mut target_bounds = Vec::with_capacity(targets);
            for target in primitive.morph_targets() {
                let bounds = if let Some(accessor) = target.positions() {
                    if !accessor_fits(&accessor, buffers) {
                        return Err(Format);
                    }
                    let positions = read_vectors::<3>(accessor, buffers)?;
                    if positions.len() != vertex_count {
                        return Err(Format);
                    }
                    append_positions(positions, &mut geometry)?
                } else {
                    geometry.resize(geometry.len() + vertex_count, [0; 4]);
                    [[0.; 3]; 2]
                };
                target_bounds.push(bounds);
            }
            if joints != 0 {
                let mut exceeded = false;
                skin::visit_influences(
                    &primitive,
                    buffers,
                    joints,
                    vertex_count,
                    |vertex, active| {
                        if let Some(left) = remaining.checked_sub(active.len()) {
                            remaining = left;
                            geometry[vertex][3] = geometry.len() as u32;
                            geometry.extend(
                                active
                                    .iter()
                                    .map(|&(joint, weight)| [joint as u32, weight.to_bits(), 0, 0]),
                            );
                        } else {
                            exceeded = true;
                        }
                    },
                )?;
                if exceeded {
                    return Err(Limit);
                }
            }
            let default_weights = node
                .weights()
                .or_else(|| mesh.weights())
                .map(<[f32]>::to_vec);
            meshes.push(MeshDeform {
                geometry,
                vertex_count,
                node: node.index(),
                bounds,
                targets: target_bounds,
                default_weights,
                joints,
            });
        }
    }
    Ok(meshes)
}

fn append_positions(
    positions: Vec<[f32; 3]>,
    output: &mut Vec<Words>,
) -> Result<Bounds, GltfGeometryError> {
    let mut bounds = empty_bounds();
    for point in positions {
        include(&mut bounds, point)?;
        let [x, y, z] = point.map(f32::to_bits);
        output.push([x, y, z, 0]);
    }
    Ok(bounds)
}

impl MeshDeform {
    pub fn pose_bytes(&self) -> usize {
        (1 + self.targets.len() + 4 * self.joints.max(1)) * size_of::<Words>()
    }

    pub fn vertex_count(&self) -> usize {
        self.vertex_count
    }

    pub fn frame(
        &self,
        pose: &Pose,
        worlds: &BTreeMap<usize, Matrix>,
        palettes: &BTreeMap<usize, Vec<Matrix>>,
    ) -> Result<(Vec<Words>, Bounds), GltfGeometryError> {
        let weights = pose.weights(self.node).or(self.default_weights.as_deref());
        if weights.is_some_and(|weights| weights.len() != self.targets.len()) {
            return Err(Format);
        }
        let matrix = worlds.get(&self.node).ok_or(Format)?;
        let palette = if self.joints == 0 {
            std::slice::from_ref(matrix)
        } else {
            palettes.get(&self.node).ok_or(Format)?.as_slice()
        };
        if palette.len() != self.joints.max(1) {
            return Err(Format);
        }
        let mut words = Vec::with_capacity(self.pose_bytes() / size_of::<Words>());
        words.push([
            self.vertex_count as u32,
            self.targets.len() as u32,
            self.joints as u32,
            0,
        ]);
        let mut local = self.bounds;
        for (index, bounds) in self.targets.iter().enumerate() {
            let weight = weights.map_or(0., |weights| weights[index]);
            if !weight.is_finite() {
                return Err(Format);
            }
            words.push([weight.to_bits(), 0, 0, 0]);
            let source = if weight < 0. {
                [bounds[1], bounds[0]]
            } else {
                *bounds
            };
            for side in 0..2 {
                for axis in 0..3 {
                    local[side][axis] = weight.mul_add(source[side][axis], local[side][axis]);
                }
            }
        }
        let mut bounds = empty_bounds();
        // A nonnegative normalized blend lies inside the union of the joint boxes.
        for &matrix in palette {
            words.extend(matrix.map(|column| column.map(f32::to_bits)));
            for corner in 0..8 {
                let local = [0, 1, 2].map(|axis| local[(corner >> axis) & 1][axis]);
                include(&mut bounds, skin::transform_position(matrix, local))?;
            }
        }
        Ok((words, bounds))
    }
}

fn empty_bounds() -> Bounds {
    [[f32::INFINITY; 3], [f32::NEG_INFINITY; 3]]
}

fn include(bounds: &mut Bounds, point: [f32; 3]) -> Result<(), GltfGeometryError> {
    for (axis, value) in point.into_iter().enumerate() {
        if !value.is_finite() {
            return Err(Format);
        }
        bounds[0][axis] = bounds[0][axis].min(value);
        bounds[1][axis] = bounds[1][axis].max(value);
    }
    Ok(())
}
