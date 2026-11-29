//! Opaque, world-space scene meshes with explicitly authored UVs.
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Weak},
};
use threex_core::texture_mips::{MipError, MipLayout, TextureMaterial, TextureScene};
use wgpu::util::DeviceExt;

use crate::texture_mips::TextureMips;

pub use threex_core::texture_mips::TexturedVertex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MipRequest {
    pub texture: u64,
    pub level: usize,
    serial: u64,
}

struct Material {
    layout: MipLayout,
    mips: TextureMips,
    failed: u16,
    pending: Option<MipRequest>,
    desired: usize,
    bound_level: usize,
    bind: Option<wgpu::BindGroup>,
}

struct Mesh {
    material: u64,
    vertices: wgpu::Buffer,
    indices: wgpu::Buffer,
    count: u32,
    bounds: [[f32; 3]; 2],
    uv_span: f32,
}

pub struct TexturedScene {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    materials: BTreeMap<u64, Material>,
    meshes: BTreeMap<u64, Mesh>,
    next_id: u64,
    resident_limit: u64,
    read_limit: u64,
    requests: Vec<MipRequest>,
}

impl TexturedScene {
    pub(crate) fn new(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        camera: &wgpu::BindGroupLayout,
    ) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[camera, &layout],
            push_constant_ranges: &[],
        });
        let shader = device.create_shader_module(wgpu::include_wgsl!("textured_scene.wgsl"));
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("streamed texture material"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: 20,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x2],
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(format.into())],
            }),
            primitive: Default::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: true,
                depth_compare: wgpu::CompareFunction::Less,
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Self {
            pipeline,
            layout,
            sampler,
            materials: BTreeMap::new(),
            meshes: BTreeMap::new(),
            next_id: 0,
            resident_limit: 64 << 20,
            read_limit: 4 << 20,
            requests: Vec::new(),
        }
    }

    /// The resident cap counts logical RGBA8 bytes, including pinned fallback pages.
    /// A lower limit must still fit all registered fallbacks.
    pub fn set_budgets(&mut self, resident: u64, read_per_frame: u64) -> Result<(), MipError> {
        if resident
            < self
                .materials
                .values()
                .map(|m| m.layout.bytes(m.layout.count() - 1).unwrap())
                .sum()
        {
            return Err(MipError::Budget);
        }
        self.resident_limit = resident;
        self.read_limit = read_per_frame;
        self.trim(resident);
        Ok(())
    }

    pub fn register(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        layout: MipLayout,
        coarse: &[u8],
    ) -> Result<u64, MipError> {
        let base = layout.count() - 1;
        let length = layout.bytes(base).unwrap();
        let pinned: u64 = self
            .materials
            .values()
            .map(|m| m.layout.bytes(m.layout.count() - 1).unwrap())
            .sum();
        if length > self.resident_limit - pinned {
            return Err(MipError::Budget);
        }
        let mut mips = TextureMips::new(layout.clone(), self.resident_limit);
        mips.upload(device, queue, base, coarse)?;
        self.trim(self.resident_limit - length);
        let id = self.allocate_id();
        self.materials.insert(
            id,
            Material {
                layout,
                mips,
                failed: 0,
                pending: None,
                desired: base,
                bound_level: usize::MAX,
                bind: None,
            },
        );
        Ok(id)
    }

    fn allocate_id(&mut self) -> u64 {
        self.next_id = self
            .next_id
            .checked_add(1)
            .expect("textured scene ID exhausted");
        self.next_id
    }

    pub fn remove_material(&mut self, material: u64) {
        self.meshes.retain(|_, mesh| mesh.material != material);
        self.unregister_texture(material);
    }

    fn unregister_texture(&mut self, material: u64) {
        self.requests.retain(|request| request.texture != material);
        self.materials.remove(&material);
    }

    pub fn add_mesh(
        &mut self,
        device: &wgpu::Device,
        material: u64,
        vertices: &[TexturedVertex],
        indices: &[u32],
    ) -> Result<u64, MipError> {
        if !self.materials.contains_key(&material)
            || vertices.is_empty()
            || indices.is_empty()
            || !indices.len().is_multiple_of(3)
            || indices
                .iter()
                .any(|&index| index as usize >= vertices.len())
            || vertices
                .iter()
                .any(|v| v.position.iter().chain(&v.uv).any(|x| !x.is_finite()))
        {
            return Err(MipError::Layout);
        }
        let count = u32::try_from(indices.len()).map_err(|_| MipError::Budget)?;
        let vertices_bytes = bytemuck::cast_slice(vertices);
        let indices_bytes = bytemuck::cast_slice(indices);
        if vertices_bytes.len().max(indices_bytes.len()) as u64 > device.limits().max_buffer_size {
            return Err(MipError::Budget);
        }
        let mut low = vertices[0].position;
        let mut high = low;
        let mut uv_low = vertices[0].uv;
        let mut uv_high = uv_low;
        for v in vertices {
            for i in 0..3 {
                low[i] = low[i].min(v.position[i]);
                high[i] = high[i].max(v.position[i]);
            }
            for i in 0..2 {
                uv_low[i] = uv_low[i].min(v.uv[i]);
                uv_high[i] = uv_high[i].max(v.uv[i]);
            }
        }
        let id = self.allocate_id();
        let buffer = |contents, usage| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: None,
                contents,
                usage,
            })
        };
        self.meshes.insert(
            id,
            Mesh {
                material,
                vertices: buffer(vertices_bytes, wgpu::BufferUsages::VERTEX),
                indices: buffer(indices_bytes, wgpu::BufferUsages::INDEX),
                count,
                bounds: [low, high],
                uv_span: (uv_high[0] - uv_low[0]).max(uv_high[1] - uv_low[1]),
            },
        );
        Ok(id)
    }

    pub fn remove_mesh(&mut self, mesh: u64) {
        self.meshes.remove(&mesh);
    }

    /// The mip bound for the most recent frame.
    pub fn drawn_mip(&self, texture: u64) -> Option<usize> {
        let material = self.materials.get(&texture)?;
        material.bind.as_ref().map(|_| material.bound_level)
    }

    pub fn resident_bytes(&self) -> u64 {
        self.materials
            .values()
            .map(|m| m.mips.resident_bytes())
            .sum()
    }

    fn trim(&mut self, limit: u64) {
        let mut resident = self.resident_bytes();
        for material in self.materials.values_mut().rev() {
            for level in 0..material.layout.count() - 1 {
                if resident > limit && material.mips.evict_detail(level) {
                    resident -= material.layout.bytes(level).unwrap();
                    material.bind = None;
                }
            }
        }
    }

    /// Drain after rendering. Send each request to a loader and complete it on the renderer thread.
    pub fn take_requests(&mut self) -> Vec<MipRequest> {
        std::mem::take(&mut self.requests)
    }

    /// Checksum and layout failures suppress that page until a new material is registered.
    /// Return Budget for transient pressure so the next frame can request the page again.
    pub fn complete(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        request: MipRequest,
        bytes: Result<&[u8], MipError>,
    ) -> Result<bool, MipError> {
        let resident = self.resident_bytes();
        let Some(m) = self.materials.get_mut(&request.texture) else {
            return Ok(false);
        };
        if m.pending != Some(request) {
            return Ok(false);
        }
        m.pending = None;
        if m.desired != request.level {
            return Ok(false);
        }
        let length = m.layout.bytes(request.level).unwrap();
        if length > self.resident_limit - resident {
            return Err(MipError::Budget);
        }
        let result = bytes.and_then(|bytes| m.mips.upload(device, queue, request.level, bytes));
        if matches!(result, Err(MipError::Checksum | MipError::Layout)) {
            m.failed |= 1 << request.level;
        }
        result.map(|()| true)
    }

    pub(crate) fn has_meshes(&self) -> bool {
        !self.meshes.is_empty()
    }

    pub(crate) fn prepare(
        &mut self,
        device: &wgpu::Device,
        vp: &[f32; 16],
        width: u32,
        height: u32,
        quality: crate::adaptive_quality::QualityStep,
        mip_bias: usize,
    ) {
        let read_limit = quality.mip_read_limit(self.read_limit);
        let mut pixels = BTreeMap::<u64, f32>::new();
        for mesh in self.meshes.values() {
            let size = screen_extent(mesh.bounds, vp, width, height) / mesh.uv_span.max(0.001);
            let value = pixels.entry(mesh.material).or_default();
            *value = value.max(size);
        }
        let mut priority: Vec<_> = pixels.into_iter().filter(|(_, size)| *size > 0.).collect();
        priority.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let mut available = self.resident_limit;
        for m in self.materials.values_mut() {
            m.desired = m.layout.count() - 1;
            available -= m.layout.bytes(m.desired).unwrap();
        }
        for &(id, size) in &priority {
            let m = self.materials.get_mut(&id).unwrap();
            let [w, h] = m.layout.size(0).unwrap();
            let ideal = ((w.max(h) as f32 / size).log2().floor().max(0.) as usize)
                .saturating_add(mip_bias)
                .min(m.desired);
            for level in ideal..m.desired {
                let bytes = m.layout.bytes(level).unwrap();
                let dimensions = m.layout.size(level).unwrap();
                if bytes <= available
                    && (bytes <= read_limit || m.mips.select(level).unwrap().0 == level)
                    && m.failed & (1 << level) == 0
                    && dimensions.into_iter().max().unwrap()
                        <= device.limits().max_texture_dimension_2d
                {
                    available -= bytes;
                    m.desired = level;
                    break;
                }
            }
        }
        let mut read = read_limit;
        for m in self.materials.values_mut() {
            // Reserve desired pages first; spare capacity can retain one intermediate
            // fallback while a finer page is pending.
            let (resident, _) = m.mips.select(m.desired).unwrap();
            let keep = if resident > m.desired && resident < m.layout.count() - 1 {
                let bytes = m.layout.bytes(resident).unwrap();
                if bytes <= available {
                    available -= bytes;
                    Some(resident)
                } else {
                    None
                }
            } else {
                None
            };
            for level in 0..m.layout.count() - 1 {
                if level != m.desired && Some(level) != keep && m.mips.evict_detail(level) {
                    m.bind = None;
                }
            }
        }
        for (id, _) in priority {
            let m = self.materials.get_mut(&id).unwrap();
            let (resident, _) = m.mips.select(m.desired).unwrap();
            let bytes = m.layout.bytes(m.desired).unwrap();
            if resident != m.desired && m.pending.is_none() && bytes <= read {
                read -= bytes;
                self.next_id = self
                    .next_id
                    .checked_add(1)
                    .expect("mip request ID exhausted");
                let request = MipRequest {
                    texture: id,
                    level: m.desired,
                    serial: self.next_id,
                };
                m.pending = Some(request);
                self.requests.push(request);
            }
        }
        for m in self.materials.values_mut() {
            let (level, view) = m.mips.select(m.desired).unwrap();
            if m.bind.is_none() || m.bound_level != level {
                m.bind = Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: None,
                    layout: &self.layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::Sampler(&self.sampler),
                        },
                    ],
                }));
                m.bound_level = level;
            }
        }
    }

    pub(crate) fn draw(&self, pass: &mut wgpu::RenderPass<'_>, camera: &wgpu::BindGroup) -> usize {
        if self.meshes.is_empty() {
            return 0;
        }
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, camera, &[]);
        for mesh in self.meshes.values() {
            pass.set_bind_group(
                1,
                self.materials[&mesh.material].bind.as_ref().unwrap(),
                &[],
            );
            pass.set_vertex_buffer(0, mesh.vertices.slice(..));
            pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
            pass.draw_indexed(0..mesh.count, 0, 0..1);
        }
        self.meshes.len()
    }
}

