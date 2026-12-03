use super::{
    GltfGeometryBudget, GltfGeometryError, animation::sample, base_color_scene,
    images::decode_pages, ktx2, meshopt, read_uv, read_vectors, scene_nodes, solid_material,
    visit_geometry,
};
use super::{deform, skin};
use std::{cell::RefCell, collections::BTreeMap, sync::Arc, time::Instant};
use threex_core::texture_mips::{TextureMaterial, TextureScene};
use threex_renderer::{
    Renderer,
    native::{AcquireFailure, WgpuSurface},
    textured_scene::{PbrAlpha, PbrEnvironment},
};

struct PlaybackMaterial {
    factors: [f32; 2],
    alpha: PbrAlpha,
    opacity: f32,
    map: Option<Arc<TextureMaterial>>,
    normal: Option<(Arc<TextureMaterial>, f32)>,
    uv: Vec<[f32; 4]>,
}

type MeshPose = (usize, [[f32; 4]; 4]);

/// A looping preview, owned by the native surface. Playback is transient.
pub struct GltfAnimationPlayback {
    gltf: gltf::Gltf,
    sources: Vec<Vec<u8>>,
    budget: GltfGeometryBudget,
    clip: usize,
    duration: f32,
    environment: Option<PbrEnvironment>,
    scene: TextureScene,
    rigid: Option<Vec<MeshPose>>,
    deformations: Vec<deform::MeshDeform>,
    pbr: Vec<PlaybackMaterial>,
    texture_pages: BTreeMap<[u8; 32], Arc<[u8]>>,
}

impl GltfAnimationPlayback {
    pub fn from_glb(
        bytes: &[u8],
        clip: usize,
        budget: GltfGeometryBudget,
    ) -> Result<Self, GltfGeometryError> {
        Self::prepare_glb(bytes, None, clip, budget)
    }

    /// GLB playback with external image bytes keyed by their original URI.
    pub fn from_glb_with_images(
        bytes: &[u8],
        images: &BTreeMap<&str, &[u8]>,
        clip: usize,
        budget: GltfGeometryBudget,
    ) -> Result<Self, GltfGeometryError> {
        Self::prepare_glb(bytes, Some(images), clip, image_budget(budget, images)?)
    }

    fn prepare_glb(
        bytes: &[u8],
        images: Option<&BTreeMap<&str, &[u8]>>,
        clip: usize,
        budget: GltfGeometryBudget,
    ) -> Result<Self, GltfGeometryError> {
        if bytes.len() > budget.file_bytes {
            return Err(GltfGeometryError::Limit);
        }
        let declared_length = bytes.get(8..12).ok_or(GltfGeometryError::Format)?;
        if u32::from_le_bytes(declared_length.try_into().unwrap()) < 12 {
            return Err(GltfGeometryError::Format);
        }
        let glb = gltf::binary::Glb::from_slice(bytes).map_err(|_| GltfGeometryError::Format)?;
        let bin = glb.bin.as_deref().ok_or(GltfGeometryError::Format)?;
        let empty = BTreeMap::new();
        let (gltf, sources) = meshopt::prepare(
            &glb.json,
            Vec::new(),
            Some(bin),
            images.unwrap_or(&empty),
            budget,
        )?;
        Self::prepare(gltf, sources, images, clip, budget)
    }

    /// External buffers are supplied in document order; URI resolution belongs to the caller.
    /// Use an empty vector for an omitted Meshopt fallback buffer.
    pub fn from_gltf(
        json: &[u8],
        sources: Vec<Vec<u8>>,
        clip: usize,
        budget: GltfGeometryBudget,
    ) -> Result<Self, GltfGeometryError> {
        let (gltf, sources) = meshopt::prepare(json, sources, None, &BTreeMap::new(), budget)?;
        Self::prepare(gltf, sources, None, clip, budget)
    }

    /// JSON glTF playback with image bytes keyed by their original URI.
    pub fn from_gltf_with_images(
        json: &[u8],
        sources: Vec<Vec<u8>>,
        images: &BTreeMap<&str, &[u8]>,
        clip: usize,
        budget: GltfGeometryBudget,
    ) -> Result<Self, GltfGeometryError> {
        let budget = image_budget(budget, images)?;
        let (gltf, sources) = meshopt::prepare(json, sources, None, images, budget)?;
        Self::prepare(gltf, sources, Some(images), clip, budget)
    }

