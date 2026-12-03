use super::{
    GltfGeometryBudget, GltfGeometryError, accessor_fits, embedded_buffer, import_geometry,
    parse_external_gltf, parse_glb,
};
use crate::hierarchy_builder::BuildInput;
use gltf::{
    accessor::{DataType, Dimensions},
    animation::{Interpolation, Property, util::ReadOutputs},
    scene::Transform,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use threex_core::{AssetId, AssetRef};

const MAX_ANIMATION_KEYS: usize = 262_144;

/// Bake a single time sample of a GLB node animation into hierarchy input.
/// Times outside a channel's range use its nearest endpoint.
pub fn import_glb_animated_geometry(
    bytes: &[u8],
    id: AssetId,
    revision: u64,
    clip: usize,
    time_seconds: f32,
    budget: GltfGeometryBudget,
) -> Result<BuildInput, GltfGeometryError> {
    let mut hash = sample_hash(b"ThreeX GLB animation sample v1", clip, time_seconds)?;
    let gltf = parse_glb(bytes, budget)?;
    let buffers = [embedded_buffer(&gltf)?];
    hash.update(bytes);
    let reference =
        AssetRef::new(id, revision, hash.finalize().into()).ok_or(GltfGeometryError::Format)?;
    bake_sample(&gltf, &buffers, reference, clip, time_seconds, budget)
}

/// Bake a JSON glTF animation sample using buffers in document order.
/// URI resolution and I/O remain the caller's responsibility.
pub fn import_gltf_animated_geometry(
    json: &[u8],
    sources: &[&[u8]],
    id: AssetId,
    revision: u64,
    clip: usize,
    time_seconds: f32,
    budget: GltfGeometryBudget,
) -> Result<BuildInput, GltfGeometryError> {
    let mut hash = sample_hash(b"ThreeX glTF animation sample v1", clip, time_seconds)?;
    let (gltf, buffers) = parse_external_gltf(json, sources, budget)?;
    for bytes in std::iter::once(json).chain(buffers.iter().copied()) {
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    }
    let reference =
        AssetRef::new(id, revision, hash.finalize().into()).ok_or(GltfGeometryError::Format)?;
    bake_sample(&gltf, &buffers, reference, clip, time_seconds, budget)
}

fn sample_hash(domain: &[u8], clip: usize, time_seconds: f32) -> Result<Sha256, GltfGeometryError> {
    if !time_seconds.is_finite() {
        return Err(GltfGeometryError::Format);
    }
    let mut hash = Sha256::new();
    hash.update(domain);
    hash.update((clip as u64).to_le_bytes());
    hash.update(time_seconds.to_le_bytes());
    Ok(hash)
}

fn bake_sample(
    gltf: &gltf::Gltf,
    buffers: &[&[u8]],
    reference: AssetRef,
    clip: usize,
    time_seconds: f32,
    budget: GltfGeometryBudget,
) -> Result<BuildInput, GltfGeometryError> {
    use GltfGeometryError::{Format, Unsupported};
    if gltf.extensions_required().next().is_some() {
        return Err(Unsupported);
    }
    let animation = gltf.animations().nth(clip).ok_or(Format)?;
    let (pose, _) = sample(animation, buffers, time_seconds, budget.node_visits)?;
    import_geometry(gltf, buffers, reference, budget, Some(&pose))
}

#[derive(Default)]
struct Channels {
    translation: Option<[f32; 3]>,
    rotation: Option<[f32; 4]>,
    scale: Option<[f32; 3]>,
    weights: Option<Vec<f32>>,
}

#[derive(Default)]
pub(super) struct Pose(BTreeMap<usize, Channels>);

impl Pose {
    pub fn weights(&self, node: usize) -> Option<&[f32]> {
        self.0.get(&node)?.weights.as_deref()
    }

    pub fn transform(&self, node: &gltf::Node<'_>) -> Result<[[f32; 4]; 4], GltfGeometryError> {
        let transform = node.transform();
        let Some(channels) = self.0.get(&node.index()) else {
            return Ok(transform.matrix());
        };
        let Transform::Decomposed {
            translation,
            rotation,
            scale,
        } = transform
        else {
            return Err(GltfGeometryError::Unsupported);
        };
        Ok(Transform::Decomposed {
            translation: channels.translation.unwrap_or(translation),
            rotation: channels.rotation.unwrap_or(rotation),
            scale: channels.scale.unwrap_or(scale),
        }
        .matrix())
    }
}

pub(super) fn sample(
    animation: gltf::Animation<'_>,
    buffers: &[&[u8]],
    time: f32,
    node_limit: usize,
) -> Result<(Pose, f32), GltfGeometryError> {
    use GltfGeometryError::{Format, Limit, Unsupported};
    let mut remaining = MAX_ANIMATION_KEYS;
    let mut pose = Pose::default();
    let mut duration = 0f32;
    for channel in animation.channels() {
        let target = channel.target();
        let node = target.node();
        if matches!(node.transform(), Transform::Matrix { .. }) {
            return Err(Unsupported);
        }
        let (dimensions, components) = match target.property() {
            Property::Translation | Property::Scale => (Dimensions::Vec3, 1),
            Property::Rotation => (Dimensions::Vec4, 1),
            Property::MorphTargetWeights => {
                let mesh = node.mesh().ok_or(Format)?;
                let count = super::morph_target_count(&mesh)?;
                if count == 0 {
                    return Err(Format);
                }
                (Dimensions::Scalar, count)
            }
        };
        let sampler = channel.sampler();
        let interpolation = sampler.interpolation();
        let input = sampler.input();
        let output = sampler.output();
        if target.property() != Property::MorphTargetWeights
            && (input.sparse().is_some() || output.sparse().is_some())
        {
            return Err(Unsupported);
        }
        let cubic = interpolation == Interpolation::CubicSpline;
        let stride = if cubic { 3 } else { 1 };
        let output_type = (output.data_type(), output.normalized());
        let valid_output_type = output_type == (DataType::F32, false)
            || matches!(
                target.property(),
                Property::Rotation | Property::MorphTargetWeights
            ) && matches!(
                output_type,
                (
                    DataType::I8 | DataType::U8 | DataType::I16 | DataType::U16,
                    true
                )
            );
        if input.data_type() != DataType::F32
            || input.dimensions() != Dimensions::Scalar
            || !valid_output_type
            || output.dimensions() != dimensions
            || input.count() == 0
            || (cubic && input.count() < 2)
            || input.count().checked_mul(stride * components) != Some(output.count())
            || !accessor_fits(&input, buffers)
            || !accessor_fits(&output, buffers)
        {
            return Err(Format);
        }
        remaining = remaining.checked_sub(output.count()).ok_or(Limit)?;
        if pose.0.len() >= node_limit && !pose.0.contains_key(&node.index()) {
            return Err(Limit);
        }
        let reader = channel.reader(|buffer| buffers.get(buffer.index()).copied());
        let keys: Vec<_> = reader.read_inputs().ok_or(Format)?.collect();
        if keys.len() != input.count()
            || keys.iter().any(|key| !key.is_finite() || *key < 0.)
            || keys.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(Format);
        }
        duration = duration.max(*keys.last().ok_or(Format)?);
        let upper = keys.partition_point(|key| *key <= time);
        let left = upper.saturating_sub(1);
        let right = if interpolation == Interpolation::Step {
            left
        } else {
            upper.min(keys.len() - 1)
        };
        let t = if left == right {
            0.
        } else {
            ((time - keys[left]) / (keys[right] - keys[left])).clamp(0., 1.)
        };
        let indices = if cubic {
            [3 * left + 1, 3 * right + 1, 3 * left + 2, 3 * right]
        } else {
            [left, right, left, right]
        };
        let duration = keys[right] - keys[left];
        let interpolate = |samples| {
            if cubic {
                hermite(samples, t, duration)
            } else {
                let [a, b, _, _] = samples;
                Ok(lerp(a, b, t))
            }
        };
        let fields = pose.0.entry(node.index()).or_default();
        match reader.read_outputs().ok_or(Format)? {
            ReadOutputs::Translations(values) => {
                let value = interpolate(samples(values, output.count(), indices)?)?;
                if fields.translation.replace(value).is_some() {
                    return Err(Format);
                }
            }
            ReadOutputs::Scales(values) => {
                let value = interpolate(samples(values, output.count(), indices)?)?;
                if fields.scale.replace(value).is_some() {
                    return Err(Format);
                }
            }
            ReadOutputs::Rotations(values) => {
                let samples = samples(values.into_f32(), output.count(), indices)?;
                let rotation = if cubic {
                    normalize(hermite(samples, t, duration)?)?
                } else {
                    let [a, b, _, _] = samples;
                    slerp(a, b, t)?
                };
                if fields.rotation.replace(rotation).is_some() {
                    return Err(Format);
                }
            }
            ReadOutputs::MorphTargetWeights(values) => {
                let values: Vec<_> = values.into_f32().collect();
                if fields.weights.is_some()
                    || values.len() != output.count()
                    || values.iter().any(|weight| !weight.is_finite())
                {
                    return Err(Format);
                }
                let mut weights = Vec::with_capacity(components);
                for component in 0..components {
                    let points = indices.map(|index| [values[index * components + component]]);
                    let [weight] = if cubic {
                        hermite(points, t, duration)?
                    } else {
                        lerp(points[0], points[1], t)
                    };
                    weights.push(weight);
                }
                fields.weights = Some(weights);
            }
        }
    }
    Ok((pose, duration))
}