fn screen_extent(bounds: [[f32; 3]; 2], vp: &[f32; 16], width: u32, height: u32) -> f32 {
    let corners: [[f32; 4]; 8] = std::array::from_fn(|i| {
        let p = [
            bounds[i & 1][0],
            bounds[(i >> 1) & 1][1],
            bounds[(i >> 2) & 1][2],
        ];
        std::array::from_fn(|r| vp[r] * p[0] + vp[r + 4] * p[1] + vp[r + 8] * p[2] + vp[r + 12])
    });
    if (0..6).any(|plane| {
        corners.iter().all(|p| match plane {
            0 => p[0] < -p[3],
            1 => p[0] > p[3],
            2 => p[1] < -p[3],
            3 => p[1] > p[3],
            4 => p[2] < 0.,
            _ => p[2] > p[3],
        })
    }) {
        return 0.;
    }
    if corners
        .iter()
        .any(|p| p[3] <= 0. || !p.iter().all(|v| v.is_finite()))
    {
        return width.max(height) as f32;
    }
    let span = |axis: usize| {
        let (lo, hi) = corners
            .iter()
            .map(|p| (p[axis] / p[3]).clamp(-1., 1.))
            .fold((1_f32, -1_f32), |(lo, hi), v| (lo.min(v), hi.max(v)));
        (hi - lo) * 0.5
    };
    (span(0) * width as f32).max(span(1) * height as f32)
}