    fn prepare(
        gltf: gltf::Gltf,
        sources: Vec<Vec<u8>>,
        images: Option<&BTreeMap<&str, &[u8]>>,
        clip: usize,
        budget: GltfGeometryBudget,
    ) -> Result<Self, GltfGeometryError> {
        let mut playback = Self {
            gltf,
            sources,
            budget,
            clip,
            duration: 0.,
            environment: None,
            scene: Default::default(),
            rigid: None,
            deformations: Vec::new(),
            pbr: Vec::new(),
            texture_pages: BTreeMap::new(),
        };
        let buffers = playback.buffers();
        let (pose, duration) = playback.pose(0., &buffers)?;
        let empty = BTreeMap::new();
        let provided = images.unwrap_or(&empty);
        let decoded = RefCell::new((64usize << 20, BTreeMap::new(), BTreeMap::new()));
        let resolve =
            |texture: gltf::Texture<'_>, factor: Option<[f32; 4]>, preserve_alpha: bool| {
                let source = texture.source();
                let key = (
                    source.index(),
                    preserve_alpha,
                    factor.map(|[r, g, b, _]| [r, g, b].map(f32::to_bits)),
                );
                let mut decoded = decoded.borrow_mut();
                let (remaining, pages_by_source, cache) = &mut *decoded;
                if let Some(material) = cache.get(&key) {
                    return Ok(Arc::clone(material));
                }
                let (material, pages) = decode_pages(
                    source,
                    &buffers,
                    provided,
                    factor,
                    preserve_alpha,
                    remaining,
                )?;
                if material.layout.count() > 1 {
                    pages_by_source
                        .entry(material.source)
                        .or_insert_with(|| Arc::from(pages));
                }
                let material = Arc::new(material);
                cache.insert(key, material.clone());
                Ok(material)
            };
        let skip_external = |texture: &gltf::Texture<'_>| {
            images.is_none()
                && texture.extension_value(ktx2::EXTENSION).is_none()
                && matches!(texture.source().source(), gltf::image::Source::Uri { .. })
        };
        let mut pbr = Vec::new();
        let mut scene = base_color_scene(
            &playback.gltf,
            &buffers,
            budget,
            Some(&pose),
            |texture, factor, transparent| {
                if skip_external(&texture) {
                    solid_material(factor)
                } else {
                    resolve(texture, Some(factor), transparent)
                }
            },
            |primitive, count| {
                let material = primitive.material();
                let properties = material.pbr_metallic_roughness();
                let alpha = match material.alpha_mode() {
                    gltf::material::AlphaMode::Opaque => PbrAlpha::Opaque,
                    gltf::material::AlphaMode::Mask => PbrAlpha::Mask {
                        cutoff: material.alpha_cutoff().unwrap_or(0.5),
                    },
                    gltf::material::AlphaMode::Blend => PbrAlpha::Blend,
                };
                let opacity = properties.base_color_factor()[3];
                let factors = [properties.metallic_factor(), properties.roughness_factor()];
                if factors.iter().any(|value| !(0. ..=1.).contains(value)) {
                    return Err(GltfGeometryError::Format);
                }
                let info = properties
                    .metallic_roughness_texture()
                    .filter(|info| !skip_external(&info.texture()));
                let (map, uv) = if let Some(info) = info {
                    (
                        Some(resolve(info.texture(), None, false)?),
                        read_uv(
                            primitive,
                            &buffers,
                            info.tex_coord(),
                            info.extension_value("KHR_texture_transform"),
                            count,
                        )?,
                    )
                } else {
                    (None, vec![[0.; 2]; count])
                };
                let normal = material
                    .normal_texture()
                    .filter(|info| !skip_external(&info.texture()));
                let (normal, normal_uv) = if let Some(info) = normal {
                    let scale = info.scale();
                    if !scale.is_finite() {
                        return Err(GltfGeometryError::Format);
                    }
                    (
                        Some((resolve(info.texture(), None, false)?, scale)),
                        read_uv(
                            primitive,
                            &buffers,
                            info.tex_coord(),
                            info.extension_value("KHR_texture_transform"),
                            count,
                        )?,
                    )
                } else {
                    (None, vec![[0.; 2]; count])
                };
                let uv = uv
                    .into_iter()
                    .zip(normal_uv)
                    .map(|([u, v], [nu, nv])| [u, v, nu, nv])
                    .collect();
                pbr.push(PlaybackMaterial {
                    factors,
                    alpha,
                    opacity,
                    map,
                    normal,
                    uv,
                });
                Ok(())
            },
        )?;
        let (_, texture_pages, _) = decoded.into_inner();
        let rigid = if duration > 0. {
            prepare_rigid_scene(&mut scene, &playback.gltf, &buffers, budget, &pose)?
        } else {
            None
        };
        if duration > 0. && rigid.is_none() {
            playback.deformations = match deform::prepare(&playback.gltf, &buffers, budget, &pose) {
                Ok(deformations) => deformations,
                Err(GltfGeometryError::Limit) => Vec::new(),
                Err(error) => return Err(error),
            };
        }
        playback.rigid = rigid;
        playback.scene = scene;
        playback.pbr = pbr;
        playback.duration = duration;
        playback.texture_pages = texture_pages;
        Ok(playback)
    }

    fn buffers(&self) -> Vec<&[u8]> {
        self.sources.iter().map(Vec::as_slice).collect()
    }

    fn pose(
        &self,
        time: f32,
        buffers: &[&[u8]],
    ) -> Result<(super::animation::Pose, f32), GltfGeometryError> {
        let animation = self
            .gltf
            .animations()
            .nth(self.clip)
            .ok_or(GltfGeometryError::Format)?;
        sample(animation, buffers, time, self.budget.node_visits)
    }

    /// Generate a lighting environment from a Radiance RGBE panorama.
    pub fn with_hdr_environment(
        self,
        bytes: &[u8],
        options: super::HdrEnvironmentOptions,
    ) -> Result<Self, super::HdrEnvironmentError> {
        super::generate_hdr_environment(bytes, options)
            .map(|environment| self.with_environment(environment))
    }

    /// Supply the prefiltered lighting environment for the native preview.
    pub fn with_environment(mut self, environment: PbrEnvironment) -> Self {
        self.environment = Some(environment);
        self
    }

    /// Install a base-color preview. Materials, UVs and GPU buffers survive each pose update.
    pub fn attach(mut self, surface: &mut WgpuSurface) -> Result<bool, GltfGeometryError> {
        let scene = std::mem::take(&mut self.scene);
        let pbr = std::mem::take(&mut self.pbr);
        let texture_pages = std::mem::take(&mut self.texture_pages);
        let renderer = surface.renderer_mut();
        let (device, queue) = (renderer.device.clone(), renderer.queue.clone());
        let limits = device.limits();
        let binding_limit =
            u64::from(limits.max_storage_buffer_binding_size).min(limits.max_buffer_size);
        let gpu_deformation = !self.deformations.is_empty()
            && self.deformations.len() == scene.meshes.len()
            && limits.max_storage_buffers_per_shader_stage >= 3
            && self.deformations.iter().all(|mesh| {
                let vertices = mesh.vertex_count();
                (vertices as u32).div_ceil(64) <= limits.max_compute_workgroups_per_dimension
                    && [mesh.pose_bytes(), mesh.geometry.len() * 16, vertices * 20]
                        .into_iter()
                        .all(|bytes| bytes as u64 <= binding_limit)
            });
        let mut deformations = std::mem::take(&mut self.deformations);
        if !gpu_deformation {
            deformations.clear();
        }
        let mut deformed = Vec::new();
        let layer = renderer.textured_scene();
        if let Some(environment) = self.environment.take() {
            layer
                .set_pbr_environment(&device, &queue, Some(&environment))
                .map_err(|error| match error {
                    threex_core::texture_mips::MipError::Budget => GltfGeometryError::Limit,
                    _ => GltfGeometryError::Format,
                })?;
        }
        let mut materials = Vec::with_capacity(scene.materials.len());
        let mut registered = BTreeMap::new();
        let mut meshes = Vec::with_capacity(scene.meshes.len());
        let mut transformed = Vec::new();
        let mut register = |layer: &mut threex_renderer::textured_scene::TexturedScene,
                            material: &Arc<TextureMaterial>| {
            let key = Arc::as_ptr(material);
            if let Some(&id) = registered.get(&key) {
                return Ok(id);
            }
            let id = if let Some(pages) = texture_pages
                .get(&material.source)
                .filter(|_| material.layout.count() > 1)
            {
                layer.register_local(&device, &queue, material.layout.clone(), pages.clone())
            } else {
                layer.register(&device, &queue, material.layout.clone(), &material.coarse)
            }
            .map_err(|error| match error {
                threex_core::texture_mips::MipError::Budget => GltfGeometryError::Limit,
                _ => GltfGeometryError::Format,
            })?;
            registered.insert(key, id);
            Ok(id)
        };
        let result = (|| {
            for material in &scene.materials {
                materials.push(register(layer, material)?);
            }
            for (index, (mesh, pbr)) in scene.meshes.into_iter().zip(&pbr).enumerate() {
                let map = pbr
                    .map
                    .as_ref()
                    .map(|material| register(layer, material))
                    .transpose()?;
                let normal = pbr
                    .normal
                    .as_ref()
                    .map(|(material, scale)| register(layer, material).map(|id| (id, *scale)))
                    .transpose()?;
                let id = layer
                    .add_mesh(
                        &device,
                        materials[mesh.material],
                        &mesh.vertices,
                        &mesh.indices,
                    )
                    .map_err(|_| GltfGeometryError::Limit)?;
                layer
                    .set_mesh_pbr(
                        &device,
                        id,
                        pbr.factors,
                        pbr.alpha,
                        pbr.opacity,
                        map,
                        normal,
                        &pbr.uv,
                    )
                    .map_err(|_| GltfGeometryError::Format)?;
                if let Some(rigid) = &self.rigid {
                    let (node, matrix) = rigid[index];
                    layer
                        .enable_mesh_transform(&device, id)
                        .and_then(|()| layer.update_mesh_transform(&queue, id, matrix))
                        .map_err(|_| GltfGeometryError::Format)?;
                    transformed.push((node, id));
                } else if gpu_deformation {
                    let deformation = &mut deformations[index];
                    let parameters = vec![[0; 4]; deformation.pose_bytes() / 16];
                    layer
                        .enable_mesh_deformation(&device, id, &deformation.geometry, &parameters)
                        .map_err(|_| GltfGeometryError::Limit)?;
                    deformation.geometry = Vec::new();
                    deformed.push(id);
                } else {
                    meshes.push((id, mesh.vertices.to_vec(), mesh.indices.to_vec()));
                }
            }
            Ok(())
        })();
        if let Err(error) = result {
            for id in registered.into_values() {
                layer.remove_material(id);
            }
            return Err(error);
        }
        if self.duration == 0. {
            return Ok(false);
        }

        let mut started: Option<Instant> = None;
        surface.set_frame_update(move |renderer: &mut Renderer, now| {
            let elapsed = now
                .saturating_duration_since(*started.get_or_insert(now))
                .as_secs_f64();
            let time = elapsed.rem_euclid(f64::from(self.duration)) as f32;
            let buffers = self.buffers();
            let (pose, _) = self
                .pose(time, &buffers)
                .map_err(|_| AcquireFailure::Other)?;
            let queue = renderer.queue.clone();
            let device = renderer.device.clone();
            let layer = renderer.textured_scene();
            if gpu_deformation {
                let nodes = scene_nodes(&self.gltf, self.budget.node_visits, Some(&pose))
                    .map_err(|_| AcquireFailure::Other)?;
                let worlds: BTreeMap<_, _> = nodes
                    .iter()
                    .map(|(node, matrix)| (node.index(), *matrix))
                    .collect();
                let mut palettes = BTreeMap::new();
                for (node, _) in nodes {
                    if let Some(skin) = node.skin().filter(|_| node.mesh().is_some()) {
                        palettes.insert(
                            node.index(),
                            skin::palette(skin, &buffers, &worlds)
                                .map_err(|_| AcquireFailure::Other)?,
                        );
                    }
                }
                let frames = deformations
                    .iter()
                    .map(|mesh| mesh.frame(&pose, &worlds, &palettes))
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|_| AcquireFailure::Other)?;
                let mut encoder = device.create_command_encoder(&Default::default());
                let mut changed = false;
                for (&id, (parameters, bounds)) in deformed.iter().zip(frames) {
                    changed |= layer
                        .deform_mesh(&queue, &mut encoder, id, &parameters, bounds)
                        .map_err(|_| AcquireFailure::Other)?;
                }
                if changed {
                    queue.submit([encoder.finish()]);
                }
                return Ok(());
            }
            if !transformed.is_empty() {
                let nodes = scene_nodes(&self.gltf, self.budget.node_visits, Some(&pose))
                    .map_err(|_| AcquireFailure::Other)?;
                let worlds: BTreeMap<_, _> = nodes
                    .into_iter()
                    .map(|(node, matrix)| (node.index(), matrix))
                    .collect();
                for &(node, id) in &transformed {
                    let matrix = *worlds.get(&node).ok_or(AcquireFailure::Other)?;
                    layer
                        .update_mesh_transform(&queue, id, matrix)
                        .map_err(|_| AcquireFailure::Other)?;
                }
                return Ok(());
            }
            let mut current = meshes.iter_mut();
            visit_geometry(
                &self.gltf,
                &buffers,
                self.budget,
                Some(&pose),
                |_, positions, triangles| {
                    let (id, vertices, indices) =
                        current.next().ok_or(GltfGeometryError::Format)?;
                    if vertices.len() != positions.len() {
                        return Err(GltfGeometryError::Format);
                    }
                    for (vertex, position) in vertices.iter_mut().zip(positions) {
                        vertex.position = position;
                    }
                    let next = triangles.into_iter().flatten();
                    if indices.iter().copied().eq(next.clone()) {
                        layer.update_mesh(&queue, *id, vertices, None)
                    } else {
                        indices.clear();
                        indices.extend(next);
                        layer.update_mesh(&queue, *id, vertices, Some(indices))
                    }
                    .map_err(|_| GltfGeometryError::Format)
                },
            )
            .map_err(|_| AcquireFailure::Other)?;
            if current.next().is_some() {
                return Err(AcquireFailure::Other);
            }
            Ok(())
        });
        Ok(true)
    }
}