fn samples<const N: usize>(
    values: impl Iterator<Item = [f32; N]>,
    count: usize,
    indices: [usize; 4],
) -> Result<[[f32; N]; 4], GltfGeometryError> {
    use GltfGeometryError::Format;
    let mut selected = [[0.; N]; 4];
    let mut seen = 0;
    for (index, value) in values.enumerate() {
        if value.iter().any(|component| !component.is_finite()) {
            return Err(Format);
        }
        for (slot, target) in selected.iter_mut().zip(indices) {
            if index == target {
                *slot = value;
            }
        }
        seen += 1;
    }
    if seen != count || indices.iter().any(|index| *index >= seen) {
        return Err(Format);
    }
    Ok(selected)
}

fn hermite<const N: usize>(
    [start, end, outgoing, incoming]: [[f32; N]; 4],
    t: f32,
    duration: f32,
) -> Result<[f32; N], GltfGeometryError> {
    let (t, duration) = (f64::from(t), f64::from(duration));
    let t2 = t * t;
    let t3 = t2 * t;
    let value = std::array::from_fn(|axis| {
        ((2. * t3 - 3. * t2 + 1.) * f64::from(start[axis])
            + (-2. * t3 + 3. * t2) * f64::from(end[axis])
            + (t3 - 2. * t2 + t) * duration * f64::from(outgoing[axis])
            + (t3 - t2) * duration * f64::from(incoming[axis])) as f32
    });
    if value.iter().any(|component| !component.is_finite()) {
        return Err(GltfGeometryError::Format);
    }
    Ok(value)
}

