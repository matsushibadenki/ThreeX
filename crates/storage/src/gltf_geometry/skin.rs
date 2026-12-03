use super::{GltfGeometryError, accessor_fits};
use gltf::{
    Semantic,
    accessor::{DataType, Dimensions, Iter},
};
use std::collections::{BTreeMap, BTreeSet};
use threex_core::{identity, multiply};

type Matrix = [[f32; 4]; 4];
const MAX_JOINTS: usize = 256;
const MAX_INFLUENCE_SETS: u32 = 8;

pub(super) fn palette(
    skin: gltf::Skin<'_>,
    buffers: &[&[u8]],
    worlds: &BTreeMap<usize, Matrix>,
) -> Result<Vec<Matrix>, GltfGeometryError> {
    use GltfGeometryError::{Format, Limit};
    let joints = skin.joints();
    let count = joints.len();
    if count == 0 {
        return Err(Format);
    }
    if count > MAX_JOINTS {
        return Err(Limit);
    }
    let inverse = skin
        .inverse_bind_matrices()
        .map(|accessor| {
            if accessor.data_type() != DataType::F32
                || accessor.dimensions() != Dimensions::Mat4
                || accessor.count() < count
                || !accessor_fits(&accessor, buffers)
            {
                return Err(Format);
            }
            Iter::<Matrix>::new(accessor, |buffer| buffers.get(buffer.index()).copied())
                .ok_or(Format)
        })
        .transpose()?;

    let mut seen = BTreeSet::new();
    let mut inverse = inverse.into_iter().flatten();
    let has_inverse = skin.inverse_bind_matrices().is_some();
    joints
        .map(|node| {
            if !seen.insert(node.index()) {
                return Err(Format);
            }
            let world = worlds.get(&node.index()).copied().ok_or(Format)?;
            let bind = if has_inverse {
                inverse.next().ok_or(Format)?
            } else {
                identity()
            };
            if bind.map(|column| column[3]) != [0., 0., 0., 1.] {
                return Err(Format);
            }
            let matrix = multiply(world, bind);
            if matrix.iter().flatten().any(|value| !value.is_finite()) {
                return Err(Format);
            }
            Ok(matrix)
        })
        .collect()
}

pub(super) fn apply(
    primitive: &gltf::Primitive<'_>,
    buffers: &[&[u8]],
    palette: &[Matrix],
    vertices: &mut [[f32; 3]],
) -> Result<(), GltfGeometryError> {
    visit_influences(
        primitive,
        buffers,
        palette.len(),
        vertices.len(),
        |index, influences| {
            let vertex = &mut vertices[index];
            let mut blended = [0.; 3];
            let mut total = 0.;
            for &(joint, weight) in influences {
                let position = transform_position(palette[joint], *vertex);
                for axis in 0..3 {
                    blended[axis] += f64::from(position[axis]) * f64::from(weight);
                }
                total += f64::from(weight);
            }
            *vertex = blended.map(|value| (value / total) as f32);
        },
    )
}

pub(super) fn visit_influences(
    primitive: &gltf::Primitive<'_>,
    buffers: &[&[u8]],
    joint_count: usize,
    vertex_count: usize,
    mut visit: impl FnMut(usize, &[(usize, f32)]),
) -> Result<(), GltfGeometryError> {
    use GltfGeometryError::{Format, Limit};
    let mut set_count = 0;
    for (semantic, _) in primitive.attributes() {
        if let Semantic::Joints(set) | Semantic::Weights(set) = semantic {
            if set >= MAX_INFLUENCE_SETS {
                return Err(Limit);
            }
            set_count = set_count.max(set + 1);
        }
    }
    if set_count == 0 {
        return Err(Format);
    }
    let reader = primitive.reader(|buffer| buffers.get(buffer.index()).copied());
    let mut influences = Vec::with_capacity(set_count as usize);
    for set in 0..set_count {
        let joints = primitive.get(&Semantic::Joints(set)).ok_or(Format)?;
        let weights = primitive.get(&Semantic::Weights(set)).ok_or(Format)?;
        if !matches!(joints.data_type(), DataType::U8 | DataType::U16)
            || joints.normalized()
            || !matches!(
                (weights.data_type(), weights.normalized()),
                (DataType::F32, false) | (DataType::U8 | DataType::U16, true)
            )
            || [&joints, &weights].into_iter().any(|accessor| {
                accessor.dimensions() != Dimensions::Vec4
                    || accessor.count() != vertex_count
                    || !accessor_fits(accessor, buffers)
            })
        {
            return Err(Format);
        }
        influences.push((
            reader.read_joints(set).ok_or(Format)?.into_u16(),
            reader.read_weights(set).ok_or(Format)?.into_f32(),
        ));
    }
    let mut active = Vec::with_capacity(set_count as usize * 4);
    for index in 0..vertex_count {
        active.clear();
        let mut seen = [0u64; MAX_JOINTS / 64];
        for (joints, weights) in &mut influences {
            for (joint, weight) in joints
                .next()
                .ok_or(Format)?
                .into_iter()
                .zip(weights.next().ok_or(Format)?)
            {
                let joint = usize::from(joint);
                if joint >= joint_count || !(0. ..=1.).contains(&weight) {
                    return Err(Format);
                }
                if weight == 0. {
                    continue;
                }
                let bit = 1u64 << (joint % 64);
                if seen[joint / 64] & bit != 0 {
                    return Err(Format);
                }
                seen[joint / 64] |= bit;
                active.push((joint, weight));
            }
        }
        if active.is_empty() {
            return Err(Format);
        }
        visit(index, &active);
    }
    if influences
        .iter_mut()
        .any(|(joints, weights)| joints.next().is_some() || weights.next().is_some())
    {
        return Err(Format);
    }
    Ok(())
}

pub(super) fn transform_position(matrix: Matrix, point: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|row| {
        matrix[0][row] * point[0]
            + matrix[1][row] * point[1]
            + matrix[2][row] * point[2]
            + matrix[3][row]
    })
}