/// Route an immutable document page request back to the renderer-issued token.
#[derive(Clone, Copy, Debug)]
pub struct NativeMipRequest {
    pub material: usize,
    pub page: MipRequest,
}

struct MaterialRegistration {
    source: Weak<TextureMaterial>,
    index: usize,
}

struct MeshRegistration {
    vertices: Weak<[TexturedVertex]>,
    indices: Weak<[u32]>,
}

pub(crate) struct DocumentTextures {
    scene: Weak<TextureScene>,
    materials: BTreeMap<u64, MaterialRegistration>,
    meshes: BTreeMap<u64, MeshRegistration>,
}

fn allocation_key<T>(ptr: *const [T]) -> usize {
    ptr.cast::<T>() as usize
}

impl crate::Renderer {
    pub fn sync_document_textures(&mut self, document: &threex_core::Document) {
        let scene = document.textures();
        if self
            .document_textures
            .as_ref()
            .is_some_and(|old| old.scene.as_ptr() == Arc::as_ptr(scene))
        {
            return;
        }

        let mut next = DocumentTextures {
            scene: Arc::downgrade(scene),
            materials: BTreeMap::new(),
            meshes: BTreeMap::new(),
        };
        let old = self.document_textures.take();
        if scene.materials.is_empty() && self.textured.is_none() {
            self.document_textures = Some(next);
            return;
        }
        let device = self.device.clone();
        let queue = self.queue.clone();
        let layer = self.textured_scene();

        // Weak keys keep the old allocation addresses reserved even when the Document
        // has already dropped the last strong reference to an edited entry.
        let mut old_materials = BTreeMap::<_, VecDeque<_>>::new();
        let mut old_meshes = BTreeMap::<_, VecDeque<_>>::new();
        if let Some(old) = &old {
            for (&id, material) in &old.materials {
                if layer.materials.contains_key(&id) {
                    old_materials
                        .entry(material.source.as_ptr() as usize)
                        .or_default()
                        .push_back(id);
                }
            }
            for (&id, mesh) in &old.meshes {
                if layer.meshes.contains_key(&id) {
                    let key = (
                        allocation_key(mesh.vertices.as_ptr()),
                        allocation_key(mesh.indices.as_ptr()),
                    );
                    old_meshes.entry(key).or_default().push_back(id);
                }
            }
        }
        let mut ids: Vec<_> = scene
            .materials
            .iter()
            .map(|material| {
                old_materials
                    .get_mut(&(Arc::as_ptr(material) as usize))
                    .and_then(VecDeque::pop_front)
            })
            .collect();

        // Release removed coarse pages before admitting new ones. Meshes can still
        // reuse their buffers and bind a different material after this step.
        for id in old_materials.into_values().flatten() {
            layer.unregister_texture(id);
        }
        for (index, (material, id)) in scene.materials.iter().zip(&mut ids).enumerate() {
            if id.is_none() {
                *id = layer
                    .register(&device, &queue, material.layout.clone(), &material.coarse)
                    .ok();
            }
            if let Some(id) = *id {
                next.materials.insert(
                    id,
                    MaterialRegistration {
                        source: Arc::downgrade(material),
                        index,
                    },
                );
            }
        }
        for mesh in &scene.meshes {
            let Some(material) = ids[mesh.material] else {
                continue;
            };
            let key = (
                allocation_key(Arc::as_ptr(&mesh.vertices)),
                allocation_key(Arc::as_ptr(&mesh.indices)),
            );
            let id = old_meshes.get_mut(&key).and_then(VecDeque::pop_front);
            let id = if let Some(id) = id {
                layer.meshes.get_mut(&id).unwrap().material = material;
                id
            } else if let Ok(id) = layer.add_mesh(&device, material, &mesh.vertices, &mesh.indices)
            {
                id
            } else {
                continue;
            };
            next.meshes.insert(
                id,
                MeshRegistration {
                    vertices: Arc::downgrade(&mesh.vertices),
                    indices: Arc::downgrade(&mesh.indices),
                },
            );
        }
        for id in old_meshes.into_values().flatten() {
            layer.remove_mesh(id);
        }
        self.document_textures = Some(next);
    }