fn lerp<const N: usize>(a: [f32; N], b: [f32; N], t: f32) -> [f32; N] {
    std::array::from_fn(|axis| a[axis] * (1. - t) + b[axis] * t)
}

fn normalize(quaternion: [f32; 4]) -> Result<[f32; 4], GltfGeometryError> {
    let quaternion = quaternion.map(f64::from);
    let length = quaternion
        .iter()
        .map(|value| value * value)
        .sum::<f64>()
        .sqrt();
    if length == 0. || !length.is_finite() {
        return Err(GltfGeometryError::Format);
    }
    Ok(quaternion.map(|value| (value / length) as f32))
}

fn slerp(a: [f32; 4], b: [f32; 4], t: f32) -> Result<[f32; 4], GltfGeometryError> {
    let a = normalize(a)?;
    let mut b = normalize(b)?;
    let mut dot = a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>();
    if dot < 0. {
        b = b.map(|value| -value);
        dot = -dot;
    }
    if dot >= 0.9995 {
        return normalize(lerp(a, b, t));
    }
    let angle = dot.acos();
    let left = ((1. - t) * angle).sin() / angle.sin();
    let right = (t * angle).sin() / angle.sin();
    normalize(std::array::from_fn(|axis| a[axis] * left + b[axis] * right))
}
