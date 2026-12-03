pub mod cpu_lod;
mod cut_cache;
mod draw_budget;
pub mod streaming;
use draw_budget::DrawAllowance;
pub use draw_budget::{DrawCost, ViewDrawBudget, ViewDrawStats};
pub mod spatial;
use cpu_lod::{CpuLodPlanner, CpuLodPolicy, CpuLodStats, InvalidLodPolicy, LodView};
pub use cut_cache::CutCacheStats;
mod adaptive_quality;
pub mod asset_pages;
pub mod batching;
mod cluster_lod;
mod frustum;
mod gather;
pub mod geometry;
mod gpu_timing;
mod hiz;
pub mod particles;
#[cfg(test)]
mod quantized_tests;
mod render_scale;
pub use gpu_timing::{FEATURES as GPU_TIMING_FEATURES, GpuFrameTiming};
pub mod mesh_resources;
pub mod resource_handles;
use mesh_resources::{MeshBudget, MeshBudgetStatus, MeshCache};
use resource_handles::ResourceHandle;
#[cfg(not(target_arch = "wasm32"))]
pub mod native;
#[cfg(not(target_arch = "wasm32"))]
mod power_quality;
#[cfg(not(target_arch = "wasm32"))]
pub use power_quality::QualityProfile;
use threex_core::{GeometryKind, Instance, Scene, SceneStamp};
struct MeshBuffers {
    vertices: wgpu::Buffer,
    indices: wgpu::Buffer,
    count: u32,
    format: wgpu::IndexFormat,
    quantized: Option<wgpu::BindGroup>,
}
impl MeshBuffers {
    fn new(device: &wgpu::Device, data: geometry::MeshData) -> Self {
        let small = data.vertices.len() <= 65536;
        let vertices = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("shared geometry"),
            contents: bytemuck::cast_slice(&data.vertices),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let indices = if small {
            let values: Vec<u16> = data.indices.iter().map(|&i| i as u16).collect();
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("shared indices"),
                contents: bytemuck::cast_slice(&values),
                usage: wgpu::BufferUsages::INDEX,
            })
        } else {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("shared indices"),
                contents: bytemuck::cast_slice(&data.indices),
                usage: wgpu::BufferUsages::INDEX,
            })
        };
        Self {
            vertices,
            indices,
            count: data.indices.len() as u32,
            quantized: None,
            format: if small {
                wgpu::IndexFormat::Uint16
            } else {
                wgpu::IndexFormat::Uint32
            },
        }
    }
}
use asset_pages::{PageAdmission, PageFailure, PagePool, PagePoolStatus, PageRequest};
use std::collections::BTreeMap;
use threex_core::{
    AssetRef, Document,
    asset_pages::{AssetManifest, ValidatedPage},
};
use wgpu::util::DeviceExt;

pub mod textured_scene;

/// Work encoded by the most recent render call. Indirect commands may draw zero instances.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FrameWork {
    pub direct_draws: usize,
    pub indirect_draws: usize,
    pub instance_upload_slots: usize,
    pub instance_upload_bytes: usize,
    pub bank_copies: usize,
    pub gather_dispatches: usize,
    pub gather_index_uploads: usize,
    pub gather_index_reuses: usize,
}

pub struct Renderer {
    particles: Option<particles::Particles>,
    frame_work: FrameWork,
    document_textures: Option<textured_scene::DocumentTextures>,
    format: wgpu::TextureFormat,
    textured: Option<textured_scene::TexturedScene>,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    quantized: Option<(wgpu::RenderPipeline, wgpu::BindGroupLayout)>,
    geometries: [MeshBuffers; 3],
    custom: MeshCache<MeshBuffers>,
    asset_pages: PagePool<MeshBuffers>,
    asset_manifests: BTreeMap<AssetRef, (AssetManifest, MeshBuffers)>,
    asset_document: Option<threex_core::DocumentId>,
    asset_views: asset_pages::AssetDrawLayout,
    cpu_lod: CpuLodPlanner,
    cpu_lod_policy: CpuLodPolicy,
    hierarchy_cut_budget: asset_pages::HierarchyCutBudget,
    hierarchy_view_visits: usize,
    hierarchy_last_visits: usize,
    view_draw_budget: ViewDrawBudget,
    view_draw_stats: ViewDrawStats,
    cut_cache: cut_cache::CutCache,
    asset_page_budget: (u64, u32),
    asset_views_dirty: bool,