    /// Mip bound by the last frame for a Document material, if registered.
    pub fn document_drawn_mip(&self, index: usize) -> Option<usize> {
        let (&id, _) = self
            .document_textures
            .as_ref()?
            .materials
            .iter()
            .find(|(_, entry)| entry.index == index)?;
        self.textured.as_ref()?.drawn_mip(id)
    }

    pub fn take_document_mips(&mut self) -> Vec<NativeMipRequest> {
        let Some(state) = &self.document_textures else {
            return Vec::new();
        };
        let Some(layer) = &mut self.textured else {
            return Vec::new();
        };
        layer
            .take_requests()
            .into_iter()
            .filter_map(|page| {
                state
                    .materials
                    .get(&page.texture)
                    .map(|material| NativeMipRequest {
                        material: material.index,
                        page,
                    })
            })
            .collect()
    }

    pub fn complete_document_mip(
        &mut self,
        document: &threex_core::Document,
        request: NativeMipRequest,
        bytes: Result<&[u8], MipError>,
    ) -> bool {
        let Some(state) = &self.document_textures else {
            return false;
        };
        let Some(material) = state.materials.get(&request.page.texture) else {
            return false;
        };
        let scene = document.textures();
        // The loader's index addressed the dispatch-time snapshot. An insertion
        // can move the same material, but a replaced source must never accept it.
        if state.scene.as_ptr() != Arc::as_ptr(scene)
            && !scene
                .materials
                .iter()
                .any(|source| Arc::as_ptr(source) == material.source.as_ptr())
        {
            return false;
        }
        // A bad page changes the selection plan, so allow the next coarser candidate to be requested.
        !matches!(
            self.textured.as_mut().unwrap().complete(
                &self.device,
                &self.queue,
                request.page,
                bytes
            ),
            Ok(false) | Err(MipError::Budget)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        PageAdmission, Renderer,
        quantized_tests::{device, draw, pixels, texture},
    };
    use threex_core::{
        Document,
        asset_pages::page_hash,
        texture_mips::{MipDescriptor, TextureEdit, TexturedMesh},
    };

    #[test]
    #[ignore = "Requires an accessible hardware GPU"]
    fn hardware_partial_texture_edit_preserves_gpu_resources_and_fallback() {
        let material = |fine: [u8; 4], coarse: [u8; 4]| {
            let fine = fine.repeat(64);
            let coarse = coarse.repeat(16);
            let layout = MipLayout::new(
                [8; 2],
                &[
                    MipDescriptor {
                        offset: 0,
                        hash: page_hash(&fine),
                    },
                    MipDescriptor {
                        offset: 256,
                        hash: page_hash(&coarse),
                    },
                ],
                320,
            )
            .unwrap();
            (
                Arc::new(TextureMaterial {
                    source: page_hash(&fine),
                    layout,
                    coarse,
                }),
                fine,
            )
        };
        let mesh = |material, left: f32| {
            Arc::new(TexturedMesh {
                material,
                vertices: [[left, -1.], [left + 1., -1.], [left + 1., 1.], [left, 1.]]
                    .map(|[x, y]| TexturedVertex {
                        position: [x, y, 0.],
                        uv: [x - left, (y + 1.) / 2.],
                    })
                    .into(),
                indices: [0, 1, 2, 0, 2, 3].into(),
            })
        };
        let red = [255, 0, 0, 255];
        let green = [0, 255, 0, 255];
        let blue = [0, 0, 255, 255];
        let (left, fine) = material(red, green);
        let (right, obsolete_fine) = material(blue, green);
        let mut document = Document::default();
        document
            .set_textures(TextureScene {
                materials: vec![left, right],
                meshes: vec![mesh(0, -1.), mesh(1, 0.)],
            })
            .unwrap();

        let (device, queue) = device(false);
        let mut renderer = Renderer::new(device, queue, wgpu::TextureFormat::Rgba8Unorm);
        let target = texture(&renderer);
        let colors = |renderer: &Renderer| {
            let bytes = pixels(renderer, &target);
            [20, 44].map(|x| <[u8; 4]>::try_from(&bytes[(32 * 64 + x) * 4..][..4]).unwrap())
        };
        renderer.sync_document_textures(&document);
        draw(&mut renderer, &document, &target);
        let [left_request, old_request]: [NativeMipRequest; 2] =
            renderer.take_document_mips().try_into().unwrap();
        assert_eq!((left_request.material, old_request.material), (0, 1));
        assert!(renderer.complete_document_mip(&document, left_request, Ok(&fine)));
        draw(&mut renderer, &document, &target);
        assert_eq!(colors(&renderer), [red, green]);

        let layer = renderer.textured.as_ref().unwrap();
        let left_view = layer.materials[&left_request.page.texture]
            .mips
            .select(0)
            .unwrap()
            .1
            .clone();
        let buffers: Vec<_> = layer
            .meshes
            .iter()
            .map(|(&id, m)| (id, m.vertices.clone(), m.indices.clone()))
            .collect();

        let (replacement, _) = material(green, blue);
        document
            .commit(
                document.revision(),
                &TextureEdit::ReplaceMaterial(1, replacement).command(),
            )
            .unwrap();
        assert!(!renderer.complete_document_mip(&document, old_request, Ok(&obsolete_fine)));
        renderer.sync_document_textures(&document);
        draw(&mut renderer, &document, &target);
        assert!(!renderer.complete_document_mip(&document, old_request, Ok(&obsolete_fine)));
        assert_eq!(colors(&renderer), [red, blue]);
        let [request]: [NativeMipRequest; 1] = renderer.take_document_mips().try_into().unwrap();
        assert_eq!(request.material, 1);
        assert_ne!(request.page.texture, old_request.page.texture);

        // Shift both indices with an unrelated insertion while the new request is active.
        let (unused, _) = material(blue, red);
        document
            .commit(
                document.revision(),
                &TextureEdit::InsertMaterial(0, unused).command(),
            )
            .unwrap();
        renderer.sync_document_textures(&document);
        draw(&mut renderer, &document, &target);
        assert!(renderer.take_document_mips().is_empty());
        assert!(renderer.complete_document_mip(&document, request, Err(MipError::Checksum)));
        draw(&mut renderer, &document, &target);
        assert_eq!(colors(&renderer), [red, blue]);
        assert!(renderer.take_document_mips().is_empty());

        let layer = renderer.textured.as_ref().unwrap();
        let left_mips = &layer.materials[&left_request.page.texture].mips;
        assert_eq!(left_mips.resident_bytes(), 320);
        assert_eq!(left_mips.select(0).unwrap().1, &left_view);
        for (id, vertices, indices) in &buffers {
            let mesh = &layer.meshes[id];
            assert_eq!(&mesh.vertices, vertices);
            assert_eq!(&mesh.indices, indices);
        }

        let mut edited = (*document.textures().meshes[1]).clone();
        Arc::make_mut(&mut edited.vertices)[0].uv = [0.25, 0.25];
        document
            .commit(
                document.revision(),
                &TextureEdit::ReplaceMesh(1, edited.into()).command(),
            )
            .unwrap();
        renderer.sync_document_textures(&document);
        draw(&mut renderer, &document, &target);
        let layer = renderer.textured.as_ref().unwrap();
        let (id, vertices, indices) = &buffers[0];
        assert_eq!(&layer.meshes[id].vertices, vertices);
        assert_eq!(&layer.meshes[id].indices, indices);
        assert!(!layer.meshes.contains_key(&buffers[1].0));
        assert_eq!(colors(&renderer), [red, blue]);

        renderer.textured_scene().set_budgets(192, 512).unwrap();
        draw(&mut renderer, &document, &target);
        assert_eq!(colors(&renderer), [green, blue]);
        assert!(renderer.take_document_mips().is_empty());
    }

    #[test]
    #[ignore = "Requires an accessible hardware GPU with timestamp support"]
    fn hardware_adaptive_quality_responds_to_sustained_gpu_load() {
        use crate::asset_pages::{Lod, tests::fixture};
        let (manifest, pages) = fixture();
        let doc = crate::asset_pages::tests::document(manifest.reference());
        let (device, queue) = device(true);
        let mut renderer = Renderer::new(device, queue, wgpu::TextureFormat::Rgba8Unorm);
        assert!(renderer.set_gpu_timing(true));
        let small = texture(&renderer);
        let large = renderer.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width: 3072,
                height: 3072,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let PageAdmission::Load(root) = renderer
            .request_asset_page(&doc, 1, manifest.clone(), 0)
            .unwrap()
        else {
            panic!()
        };
        renderer
            .complete_asset_page(
                &doc,
                root,
                Ok(manifest.decode_page(0, pages[0].clone()).unwrap()),
            )
            .unwrap();
        let mut vp = threex_core::identity();
        vp[3][2] = 0.5;
        let vp = bytemuck::cast(vp);

        let coarse = [0, 255, 0, 255].repeat(16);
        let fine = [255, 0, 0, 255].repeat(64);
        let layout = MipLayout::new(
            [8; 2],
            &[
                MipDescriptor {
                    offset: 0,
                    hash: page_hash(&fine),
                },
                MipDescriptor {
                    offset: 256,
                    hash: page_hash(&coarse),
                },
            ],
            320,
        )
        .unwrap();
        let device = renderer.device.clone();
        let queue = renderer.queue.clone();
        let layer = renderer.textured_scene();
        layer.set_budgets(320, 0).unwrap();
        let id = layer.register(&device, &queue, layout, &coarse).unwrap();
        let vertices = [[-1., -1.], [1., -1.], [1., 1.], [-1., 1.]].map(|[x, y]| TexturedVertex {
            position: [x, y, -0.25],
            uv: [(x + 1.) * 0.5, (y + 1.) * 0.5],
        });
        layer
            .add_mesh(&device, id, &vertices, &[0, 1, 2, 0, 2, 3])
            .unwrap();

        let frame = |renderer: &mut Renderer, target: &wgpu::Texture| {
            renderer.render(
                doc.scene(),
                &target.create_view(&Default::default()),
                target.width(),
                target.height(),
                &vp,
            );
            for _ in 0..3 {
                device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
                if let Some(sample) = renderer.take_gpu_timing() {
                    return sample.culling_ns + sample.drawing_ns + sample.hiz_build_ns;
                }
            }
            panic!("GPU timestamp did not resolve");
        };
        for _ in 0..4 {
            frame(&mut renderer, &large);
            frame(&mut renderer, &small);
        }
        let mut low = Vec::new();
        let mut high = Vec::new();
        for _ in 0..9 {
            low.push(frame(&mut renderer, &small));
        }
        for _ in 0..9 {
            high.push(frame(&mut renderer, &large));
        }
        low.sort_by(f64::total_cmp);
        high.sort_by(f64::total_cmp);
        let target = low[4] + (high[4] - low[4]) * 0.65;
        println!(
            "GPU medians: light {:.3} ms, heavy {:.3} ms, target {:.3} ms",
            low[4] / 1e6,
            high[4] / 1e6,
            target / 1e6
        );
        assert!(low[4] < target * 0.8 && high[4] > target * 1.1);

        let root = &renderer.cpu_lod.hierarchy(manifest.reference()).nodes()[0];
        let error = threex_core::visibility::BoundsView::new(&vp, 64, 64)
            .unwrap()
            .assess(root.bounds, &doc.scene().instances()[0].model, root.error)
            .error_pixels;
        renderer
            .set_cpu_lod_policy(crate::cpu_lod::CpuLodPolicy {
                max_error_pixels: (error / 1.1) as f32,
                ..Default::default()
            })
            .unwrap();
        frame(&mut renderer, &small);
        assert_eq!(renderer.cpu_lod_status().detail_wanted, 1);
        let requested = crate::streaming::RequestBudget {
            requests: 1,
            visits: 8,
            bytes: 4096,
        };
        let view = crate::streaming::StreamingView {
            camera: vp.map(f32::to_bits),
            size: [64, 64],
            error_pixels: 0.1_f32.to_bits(),
        };
        let plan = |renderer: &Renderer| {
            crate::streaming::plan(
                &manifest,
                &doc.scene().instances()[0].model,
                view,
                &mut renderer.geometry_prefetch_budget(requested),
            )
        };
        assert_eq!(plan(&renderer).pages, [1]);
        assert!(
            renderer.set_adaptive_quality(Some(std::time::Duration::from_nanos(target as u64)))
        );
        let mut changes = 0;
        for target in [&large, &small].into_iter().cycle().take(24) {
            let before = renderer.quality_step();
            frame(&mut renderer, target);
            changes += usize::from(before != renderer.quality_step());
        }
        assert!(changes <= 1, "{changes} changes under alternating load");
        assert!(
            renderer.set_adaptive_quality(Some(std::time::Duration::from_nanos(target as u64)))
        );
        // No explicit profiling reads: exercise the native render-loop poll path.
        assert!(!renderer.set_gpu_timing(false));
        for _ in 0..100 {
            renderer.render(
                doc.scene(),
                &large.create_view(&Default::default()),
                large.width(),
                large.height(),
                &vp,
            );
            device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            if renderer.quality_step().lod_multiplier() > 1. {
                break;
            }
        }
        assert!(renderer.set_gpu_timing(true));
        assert!(renderer.quality_step().lod_multiplier() > 1.);
        renderer.textured_scene().set_budgets(320, 256).unwrap();
        frame(&mut renderer, &small);
        assert_eq!(renderer.size, (56, 56));
        assert!(plan(&renderer).pages.is_empty());
        assert_eq!(renderer.cpu_lod_status().detail_wanted, 0);
        assert_eq!(renderer.asset_pages.select(&manifest, false).lod, Lod::Root);
        assert!(renderer.textured_scene().take_requests().is_empty());
        assert_eq!(&pixels(&renderer, &small)[..4], &[0, 255, 0, 255]);

        for _ in 0..120 {
            frame(&mut renderer, &small);
            if renderer.quality_step().lod_multiplier() == 1. {
                break;
            }
        }
        assert_eq!(renderer.quality_step().lod_multiplier(), 1.);
        frame(&mut renderer, &small);
        assert_eq!(renderer.cpu_lod_status().detail_wanted, 1);
        assert_eq!(renderer.size, (64, 64));
        assert_eq!(plan(&renderer).pages, [1]);
        let [request]: [MipRequest; 1] = renderer
            .textured_scene()
            .take_requests()
            .try_into()
            .unwrap();
        assert_eq!(request.level, 0);
        assert_eq!(
            renderer
                .textured_scene()
                .complete(&device, &queue, request, Err(MipError::Checksum)),
            Err(MipError::Checksum)
        );
        frame(&mut renderer, &small);
        assert_eq!(&pixels(&renderer, &small)[..4], &[0, 255, 0, 255]);
    }
}