fn prepare_rigid_scene(
    scene: &mut TextureScene,
    gltf: &gltf::Gltf,
    buffers: &[&[u8]],
    budget: GltfGeometryBudget,
    pose: &super::animation::Pose,
) -> Result<Option<Vec<MeshPose>>, GltfGeometryError> {
    use GltfGeometryError::Format;
    let nodes = scene_nodes(gltf, budget.node_visits, Some(pose))?;
    if nodes.iter().any(|(node, _)| {
        node.skin().is_some()
            || node.mesh().is_some_and(|mesh| {
                mesh.primitives()
                    .any(|primitive| primitive.morph_targets().next().is_some())
            })
    }) {
        return Ok(None);
    }

    let mut meshes = scene.meshes.iter_mut();
    let mut transforms = Vec::new();
    for (node, matrix) in nodes {
        let Some(mesh) = node.mesh() else { continue };
        for primitive in mesh.primitives() {
            let accessor = primitive.get(&gltf::Semantic::Positions).ok_or(Format)?;
            let positions = read_vectors(accessor, buffers)?;
            let textured = Arc::make_mut(meshes.next().ok_or(Format)?);
            if positions.len() != textured.vertices.len() {
                return Err(Format);
            }
            for (vertex, position) in Arc::make_mut(&mut textured.vertices)
                .iter_mut()
                .zip(positions)
            {
                vertex.position = position;
            }
            transforms.push((node.index(), matrix));
        }
    }
    if meshes.next().is_some() {
        return Err(Format);
    }
    Ok(Some(transforms))
}

fn image_budget(
    mut budget: GltfGeometryBudget,
    images: &BTreeMap<&str, &[u8]>,
) -> Result<GltfGeometryBudget, GltfGeometryError> {
    budget.file_bytes = images
        .values()
        .try_fold(budget.file_bytes, |left, image| {
            left.checked_sub(image.len())
        })
        .ok_or(GltfGeometryError::Limit)?;
    Ok(budget)
}