    mesh_budget: MeshBudget,
    mesh_budget_dirty: bool,
    batches: batching::GeometryBatches,
    banks: [wgpu::Buffer; 3],
    bank_capacities: [usize; 3],
    banked: bool,
    gather: Option<gather::Gather>,
    frustum: Option<frustum::Frustum>,
    gpu_culling: bool,
    hiz: Option<hiz::HiZ>,
    hiz_enabled: bool,
    gpu_timing: Option<gpu_timing::GpuTiming>,
    gpu_timing_requested: bool,
    latest_gpu_timing: Option<GpuFrameTiming>,
    adaptive_quality: Option<adaptive_quality::AdaptiveQuality>,
    interaction_level: u8,
    #[cfg(not(target_arch = "wasm32"))]
    power_quality: Option<power_quality::PowerQuality>,
    #[cfg(not(target_arch = "wasm32"))]
    timing_profile: QualityProfile,
    timing_interactive: bool,
    render_scale: Option<render_scale::RenderScale>,
    dynamic_resolution: bool,
    cluster_lod: Option<cluster_lod::ClusterLod>,
    gather_plans: gather::PlanCache,
    instances: wgpu::Buffer,
    camera: wgpu::Buffer,
    bind: wgpu::BindGroup,
    capacity: usize,
    count: u32,
    stamp: Option<SceneStamp>,
    depth: Option<wgpu::Texture>,
    size: (u32, u32),
}
impl Renderer {
    pub fn new(device: wgpu::Device, queue: wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let buffer = |label, bytes: &[u8], usage| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents: bytes,
                usage,
            })
        };
        let geometries = [GeometryKind::Box, GeometryKind::Plane, GeometryKind::Sphere]
            .map(|kind| MeshBuffers::new(&device, geometry::unit_geometry(kind)));
        let camera = buffer(
            "camera",
            bytemuck::cast_slice(&threex_core::identity()),
            wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        );
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: camera.as_entire_binding(),
            }],
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("cube"),
            source: wgpu::ShaderSource::Wgsl(include_str!("cube.wgsl").into()),
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let make_pipeline = |layout: &wgpu::PipelineLayout,
                             entry: &str,
                             stride,
                             attributes: &[wgpu::VertexAttribute]| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor{label:None,layout:Some(layout),vertex:wgpu::VertexState{module:&shader,entry_point:Some(entry),compilation_options:Default::default(),buffers:&[wgpu::VertexBufferLayout{array_stride:stride,step_mode:wgpu::VertexStepMode::Vertex,attributes},wgpu::VertexBufferLayout{array_stride:80,step_mode:wgpu::VertexStepMode::Instance,attributes:&wgpu::vertex_attr_array![1=>Float32x4,2=>Float32x4,3=>Float32x4,4=>Float32x4,5=>Float32x4]}]},fragment:Some(wgpu::FragmentState{module:&shader,entry_point:Some("fs"),compilation_options:Default::default(),targets:&[Some(wgpu::ColorTargetState{format,blend:None,write_mask:wgpu::ColorWrites::ALL})]}),primitive:wgpu::PrimitiveState::default(),depth_stencil:Some(wgpu::DepthStencilState{format:wgpu::TextureFormat::Depth32Float,depth_write_enabled:true,depth_compare:wgpu::CompareFunction::Less,stencil:Default::default(),bias:Default::default()}),multisample:Default::default(),multiview:None,cache:None})
        };
        let pipeline = make_pipeline(&pl, "vs", 12, &wgpu::vertex_attr_array![0=>Float32x3]);
        let limits = device.limits();
        let quantized = (limits.max_bind_groups >= 2
            && limits.max_uniform_buffers_per_shader_stage >= 2)
            .then(|| {
                let quantized_layout =
                    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                        label: Some("quantized asset grid"),
                        entries: &[wgpu::BindGroupLayoutEntry {
                            binding: 0,
                            visibility: wgpu::ShaderStages::VERTEX,
                            ty: wgpu::BindingType::Buffer {
                                ty: wgpu::BufferBindingType::Uniform,
                                has_dynamic_offset: false,
                                min_binding_size: None,
                            },
                            count: None,
                        }],
                    });
                let quantized_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: None,
                    bind_group_layouts: &[&layout, &quantized_layout],
                    push_constant_ranges: &[],
                });
                let pipeline = make_pipeline(
                    &quantized_pl,
                    "vs_quantized",
                    8,
                    &wgpu::vertex_attr_array![0=>Uint16x4],
                );
                (pipeline, quantized_layout)
            });
        let gather = gather::Gather::new(&device);
        let frustum = frustum::Frustum::new(&device);
        let hiz = frustum.as_ref().and_then(|_| hiz::HiZ::new(&device));
        let cluster_lod = frustum
            .as_ref()
            .map(|_| cluster_lod::ClusterLod::new(&device));
        let storage = if gather.is_some() || frustum.is_some() {
            wgpu::BufferUsages::STORAGE
        } else {
            wgpu::BufferUsages::empty()
        };
        let instances = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("instances"),
            size: 80,
            usage: wgpu::BufferUsages::VERTEX
                | wgpu::BufferUsages::COPY_SRC
                | wgpu::BufferUsages::COPY_DST
                | storage,
            mapped_at_creation: false,
        });
        let banks = std::array::from_fn(|_| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("geometry instances"),
                size: 80,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST | storage,
                mapped_at_creation: false,
            })
        });
        Self {
            format,
            particles: None,
            textured: None,
            document_textures: None,
            device,
            queue,
            pipeline,
            quantized,
            geometries,
            custom: Default::default(),
            asset_pages: PagePool::new(64 * 1024 * 1024, 128),
            asset_manifests: BTreeMap::new(),
            asset_document: None,
            asset_views: Default::default(),
            cpu_lod: Default::default(),
            cpu_lod_policy: Default::default(),
            hierarchy_cut_budget: Default::default(),
            hierarchy_view_visits: 4096,
            hierarchy_last_visits: 0,
            view_draw_budget: Default::default(),
            view_draw_stats: Default::default(),
            cut_cache: Default::default(),
            asset_page_budget: (64 * 1024 * 1024, 128),
            asset_views_dirty: false,

            mesh_budget: MeshBudget::default(),
            mesh_budget_dirty: true,
            batches: Default::default(),
            banks,
            bank_capacities: [1; 3],
            banked: false,
            gather,
            frustum,
            gpu_culling: false,
            hiz,
            hiz_enabled: false,
            gpu_timing: None,
            gpu_timing_requested: false,
            latest_gpu_timing: None,
            adaptive_quality: None,
            interaction_level: 0,
            #[cfg(not(target_arch = "wasm32"))]
            power_quality: None,
            #[cfg(not(target_arch = "wasm32"))]
            timing_profile: QualityProfile::Standard,
            timing_interactive: false,
            render_scale: None,
            dynamic_resolution: true,
            cluster_lod,
            gather_plans: Default::default(),
            frame_work: FrameWork::default(),
            instances,
            camera,
            bind,
            capacity: 1,
            count: 0,
            stamp: None,
            depth: None,
            size: (0, 0),
        }
    }
    /// Applied on the next nonzero render, independently of the Scene stamp.
    pub fn set_mesh_budget(&mut self, budget: MeshBudget) {
        if self.mesh_budget != budget {
            self.mesh_budget = budget;
            self.mesh_budget_dirty = true;
        }
    }
    /// Transient identity only; never store this handle in a Document or IPC receipt.
    pub fn custom_mesh_handle(&self, spec: threex_core::GeometrySpec) -> Option<ResourceHandle> {
        self.custom.handle(&spec)
    }
    pub fn is_custom_mesh_resident(&self, handle: ResourceHandle) -> bool {
        self.custom.resolve(handle).is_some()
    }
    pub fn mesh_budget_status(&self) -> &MeshBudgetStatus {
        self.custom.status()
    }
    /// Fixed page budget; changing it releases page buffers but retains bounded proxy metadata.
    pub fn set_asset_page_budget(&mut self, bytes: u64, pages: u32) {
        if self.asset_page_budget == (bytes, pages) {
            return;
        }
        if let Some(hiz) = &mut self.hiz {
            hiz.invalidate();
        }
        self.asset_pages = PagePool::new(bytes, pages);
        self.cut_cache = Default::default();
        self.asset_page_budget = (bytes, pages);
    }
    pub fn asset_page_status(&self) -> PagePoolStatus {
        self.asset_pages.status()
    }
    pub fn clear_assets(&mut self) {
        self.asset_pages.clear();
        self.asset_manifests.clear();
        self.asset_document = None;
        self.asset_views_dirty = true;
    }
    pub fn evict_asset_detail(&mut self, reference: AssetRef) {
        self.asset_pages.evict_detail(reference);
    }
    pub fn release_asset(&mut self, reference: AssetRef) {
        self.asset_pages.release_asset(reference);
        self.asset_manifests.remove(&reference);
        self.asset_views_dirty = true;
    }
    /// At most 128 manifests/proxies. Registering a valid root that cannot fit still enables bounds fallback.
    pub fn request_asset_page(
        &mut self,
        document: &Document,
        entity: u32,
        manifest: AssetManifest,
        level: u32,
    ) -> Result<PageAdmission, PageFailure> {
        self.request_asset_page_format(document, entity, manifest, level, false)
    }

    pub fn request_asset_page_format(
        &mut self,
        document: &Document,
        entity: u32,
        manifest: AssetManifest,
        level: u32,
        compact: bool,
    ) -> Result<PageAdmission, PageFailure> {
        let id = document
            .document_id()
            .ok_or(PageFailure::MissingReference)?;
        if self.asset_document.is_some_and(|old| old != id) {
            return Err(PageFailure::Stale);
        }
        let guard = document
            .asset_job_guard(entity)
            .ok_or(PageFailure::MissingReference)?;
        if guard.reference() != manifest.reference() {
            return Err(PageFailure::Stale);
        }
        if !self.asset_manifests.contains_key(&manifest.reference()) {
            if self.asset_manifests.len() >= 128 {
                return Err(PageFailure::Capacity);
            }
            let bounds = manifest.bounds();
            let mut mesh = geometry::unit_geometry(GeometryKind::Box);
            for v in &mut mesh.vertices {
                for axis in 0..3 {
                    v[axis] = if v[axis] < 0. {
                        bounds[axis]
                    } else {
                        bounds[axis + 3]
                    };
                }
            }
            let proxy = MeshBuffers::new(&self.device, mesh);
            self.asset_manifests
                .insert(manifest.reference(), (manifest.clone(), proxy));
            self.asset_document = Some(id);
            self.asset_views_dirty = true;
        }
        self.asset_pages
            .begin_format(document, entity, &manifest, level, compact)
    }
    pub fn complete_asset_page(
        &mut self,
        document: &Document,
        request: PageRequest,
        result: Result<ValidatedPage, PageFailure>,
    ) -> Result<ResourceHandle, PageFailure> {
        let limit = self.device.limits().max_buffer_size;
        // Pre-validation page cap is 1 MiB; also observe device-specific limits at upload time.
        let result = result.and_then(|p| {
            if (p.quantized_grid().is_some() && self.quantized.is_none())
                || p.vertex_bytes().len() as u64 > limit
                || p.index_bytes().len() as u64 > limit
            {
                return Err(PageFailure::Capacity);
            }
            Ok(p)
        });
        self.asset_pages
            .complete(document, request, result, |page| {
                let quantized = page.quantized_grid().map(|(grid, bounds)| {
                    let lanes = [
                        [grid[0], grid[1], grid[2], 0.],
                        [grid[3], grid[4], grid[5], 0.],
                        [bounds[0], bounds[1], bounds[2], 0.],
                        [bounds[3], bounds[4], bounds[5], 0.],
                    ];
                    let uniform =
                        self.device
                            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                                label: Some("page quantization grid"),
                                contents: bytemuck::cast_slice(&lanes),
                                usage: wgpu::BufferUsages::UNIFORM,
                            });
                    self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: None,
                        layout: &self.quantized.as_ref().unwrap().1,
                        entries: &[wgpu::BindGroupEntry {
                            binding: 0,
                            resource: uniform.as_entire_binding(),
                        }],
                    })
                });
                MeshBuffers {
                    vertices: self
                        .device
                        .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                            label: Some("asset vertices"),
                            contents: page.vertex_bytes(),
                            usage: wgpu::BufferUsages::VERTEX,
                        }),
                    indices: self
                        .device
                        .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                            label: Some("asset indices"),
                            contents: page.index_bytes(),
                            usage: wgpu::BufferUsages::INDEX,
                        }),
                    count: page.indices(),
                    format: if quantized.is_some() {
                        wgpu::IndexFormat::Uint16
                    } else {
                        wgpu::IndexFormat::Uint32
                    },
                    quantized,
                }
            })
    }
    pub fn set_hierarchy_cut_budget(
        &mut self,
        budget: asset_pages::HierarchyCutBudget,
    ) -> Result<(), InvalidLodPolicy> {
        if budget.max_visits == 0
            || budget.max_draws == 0
            || budget.max_visits > threex_core::hierarchy_asset::MAX_NODES
            || budget.max_draws > threex_core::hierarchy_asset::MAX_NODES
        {
            return Err(InvalidLodPolicy);
        }
        self.hierarchy_cut_budget = budget;
        Ok(())
    }
    /// Asset draw allowance. Root/proxy coverage is a reported minimum floor.
    /// Counts asset cluster instances and all submitted triangles, including primitives.
    pub fn set_view_draw_budget(&mut self, budget: ViewDrawBudget) {
        self.view_draw_budget = budget;
    }
    pub fn view_draw_status(&self) -> ViewDrawStats {
        self.view_draw_stats
    }
    /// Shared asset-tree traversal limit per render. Zero requests root-only coverage.
    pub fn set_hierarchy_view_visits(&mut self, visits: usize) {
        self.hierarchy_view_visits = visits;
    }
    pub fn cut_cache_status(&self) -> CutCacheStats {
        self.cut_cache.stats()
    }
    pub fn hierarchy_last_visits(&self) -> usize {
        self.hierarchy_last_visits
    }
    /// Caps instance-tree bounds tests; unvisited subtrees remain candidates.
    pub fn set_instance_visit_budget(&mut self, visits: usize) {
        self.cpu_lod.set_visit_budget(visits);
    }
    pub fn set_cpu_lod_policy(&mut self, policy: CpuLodPolicy) -> Result<(), InvalidLodPolicy> {
        self.cpu_lod_policy = policy.validate()?;
        Ok(())
    }
    pub fn cpu_lod_status(&self) -> CpuLodStats {
        self.cpu_lod.status()
    }
    fn update_asset_views(&mut self, scene: &Scene) -> bool {
        let changed = self.asset_views.sync(
            scene,
            &self.batches,
            self.banked,
            self.asset_views_dirty,
            |r| self.asset_manifests.contains_key(&r),
        );
        self.asset_views_dirty = false;
        changed
    }
    /// Enables conservative GPU frustum rejection for primitive draw blocks.
    /// Returns false when the device lacks the required capability.
    pub fn set_gpu_culling(&mut self, enabled: bool) -> bool {
        self.gpu_culling = enabled && self.frustum.is_some();
        self.gpu_culling
    }

    /// Enables stable-view Hi-Z rejection for primitives.
    pub fn set_hiz_occlusion(&mut self, enabled: bool) -> bool {
        self.hiz_enabled = enabled && self.hiz.is_some();
        if let Some(hiz) = &mut self.hiz {
            hiz.invalidate();
        }
        self.hiz_enabled
    }

    fn bind_asset_mesh(&self, pass: &mut wgpu::RenderPass<'_>, mesh: &MeshBuffers) {
        if let Some(grid) = &mesh.quantized {
            pass.set_pipeline(&self.quantized.as_ref().unwrap().0);
            pass.set_bind_group(1, grid, &[]);
        } else {
            pass.set_pipeline(&self.pipeline);
        }
        pass.set_vertex_buffer(0, mesh.vertices.slice(..));
        pass.set_index_buffer(mesh.indices.slice(..), mesh.format);
    }

    fn primitive_mesh(&self, spec: threex_core::GeometrySpec) -> &MeshBuffers {
        let default = &self.geometries[spec.kind as usize];
        if spec.flags() & !15 == 0 {
            default
        } else {
            self.custom.get(&spec).unwrap_or(default)
        }
    }

    fn encode_asset_occlusion(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        scene: &Scene,
        draws: &[hiz::AssetDepthKey],
        pyramid: &wgpu::TextureView,
        viewport: [u32; 2],
    ) -> Option<wgpu::Buffer> {
        let compute = self.frustum.as_ref()?;
        // Bound the CPU work for instanced V1 draws as well as per-cluster V2 draws.
        if draws
            .iter()
            .map(|draw| u64::from(draw.range.end - draw.range.start))
            .sum::<u64>()
            > 16_384
        {
            return None;
        }
        let jobs: Vec<_> = draws
            .iter()
            .map(|draw| {
                let mesh = draw
                    .page
                    .and_then(|h| self.asset_pages.get(h))
                    .unwrap_or(&self.asset_manifests[&draw.reference].1);
                let mut job = [0; 12];
                job[8..11].copy_from_slice(&[
                    mesh.count,
                    draw.range.end - draw.range.start,
                    draw.range.start,
                ]);
                if draw.page.is_some() {
                    let local = draw.bounds.map(f32::from_bits);
                    let world = scene.instances()
                        [draw.range.start as usize..draw.range.end as usize]
                        .iter()
                        .map(|instance| spatial::world_bounds(local, instance))
                        .reduce(|a, b| {
                            let (a, b) = (a?, b?);
                            Some(std::array::from_fn(|i| {
                                if i < 3 {
                                    a[i].min(b[i])
                                } else {
                                    a[i].max(b[i])
                                }
                            }))
                        })
                        .flatten();
                    if let Some(world) = world {
                        let bits = world.map(f32::to_bits);
                        job[..3].copy_from_slice(&bits[..3]);
                        job[4..7].copy_from_slice(&bits[3..]);
                        job[11] = 1;
                    }
                }
                job
            })
            .collect();
        compute.encode_asset_hiz(
            &self.device,
            encoder,
            &self.camera,
            (pyramid, viewport),
            &jobs,
            self.gpu_timing.as_ref(),
        )
    }

    /// Starts opt-in GPU stage timing if pass timestamps were enabled on the device.
    pub fn set_gpu_timing(&mut self, enabled: bool) -> bool {
        self.gpu_timing_requested = enabled && self.ensure_gpu_timing();
        self.latest_gpu_timing = None;
        if !self.gpu_timing_requested && self.adaptive_quality.is_none() {
            self.gpu_timing = None;
        }
        self.gpu_timing_requested
    }

    fn ensure_gpu_timing(&mut self) -> bool {
        if self.gpu_timing.is_none() {
            self.gpu_timing = gpu_timing::GpuTiming::new(&self.device);
        }
        self.gpu_timing.is_some()
    }

    /// Targets measured GPU render work. None disables the controller and restores base settings.
    /// Returns false when disabled or when the device cannot provide timestamp samples.
    pub fn set_adaptive_quality(&mut self, target: Option<std::time::Duration>) -> bool {
        self.configure_adaptive_quality(target, std::time::Duration::ZERO)
    }

    fn configure_adaptive_quality(
        &mut self,
        target: Option<std::time::Duration>,
        min_interval: std::time::Duration,
    ) -> bool {
        self.adaptive_quality = target
            .filter(|target| !target.is_zero() && self.ensure_gpu_timing())
            .map(|target| adaptive_quality::AdaptiveQuality::new(target, min_interval));
        if self.adaptive_quality.is_none() && !self.gpu_timing_requested {
            self.gpu_timing = None;
        }
        self.adaptive_quality.is_some()
    }

    /// Enable the learned recovery gate. Disabling it restores the fixed-threshold policy.
    pub fn set_adaptive_quality_prediction(&mut self, enabled: bool) {
        if let Some(quality) = &mut self.adaptive_quality {
            quality.set_prediction(enabled);
        }
    }

    /// Toggle resolution scaling independently of the adaptive LOD and streaming limits.
    pub fn set_dynamic_resolution(&mut self, enabled: bool) {
        self.dynamic_resolution = enabled;
    }

    /// Color and depth dimensions used by the last rendered frame.
    pub fn rendered_size(&self) -> (u32, u32) {
        self.size
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn set_interaction_quality(&mut self, quality: native::InteractionQuality) {
        self.interaction_level = match quality {
            native::InteractionQuality::Settled => 0,
            native::InteractionQuality::Refining => 1,
            native::InteractionQuality::Interactive => 2,
        };
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn quality_profile(&self) -> QualityProfile {
        self.power_quality
            .as_ref()
            .map_or(QualityProfile::Standard, |power| power.profile())
    }

    fn quality_step(&self) -> adaptive_quality::QualityStep {
        let minimum = self.interaction_level;
        #[cfg(not(target_arch = "wasm32"))]
        let minimum = minimum.max(self.quality_profile().floor());

        self.adaptive_quality
            .as_ref()
            .map_or(Default::default(), |quality| quality.step())
            .max(adaptive_quality::QualityStep::interaction(minimum))
    }

    /// Limit optional geometry detail prefetch. Root bootstrap uses its original allowance.
    pub fn geometry_prefetch_budget(
        &self,
        base: streaming::RequestBudget,
    ) -> streaming::RequestBudget {
        self.quality_step().geometry_prefetch(base)
    }

    fn poll_gpu_timing(&mut self) {
        if let Some(timing) = self
            .gpu_timing
            .as_mut()
            .and_then(|gpu| gpu.take(&self.device, &self.queue))
        {
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(power) = &mut self.power_quality {
                power.observe(
                    std::time::Instant::now(),
                    timing.culling_ns + timing.drawing_ns + timing.hiz_build_ns,
                );
            }
            #[cfg(not(target_arch = "wasm32"))]
            let timing_matches_profile = self.quality_profile() == self.timing_profile;
            #[cfg(target_arch = "wasm32")]
            let timing_matches_profile = true;
            if !self.timing_interactive
                && timing_matches_profile
                && let Some(quality) = &mut self.adaptive_quality
            {
                quality.observe(timing);
            }
            if self.gpu_timing_requested {
                self.latest_gpu_timing = Some(timing);
            }
        }
    }

    /// Polls the latest sample without waiting. Frames during readback skip profiling.
    pub fn take_gpu_timing(&mut self) -> Option<GpuFrameTiming> {
        if !self.gpu_timing_requested {
            return None;
        }
        self.poll_gpu_timing();
        self.latest_gpu_timing.take()
    }

    /// Enables the optional UV mesh layer in the same color and depth pass.
    pub fn textured_scene(&mut self) -> &mut textured_scene::TexturedScene {
        self.textured.get_or_insert_with(|| {
            textured_scene::TexturedScene::new(
                &self.device,
                self.format,
                &self.pipeline.get_bind_group_layout(0),
            )
        })
    }

    pub fn frame_work(&self) -> FrameWork {
        self.frame_work
    }

    pub fn render(
        &mut self,
        scene: &Scene,
        target: &wgpu::TextureView,
        width: u32,
        height: u32,
        vp: &[f32; 16],
    ) {
        let mut work = FrameWork::default();
        if width == 0 || height == 0 {
            self.frame_work = work;
            return;
        }
        if self.adaptive_quality.is_some() {
            self.poll_gpu_timing();
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let floor = adaptive_quality::QualityStep::interaction(self.quality_profile().floor());
            if let Some(quality) = &mut self.adaptive_quality {
                quality.set_floor(floor);
            }
        }
        let quality = self.quality_step();
        #[cfg(target_arch = "wasm32")]
        let resolution = quality;
        #[cfg(not(target_arch = "wasm32"))]
        let resolution = self.quality_profile().resolution_step(quality);
        let [draw_width, draw_height] = if self.dynamic_resolution {
            resolution.render_size(width, height)
        } else {
            [width, height]
        };
        let scaled = [draw_width, draw_height] != [width, height];
        let scaled_view = if scaled {
            Some(
                self.render_scale
                    .get_or_insert_with(|| {
                        render_scale::RenderScale::new(&self.device, self.format)
                    })
                    .prepare(&self.device, self.format, [draw_width, draw_height])
                    .clone(),
            )
        } else {
            if let Some(scale) = &mut self.render_scale {
                scale.release_image();
            }
            None
        };
        let output_size = (width, height);
        let color_target = scaled_view.as_ref().unwrap_or(target);
        let (width, height) = (draw_width, draw_height);
        let lod_policy = CpuLodPolicy {
            max_error_pixels: (self.cpu_lod_policy.max_error_pixels * quality.lod_multiplier())
                .min(f32::MAX),
            ..self.cpu_lod_policy
        };
        if let Some(layer) = &mut self.textured {
            layer.prepare(
                &self.device,
                &self.queue,
                vp,
                width,
                height,
                quality,
                usize::from(self.interaction_level),
            );
        }
        let storage = if self.gather.is_some() || self.frustum.is_some() {
            wgpu::BufferUsages::STORAGE
        } else {
            wgpu::BufferUsages::empty()
        };
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let mut changed_ranges = Vec::new();
        if !scene.is_current(self.stamp.as_ref()) {
            let data = scene.instances();
            let reallocated = data.len() > self.capacity;
            if reallocated {
                self.capacity = data.len().next_power_of_two();
                self.instances = self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("instances"),
                    size: (self.capacity * std::mem::size_of::<Instance>()) as u64,
                    usage: wgpu::BufferUsages::VERTEX
                        | wgpu::BufferUsages::COPY_SRC
                        | wgpu::BufferUsages::COPY_DST
                        | storage,
                    mapped_at_creation: false,
                });
            }
            let updates = scene.instance_updates_since(self.stamp.as_ref(), reallocated);
            changed_ranges = updates.ranges;
            self.batches.sync(data, changed_ranges.iter().cloned());
            for range in &changed_ranges {
                work.instance_upload_slots += range.len();
                work.instance_upload_bytes += std::mem::size_of_val(&data[range.clone()]);
                self.queue.write_buffer(
                    &self.instances,
                    (range.start * std::mem::size_of::<Instance>()) as u64,
                    bytemuck::cast_slice(&data[range.clone()]),
                );
            }
            let banked = self.batches.requires_banks();
            if banked {
                for kind in 0..3 {
                    let len = self.batches.indices(kind).len();
                    let reallocated = len > self.bank_capacities[kind];
                    let full = reallocated || !self.banked;
                    if reallocated {
                        self.bank_capacities[kind] = len.next_power_of_two();
                        self.banks[kind] = self.device.create_buffer(&wgpu::BufferDescriptor {
                            label: Some("geometry instances"),
                            size: (self.bank_capacities[kind] * 80) as u64,
                            usage: wgpu::BufferUsages::VERTEX
                                | wgpu::BufferUsages::COPY_DST
                                | storage,
                            mapped_at_creation: false,
                        });
                    }
                    if let Some(gather) = &mut self.gather {
                        match self.gather_plans.prepare(
                            &self.device.limits(),
                            [self.instances.size(), self.banks[kind].size()],
                            &self.batches,
                            kind,
                            full,
                        ) {
                            gather::Prepared::Gather { plan, upload } => {
                                work.gather_dispatches += plan.dispatches.len();
                                let uploaded = gather.encode(
                                    &self.device,
                                    &self.queue,
                                    &mut encoder,
                                    kind,
                                    [&self.instances, &self.banks[kind]],
                                    (plan, upload),
                                );
                                work.gather_index_uploads += usize::from(uploaded);
                                work.gather_index_reuses += usize::from(!uploaded);
                            }
                            gather::Prepared::Copies(copies) => {
                                for copy in copies {
                                    work.bank_copies += 1;
                                    encoder.copy_buffer_to_buffer(
                                        &self.instances,
                                        (copy.source * 80) as u64,
                                        &self.banks[kind],
                                        (copy.destination * 80) as u64,
                                        (copy.count * 80) as u64,
                                    );
                                }
                            }
                        }
                    } else {
                        for copy in self.batches.copies(kind, full) {
                            work.bank_copies += 1;
                            encoder.copy_buffer_to_buffer(
                                &self.instances,
                                (copy.source * 80) as u64,
                                &self.banks[kind],
                                (copy.destination * 80) as u64,
                                (copy.count * 80) as u64,
                            );
                        }
                    }
                }
            }
            self.banked = banked;
            self.mesh_budget_dirty = true;
            self.count = data.len() as u32;
            self.stamp = Some(updates.stamp);
        }
        if self.mesh_budget_dirty
            && let Some(hiz) = &mut self.hiz
        {
            hiz.invalidate();
        }
        if self.mesh_budget_dirty {
            self.custom.sync(
                self.mesh_budget,
                self.device.limits().max_buffer_size,
                self.batches.geometry_draws().map(|(spec, _)| spec),
                |spec| MeshBuffers::new(&self.device, geometry::geometry(spec)),
            );
            self.mesh_budget_dirty = false;
        }
        let layout_changed = self.update_asset_views(scene);
        if layout_changed && let Some(hiz) = &mut self.hiz {
            hiz.invalidate();
        }
        self.cpu_lod.sync(
            scene.instances(),
            &self.asset_views,
            layout_changed,
            &changed_ranges,
            LodView {
                vp: *vp,
                width,
                height,
                policy: lod_policy,
            },
            |r| &self.asset_manifests[&r].0,
        );
        self.queue
            .write_buffer(&self.camera, 0, bytemuck::cast_slice(vp));
        let asset_camera = threex_core::visibility::BoundsView::new(vp, width, height);
        self.cut_cache.begin_visible(
            scene.asset_layout_stamp(),
            self.cpu_lod
                .draws
                .iter()
                .filter(|draw| self.asset_manifests[&draw.reference].0.is_hierarchical())
                .flat_map(|draw| {
                    let manifest = &self.asset_manifests[&draw.reference].0;
                    let cost = (u32::from(draw.want_detail) << 16) | manifest.page_count() as u32;
                    draw.range.clone().map(move |source| (source, cost))
                }),
        );
        let mut remaining_visits = self.hierarchy_view_visits;
        let mut cluster_candidates = Vec::new();
        let mut hierarchy_cuts = BTreeMap::new();
        for draw in &self.cpu_lod.draws {
            let (manifest, proxy) = &self.asset_manifests[&draw.reference];
            let Some(tree) = manifest.hierarchy() else {
                continue;
            };
            for source in draw.range.clone() {
                let model = scene.instances()[source as usize].model;
                let budget = asset_pages::HierarchyCutBudget {
                    max_visits: self.hierarchy_cut_budget.max_visits.min(remaining_visits),
                    max_draws: self.hierarchy_cut_budget.max_draws,
                };
                let nodes = tree.nodes();
                let use_gpu = self.gpu_culling
                    && self.cluster_lod.is_some()
                    && budget.max_visits > 0
                    && budget.max_draws <= 64
                    && cluster_candidates.len() + nodes.len() <= frustum::MAX_JOBS;
                let mut refinement = Vec::new();
                let view = cut_cache::CutView {
                    vp: *vp,
                    size: [width, height],
                    model,
                    policy: lod_policy,
                    root: draw.want_detail,
                    budget,
                };
                let error = |node: &threex_core::lod_hierarchy::LodNode| {
                    asset_camera.as_ref().map_or(f64::INFINITY, |v| {
                        v.assess(node.bounds, &model, node.error).error_pixels
                    })
                };
                let (selected, visited) = if use_gpu {
                    self.cut_cache.select_with_refinement(
                        source,
                        manifest,
                        &self.asset_pages,
                        view,
                        error,
                        Some(&mut refinement),
                    )
                } else {
                    self.cut_cache
                        .select(source, manifest, &self.asset_pages, view, error)
                };
                remaining_visits -= visited;
                let gpu = use_gpu.then(|| {
                    let first = cluster_candidates.len() as u32;
                    let end = first + nodes.len() as u32;
                    let mut siblings = vec![0; nodes.len()];
                    for node in nodes {
                        for pair in node.children.windows(2) {
                            siblings[pair[0]] = first + pair[1] as u32;
                        }
                    }
                    let mut refine = vec![false; nodes.len()];
                    for id in refinement {
                        refine[id] = true;
                    }
                    let pages: Vec<_> = nodes
                        .iter()
                        .map(|node| self.asset_pages.resident_handle(draw.reference, node.page))
                        .collect();
                    for (id, node) in nodes.iter().enumerate() {
                        let mesh = pages[id]
                            .and_then(|h| self.asset_pages.get(h))
                            .unwrap_or(proxy);
                        cluster_candidates.push([
                            mesh.count,
                            source,
                            first,
                            node.children
                                .first()
                                .map_or(0, |&child| first + child as u32),
                            siblings[id],
                            node.children.len() as u32,
                            u32::from(pages[id].is_some()),
                            u32::from(refine[id]),
                            budget.max_visits.min(nodes.len()) as u32,
                            budget.max_draws as u32,
                            end,
                            0,
                        ]);
                    }
                    // Keep the CPU cut's depth-first draw order, including equal-depth ties.
                    let mut stack = vec![0];
                    let mut ordered = Vec::with_capacity(nodes.len());
                    while let Some(id) = stack.pop() {
                        ordered.push((id, pages[id]));
                        stack.extend(nodes[id].children.iter().rev().copied());
                    }
                    (first, ordered)
                });
                hierarchy_cuts.insert(source, (selected, gpu));
            }
        }
        let cluster_args = self.cluster_lod.as_ref().and_then(|compute| {
            compute.encode(
                &self.device,
                &mut encoder,
                &cluster_candidates,
                self.gpu_timing.as_ref(),
            )
        });
        let primitive_cost =
            self.batches
                .geometry_draws()
                .fold(DrawCost::default(), |sum, (spec, range)| {
                    let triangles = u64::from(self.primitive_mesh(spec).count / 3);
                    asset_pages::primitive_ranges(
                        range,
                        &self.asset_views.excluded[spec.kind as usize],
                    )
                    .fold(sum, |sum, range| {
                        sum.add(
                            DrawCost {
                                clusters: 0,
                                triangles,
                            }
                            .scaled(u64::from(range.end - range.start)),
                        )
                    })
                });
        let mut asset_commands = Vec::new();
        const MAX_DEPTH_KEYS: usize = 4096;
        let collect_depth_key = self.gpu_culling && self.hiz_enabled;
        let mut depth_key = Vec::new();
        let mut depth_key_overflow = false;
        // Reserve root/proxy coverage for every visible registered asset instance.
        let minimum = self
            .cpu_lod
            .draws
            .iter()
            .fold(DrawCost::default(), |sum, draw| {
                let (manifest, proxy) = &self.asset_manifests[&draw.reference];
                let root = self.asset_pages.select(manifest, false);
                let mesh = root
                    .handle
                    .and_then(|h| self.asset_pages.get(h))
                    .unwrap_or(proxy);
                sum.add(
                    DrawCost {
                        clusters: 1,
                        triangles: u64::from(mesh.count / 3),
                    }
                    .scaled(u64::from(draw.range.end - draw.range.start)),
                )
            });
        let mut allowance = DrawAllowance::new(self.view_draw_budget, minimum.add(primitive_cost));
        // Primitive meshes have no coarser asset coverage; charge their submitted cost.
        allowance.admit(primitive_cost, primitive_cost, 0);
        for draw in &self.cpu_lod.draws {
            let (manifest, proxy) = &self.asset_manifests[&draw.reference];
            if manifest.is_hierarchical() {
                for source in draw.range.clone() {
                    let (mut selected, gpu) = hierarchy_cuts.remove(&source).unwrap();
                    let root = self.asset_pages.select(manifest, false);
                    let root_mesh = root
                        .handle
                        .and_then(|h| self.asset_pages.get(h))
                        .unwrap_or(proxy);
                    let baseline = DrawCost {
                        clusters: 1,
                        triangles: u64::from(root_mesh.count / 3),
                    };
                    let cost = selected.iter().fold(DrawCost::default(), |sum, p| {
                        let mesh = p
                            .handle
                            .and_then(|h| self.asset_pages.get(h))
                            .unwrap_or(proxy);
                        sum.add(DrawCost {
                            clusters: 1,
                            triangles: u64::from(mesh.count / 3),
                        })
                    });
                    let admitted = allowance.admit(baseline, cost, 1);
                    if !admitted {
                        selected.clear();
                        selected.push(root);
                    }
                    for page in &selected {
                        if collect_depth_key && depth_key.len() < MAX_DEPTH_KEYS {
                            depth_key.push(hiz::AssetDepthKey {
                                reference: draw.reference,
                                range: source..source + 1,
                                page: page.handle,
                                bounds: page.bounds.map(f32::to_bits),
                            });
                        } else if collect_depth_key {
                            depth_key_overflow = true;
                        }
                    }
                    if admitted && let (Some(_), Some((first, pages))) = (&cluster_args, gpu) {
                        for (i, handle) in pages {
                            if i != 0 && handle.is_none() {
                                continue;
                            }
                            asset_commands.push((
                                draw.reference,
                                source..source + 1,
                                handle,
                                Some((u64::from(first) + i as u64) * frustum::ARG_BYTES),
                            ));
                        }
                        continue;
                    }
                    for page in selected {
                        asset_commands.push((
                            draw.reference,
                            source..source + 1,
                            page.handle,
                            None,
                        ));
                    }
                }
                continue;
            }
            let mut selected = self.asset_pages.select_hierarchy(
                manifest,
                self.cpu_lod.hierarchy(draw.reference),
                draw.want_detail,
            );
            let count = u64::from(draw.range.end - draw.range.start);
            let root = self.asset_pages.select(manifest, false);
            let root_mesh = root
                .handle
                .and_then(|h| self.asset_pages.get(h))
                .unwrap_or(proxy);
            let candidate_mesh = selected
                .handle
                .and_then(|h| self.asset_pages.get(h))
                .unwrap_or(proxy);
            if !allowance.admit(
                DrawCost {
                    clusters: 1,
                    triangles: u64::from(root_mesh.count / 3),
                }
                .scaled(count),
                DrawCost {
                    clusters: 1,
                    triangles: u64::from(candidate_mesh.count / 3),
                }
                .scaled(count),
                count,
            ) {
                selected = root;
            }
            if collect_depth_key && depth_key.len() < MAX_DEPTH_KEYS {
                depth_key.push(hiz::AssetDepthKey {
                    reference: draw.reference,
                    range: draw.range.clone(),
                    page: selected.handle,
                    bounds: selected.bounds.map(f32::to_bits),
                });
            } else if collect_depth_key {
                depth_key_overflow = true;
            }
            asset_commands.push((draw.reference, draw.range.clone(), selected.handle, None));
        }
        // The asset depth key does not include independently registered UV meshes.
        let hiz_allowed = collect_depth_key
            && !depth_key_overflow
            && !self
                .textured
                .as_ref()
                .is_some_and(textured_scene::TexturedScene::has_meshes);
        let viewport = [width, height];
        let stamp = scene.stamp();
        let mut hiz_unchanged = false;
        let hiz_view = self.hiz.as_mut().and_then(|hiz| {
            hiz_unchanged = hiz_allowed && hiz.matches(&stamp, vp, viewport, &depth_key);
            if hiz_unchanged {
                hiz.view()
            } else {
                hiz.invalidate();
                None
            }
        });
        let build_hiz = hiz_allowed
            && hiz_view.is_none()
            && self
                .hiz
                .as_ref()
                .is_some_and(|hiz| hiz.should_build(hiz_unchanged));
        let asset_hiz_args = hiz_view.as_ref().and_then(|pyramid| {
            self.encode_asset_occlusion(&mut encoder, scene, &depth_key, pyramid, viewport)
        });
        let indirect: [Option<Vec<frustum::Dispatch>>; 3] = std::array::from_fn(|bank| {
            let compute = self.frustum.as_ref().filter(|_| self.gpu_culling)?;
            let mut jobs = Vec::new();
            for (spec, range) in self
                .batches
                .geometry_draws()
                .filter(|(spec, _)| spec.kind as usize == bank)
            {
                let indices = self.primitive_mesh(spec).count;
                for range in asset_pages::primitive_ranges(range, &self.asset_views.excluded[bank])
                {
                    for first in (range.start..range.end).step_by(frustum::BLOCK as usize) {
                        if jobs.len() == frustum::MAX_JOBS {
                            return None;
                        }
                        jobs.push([first, (range.end - first).min(frustum::BLOCK), indices, 0]);
                    }
                }
            }
            let instances = if self.banked {
                &self.banks[bank]
            } else {
                &self.instances
            };
            compute.encode(
                &self.device,
                &mut encoder,
                &self.camera,
                instances,
                &jobs,
                frustum::Options {
                    hiz: hiz_view.as_ref().map(|pyramid| (pyramid, viewport)),
                    timing: self.gpu_timing.as_ref(),
                },
            )
        });
        if self.size != (width, height) {
            self.depth = Some(self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("depth"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Depth32Float,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            }));
            self.size = (width, height);
        }
        let depth = self
            .depth
            .as_ref()
            .unwrap()
            .create_view(&Default::default());
        let transparent = self.textured.as_mut().is_some_and(|layer| {
            let active = layer.has_transparency();
            layer
                .transparency
                .prepare(&self.device, [width, height], active);
            active
        });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("opaque"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: color_target,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.025,
                            g: 0.035,
                            b: 0.05,
                            a: 1.,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &depth,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.),
                        store: if build_hiz || transparent {
                            wgpu::StoreOp::Store
                        } else {
                            wgpu::StoreOp::Discard
                        },
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: self.gpu_timing.as_ref().and_then(|timing| timing.render()),
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.bind, &[]);
            let mut indirect_cursors = [(0, 0); 3];

            for (spec, range) in self.batches.geometry_draws() {
                let kind = spec.kind;
                pass.set_vertex_buffer(
                    1,
                    if self.banked {
                        self.banks[kind as usize].slice(..)
                    } else {
                        self.instances.slice(..)
                    },
                );
                let geometry = self.primitive_mesh(spec);
                pass.set_vertex_buffer(0, geometry.vertices.slice(..));
                pass.set_index_buffer(geometry.indices.slice(..), geometry.format);
                for range in
                    asset_pages::primitive_ranges(range, &self.asset_views.excluded[kind as usize])
                {
                    let bank = kind as usize;
                    if let Some(dispatches) = &indirect[bank] {
                        let (dispatch_index, job_index) = &mut indirect_cursors[bank];
                        let mut remaining = range.end - range.start;
                        while remaining != 0 {
                            let dispatch = &dispatches[*dispatch_index];
                            pass.set_vertex_buffer(1, dispatch.visible.slice(..));
                            work.indirect_draws += 1;
                            pass.draw_indexed_indirect(
                                &dispatch.args,
                                *job_index as u64 * frustum::ARG_BYTES,
                            );
                            remaining -= dispatch.counts[*job_index];
                            *job_index += 1;
                            if *job_index == dispatch.counts.len() {
                                *dispatch_index += 1;
                                *job_index = 0;
                            }
                        }
                    } else {
                        work.direct_draws += 1;
                        pass.draw_indexed(0..geometry.count, 0, range);
                    }
                }
            }
            pass.set_vertex_buffer(1, self.instances.slice(..));
            if let Some(args) = &asset_hiz_args {
                for (i, draw) in depth_key.iter().enumerate() {
                    let mesh = draw
                        .page
                        .and_then(|h| self.asset_pages.get(h))
                        .unwrap_or(&self.asset_manifests[&draw.reference].1);
                    self.bind_asset_mesh(&mut pass, mesh);
                    work.indirect_draws += 1;
                    pass.draw_indexed_indirect(args, i as u64 * frustum::ARG_BYTES);
                }
            }
            for (reference, range, page, indirect_offset) in asset_commands
                .into_iter()
                .filter(|_| asset_hiz_args.is_none())
            {
                let mesh = page
                    .and_then(|h| self.asset_pages.get(h))
                    .unwrap_or(&self.asset_manifests[&reference].1);
                self.bind_asset_mesh(&mut pass, mesh);
                if let Some(offset) = indirect_offset {
                    work.indirect_draws += 1;
                    pass.draw_indexed_indirect(cluster_args.as_ref().unwrap(), offset);
                } else {
                    work.direct_draws += 1;
                    pass.draw_indexed(0..mesh.count, 0, range);
                }
            }
            if let Some(layer) = &self.textured {
                work.direct_draws += layer.draw(&mut pass, &self.bind, false);
            }
            if let Some(particles) = &mut self.particles {
                particles.draw(&self.queue, &mut pass, output_size);
                work.direct_draws += 1;
            }
            self.hierarchy_last_visits = self.hierarchy_view_visits - remaining_visits;
            self.view_draw_stats = allowance.stats();
        }
        if hiz_allowed
            && hiz_view.is_none()
            && let Some(hiz) = &mut self.hiz
        {
            let hiz_built = build_hiz
                && hiz.build(
                    &self.device,
                    &mut encoder,
                    &depth,
                    viewport,
                    self.gpu_timing.as_ref(),
                );
            hiz.remember(stamp, vp, viewport, depth_key, hiz_built);
        }
        if transparent {
            let layer = self.textured.as_ref().unwrap();
            {
                let mut pass = layer.transparency.accumulate(&mut encoder, &depth);
                work.direct_draws += layer.draw(&mut pass, &self.bind, true);
            }
            layer.transparency.composite(&mut encoder, color_target);
        }
        if scaled {
            self.render_scale.as_ref().unwrap().present(
                &mut encoder,
                target,
                self.gpu_timing.as_ref(),
            );
        }
        self.queue.submit([encoder.finish()]);
        self.frame_work = work;
        if let Some(timing) = &mut self.gpu_timing
            && timing.submitted(&self.queue)
        {
            self.timing_interactive = self.interaction_level != 0;
            #[cfg(not(target_arch = "wasm32"))]
            {
                self.timing_profile = self.quality_profile();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn shader_is_valid() {
        let module = naga::front::wgsl::parse_str(include_str!("cube.wgsl")).unwrap();
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        )
        .validate(&module)
        .unwrap();
    }
    #[test]
    #[ignore = "Requires an accessible Metal/WebGPU adapter"]
    fn native_gpu_pipeline_and_draw() {
        pollster::block_on(async {
            let instance = wgpu::Instance::default();
            let adapter = instance
                .request_adapter(&Default::default())
                .await
                .expect("GPU adapter");
            let (device, queue) = adapter
                .request_device(&wgpu::DeviceDescriptor {
                    required_features: wgpu::Features::INDIRECT_FIRST_INSTANCE,
                    required_limits: wgpu::Limits {
                        max_storage_buffer_binding_size: 2560,
                        ..Default::default()
                    },
                    ..Default::default()
                })
                .await
                .unwrap();
            device.push_error_scope(wgpu::ErrorFilter::Validation);
            let mut renderer = super::Renderer::new(device, queue, wgpu::TextureFormat::Rgba8Unorm);
            assert!(renderer.set_gpu_culling(true));
            assert!(renderer.set_hiz_occlusion(true));
            let target = renderer.device.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d {
                    width: 32,
                    height: 32,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            let mut scene = threex_core::Scene::default();
            let mut commands = [0u8; 128];
            commands[0..4].copy_from_slice(&1u32.to_le_bytes());
            commands[4..8].copy_from_slice(&1u32.to_le_bytes());
            commands[64..68].copy_from_slice(&2u32.to_le_bytes());
            commands[68..72].copy_from_slice(&1u32.to_le_bytes());
            for offset in [96, 100, 104, 108, 112, 116] {
                commands[offset..offset + 4].copy_from_slice(&1f32.to_le_bytes());
            }
            commands[120..124].copy_from_slice(&3u32.to_le_bytes());
            scene.apply(&commands).unwrap();
            let vp: [f32; 16] = bytemuck::cast(threex_core::identity());
            renderer.render(
                &scene,
                &target.create_view(&Default::default()),
                32,
                32,
                &vp,
            );
            assert_eq!(renderer.count, 1);
            for (id, flags) in [
                (2u32, 7u32),
                (3, 11),
                (4, 7 | (7 << 4) | (9 << 13)),
                (5, 11 | (256 << 4) | (256 << 13)),
            ] {
                let mut extra = commands;
                extra[4..8].copy_from_slice(&id.to_le_bytes());
                extra[68..72].copy_from_slice(&id.to_le_bytes());
                extra[120..124].copy_from_slice(&flags.to_le_bytes());
                scene.apply(&extra).unwrap();
            }
            renderer.render(
                &scene,
                &target.create_view(&Default::default()),
                32,
                32,
                &vp,
            );
            assert_eq!(renderer.count, 5);
            assert_eq!(renderer.mesh_budget_status().resident_meshes, 2);
            let largest =
                threex_core::GeometrySpec::new(threex_core::GeometryKind::Sphere, [256, 256])
                    .unwrap();
            assert_eq!(
                renderer.custom.get(&largest).unwrap().format,
                wgpu::IndexFormat::Uint32
            );
            let handle = renderer.custom_mesh_handle(largest).unwrap();
            assert!(renderer.is_custom_mesh_resident(handle));
            let revisions: Vec<_> = (0..3).map(|k| renderer.batches.revision(k)).collect();
            renderer.set_mesh_budget(super::MeshBudget {
                max_bytes: 0,
                max_meshes: 0,
            });
            renderer.render(
                &scene,
                &target.create_view(&Default::default()),
                32,
                32,
                &vp,
            );
            assert_eq!(renderer.mesh_budget_status().resident_meshes, 0);
            assert!(!renderer.is_custom_mesh_resident(handle));
            assert!(renderer.custom_mesh_handle(largest).is_none());
            assert_eq!(renderer.mesh_budget_status().fallback.len(), 2);
            assert_eq!(
                revisions,
                (0..3)
                    .map(|k| renderer.batches.revision(k))
                    .collect::<Vec<_>>()
            );
            renderer.set_mesh_budget(super::MeshBudget::default());
            renderer.render(
                &scene,
                &target.create_view(&Default::default()),
                32,
                32,
                &vp,
            );
            assert_eq!(renderer.mesh_budget_status().resident_meshes, 2);
            assert_ne!(renderer.custom_mesh_handle(largest), Some(handle));
            assert!(!renderer.is_custom_mesh_resident(handle));
            assert_eq!(renderer.batches.draws().count(), 3);
            let (manifest, payload) = crate::asset_pages::tests::fixture();
            let doc = crate::asset_pages::tests::document(manifest.reference());
            renderer.set_asset_page_budget(0, 0);
            assert_eq!(
                renderer.request_asset_page(&doc, 1, manifest.clone(), 0),
                Err(super::PageFailure::Capacity)
            );
            renderer.render(
                doc.scene(),
                &target.create_view(&Default::default()),
                32,
                32,
                &vp,
            );
            assert_eq!(renderer.asset_views.draws.len(), 1);
            assert_eq!(
                renderer.asset_pages.select(&manifest, true).lod,
                crate::asset_pages::Lod::BoundsProxy
            );
            let revisions: Vec<_> = (0..3).map(|k| renderer.batches.revision(k)).collect();
            renderer.set_asset_page_budget(48, 1);
            let super::PageAdmission::Load(request) = renderer
                .request_asset_page(&doc, 1, manifest.clone(), 0)
                .unwrap()
            else {
                panic!()
            };
            renderer
                .complete_asset_page(
                    &doc,
                    request,
                    Ok(manifest.decode_page(0, payload[0].clone()).unwrap()),
                )
                .unwrap();
            renderer.render(
                doc.scene(),
                &target.create_view(&Default::default()),
                32,
                32,
                &vp,
            );
            assert_eq!(
                renderer.asset_pages.select(&manifest, true).lod,
                crate::asset_pages::Lod::Root
            );
            assert_eq!(renderer.asset_page_status().resident_bytes, 48);
            assert_eq!(
                revisions,
                (0..3)
                    .map(|k| renderer.batches.revision(k))
                    .collect::<Vec<_>>()
            );
            assert_eq!(
                renderer.request_asset_page(&doc, 1, manifest.clone(), 1),
                Err(super::PageFailure::Capacity)
            );
            renderer.set_asset_page_budget(168, 2);
            let super::PageAdmission::Load(request) = renderer
                .request_asset_page(&doc, 1, manifest.clone(), 0)
                .unwrap()
            else {
                panic!()
            };
            renderer
                .complete_asset_page(
                    &doc,
                    request,
                    Ok(manifest.decode_page(0, payload[0].clone()).unwrap()),
                )
                .unwrap();
            let super::PageAdmission::Load(request) = renderer
                .request_asset_page(&doc, 1, manifest.clone(), 1)
                .unwrap()
            else {
                panic!()
            };
            renderer
                .complete_asset_page(
                    &doc,
                    request,
                    Ok(manifest.decode_page(1, payload[1].clone()).unwrap()),
                )
                .unwrap();
            renderer.render(
                doc.scene(),
                &target.create_view(&Default::default()),
                32,
                32,
                &vp,
            );
            assert_eq!(
                renderer.asset_pages.select(&manifest, true).lod,
                crate::asset_pages::Lod::Detail
            );
            let mut offscreen = vp;
            offscreen[12] = 10.;
            renderer.render(
                doc.scene(),
                &target.create_view(&Default::default()),
                32,
                32,
                &offscreen,
            );
            assert_eq!(renderer.cpu_lod_status().culled, 1);
            assert!(renderer.cpu_lod.draws.is_empty());
            renderer.render(
                doc.scene(),
                &target.create_view(&Default::default()),
                32,
                32,
                &vp,
            );
            assert_eq!(renderer.cpu_lod_status().visible, 1);
            renderer.render(
                doc.scene(),
                &target.create_view(&Default::default()),
                32,
                32,
                &vp,
            );
            assert_eq!(renderer.cpu_lod_status().bounds_tests, 0);
            renderer.evict_asset_detail(manifest.reference());
            renderer.render(
                doc.scene(),
                &target.create_view(&Default::default()),
                32,
                32,
                &vp,
            );
            assert_eq!(
                renderer.asset_pages.select(&manifest, true).lod,
                crate::asset_pages::Lod::Root
            );
            renderer.clear_assets();
            renderer.render(
                doc.scene(),
                &target.create_view(&Default::default()),
                32,
                32,
                &vp,
            );
            assert!(renderer.asset_views.draws.is_empty());
            let (manifest, payload) = crate::asset_pages::hierarchy_tests::fixture();
            let doc = crate::asset_pages::tests::document(manifest.reference());
            renderer.set_asset_page_budget(1024 * 1024, 16);
            for node in [0u32, 1, 4, 2, 3, 5, 6] {
                let super::PageAdmission::Load(request) = renderer
                    .request_asset_page(&doc, 1, manifest.clone(), node)
                    .unwrap()
                else {
                    panic!()
                };
                renderer
                    .complete_asset_page(
                        &doc,
                        request,
                        Ok(manifest
                            .decode_page(node, payload[node as usize].clone())
                            .unwrap()),
                    )
                    .unwrap();
                renderer.render(
                    doc.scene(),
                    &target.create_view(&Default::default()),
                    32,
                    32,
                    &vp,
                );
            }
            assert_eq!(
                renderer
                    .asset_pages
                    .select_cut(&manifest, Default::default(), |_, _| true)
                    .len(),
                4
            );
            renderer
                .set_hierarchy_cut_budget(super::asset_pages::HierarchyCutBudget {
                    max_visits: 1,
                    max_draws: 1,
                })
                .unwrap();
            renderer.render(
                doc.scene(),
                &target.create_view(&Default::default()),
                32,
                32,
                &vp,
            );
            renderer.evict_asset_detail(manifest.reference());
            renderer.render(
                doc.scene(),
                &target.create_view(&Default::default()),
                32,
                32,
                &vp,
            );
            let (manifest, payload) =
                crate::asset_pages::hierarchy_tests::fixture_with_leaf_size(4);
            renderer
                .set_hierarchy_cut_budget(Default::default())
                .unwrap();
            renderer.clear_assets();
            let document = crate::asset_pages::tests::document(manifest.reference());
            for node in 0..3 {
                let super::PageAdmission::Load(request) = renderer
                    .request_asset_page(&document, 1, manifest.clone(), node)
                    .unwrap()
                else {
                    panic!()
                };
                renderer
                    .complete_asset_page(
                        &document,
                        request,
                        Ok(manifest
                            .decode_page(node, payload[node as usize].clone())
                            .unwrap()),
                    )
                    .unwrap();
                renderer.render(
                    document.scene(),
                    &target.create_view(&Default::default()),
                    32,
                    32,
                    &vp,
                );
            }
            renderer.evict_asset_detail(manifest.reference());
            renderer.render(
                document.scene(),
                &target.create_view(&Default::default()),
                32,
                32,
                &vp,
            );
            let mut mixed = threex_core::Scene::default();
            for id in 1u32..=160 {
                let mut extra = commands;
                extra[4..8].copy_from_slice(&id.to_le_bytes());
                extra[68..72].copy_from_slice(&id.to_le_bytes());
                let flags = if id % 2 == 0 { 3u32 } else { 7u32 };
                extra[120..124].copy_from_slice(&flags.to_le_bytes());
                mixed.apply(&extra).unwrap();
            }
            let target_view = target.create_view(&Default::default());
            renderer.render(&mixed, &target_view, 32, 32, &vp);
            let mut edit = commands[64..].to_vec();
            edit[56..60].copy_from_slice(&7u32.to_le_bytes());
            edit[8..12].copy_from_slice(&10f32.to_le_bytes());
            mixed.apply(&edit).unwrap();
            let revision = renderer.batches.revision(0);
            renderer.render(&mixed, &target_view, 32, 32, &vp);
            assert_eq!(renderer.batches.revision(0), revision);
            assert_eq!(renderer.batches.transfer_count(1, false), 1);
            assert!(matches!(
                renderer.gather_plans.prepare(
                    &renderer.device.limits(),
                    [renderer.instances.size(), renderer.banks[0].size()],
                    &renderer.batches,
                    0,
                    true,
                ),
                super::gather::Prepared::Gather { upload: false, .. }
            ));
            renderer.set_gpu_culling(false);
            renderer.render(&mixed, &target_view, 32, 32, &vp);
            assert!(renderer.device.pop_error_scope().await.is_none());

            // Compute is supported, but one aligned storage window cannot fit.
            let (device, queue) = adapter
                .request_device(&wgpu::DeviceDescriptor {
                    required_features: wgpu::Features::INDIRECT_FIRST_INSTANCE,
                    required_limits: wgpu::Limits {
                        max_storage_buffer_binding_size: 80,
                        ..Default::default()
                    },
                    ..Default::default()
                })
                .await
                .unwrap();
            assert_eq!(super::gather::window_slots(&device.limits()), 0);
            device.push_error_scope(wgpu::ErrorFilter::Validation);
            let mut fallback = super::Renderer::new(device, queue, wgpu::TextureFormat::Rgba8Unorm);
            assert!(fallback.set_gpu_culling(true));
            let fallback_target = fallback.device.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d {
                    width: 32,
                    height: 32,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            fallback.render(
                &mixed,
                &fallback_target.create_view(&Default::default()),
                32,
                32,
                &vp,
            );
            assert!(fallback.device.pop_error_scope().await.is_none());
        });
    }
}

pub mod texture_mips;
