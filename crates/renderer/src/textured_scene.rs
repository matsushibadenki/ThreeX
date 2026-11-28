//! Opaque, world-space scene meshes with explicitly authored UVs.
use std::collections::BTreeMap;
use threex_core::texture_mips::{MipError, MipLayout};
use wgpu::util::DeviceExt;

use crate::texture_mips::TextureMips;

#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct TexturedVertex {
    pub position: [f32; 3],
    pub uv: [f32; 2],
}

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
    ) {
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
            let ideal = ((w.max(h) as f32 / size).log2().floor().max(0.) as usize).min(m.desired);
            for level in ideal..m.desired {
                let bytes = m.layout.bytes(level).unwrap();
                let dimensions = m.layout.size(level).unwrap();
                if bytes <= available
                    && (bytes <= self.read_limit || m.mips.select(level).unwrap().0 == level)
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
        let mut read = self.read_limit;
        for m in self.materials.values_mut() {
            for level in 0..m.layout.count() - 1 {
                if level != m.desired && m.mips.evict_detail(level) {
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

    pub(crate) fn draw(&self, pass: &mut wgpu::RenderPass<'_>, camera: &wgpu::BindGroup) {
        if self.meshes.is_empty() {
            return;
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
