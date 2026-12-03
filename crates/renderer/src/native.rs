//! Native targets remain in Rust. The worker borrows its authoritative Scene only for a frame.
use crate::asset_pages::{PageAdmission, PageFailure};
use crate::{Renderer, textured_scene::NativeMipRequest};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
};
use threex_core::texture_mips::MipError;
use threex_core::{
    Document, Scene,
    asset_pages::{AssetManifest, ValidatedPage},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SurfaceHandle {
    pub id: u64,
    pub generation: u64,
}
/// Transient quality floor supplied by the on-demand view scheduler.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InteractionQuality {
    #[default]
    Settled,
    Refining,
    Interactive,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SurfaceOp {
    Resize {
        width: u32,
        height: u32,
    },
    Suspend,
    Resume,
    Detach,
    /// IEEE float bits keep the transport envelope exactly comparable, including rejection of NaN.
    Draw {
        camera: [u32; 16],
    },
    DrawWithQuality {
        camera: [u32; 16],
        quality: InteractionQuality,
    },
}
impl SurfaceOp {
    pub fn is_draw(&self) -> bool {
        matches!(self, Self::Draw { .. } | Self::DrawWithQuality { .. })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SurfaceRequest {
    pub handle: SurfaceHandle,
    pub op: SurfaceOp,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurfaceFailure {
    Stale,
    Capacity,
    InvalidSize,
    InvalidCamera,
    Unavailable,
    DeviceLost,
    OutOfMemory,
    Poisoned,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameStatus {
    Presented,
    Suspended,
    Timeout,
    Reconfigure,
    Detached,
    Ready,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcquireFailure {
    Lost,
    Outdated,
    Timeout,
    DeviceLost,
    OutOfMemory,
    Other,
}
/// Small outcome after guarded page upload or fallback selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AssetDelivery {
    pub changed: bool,
    pub ready: bool,
    pub failure: Option<PageFailure>,
}
/// A backend owns the surface and renderer, never a Document or Scene clone.
pub trait SurfaceBackend: Send {
    /// Polls completion of previously submitted GPU work after surface removal.
    fn asset_retirement(&self) -> Option<Box<dyn Fn() -> bool + Send>> {
        None
    }

    /// Logical bytes reserved by this backend's asset page pool.
    fn asset_references(&self) -> Vec<threex_core::AssetRef> {
        Vec::new()
    }

    fn asset_page_bytes(&self) -> u64 {
        0
    }

    fn asset_registration_bytes(&self) -> u64 {
        0
    }
    fn new_asset_registration_bytes(&self, _manifest: &AssetManifest) -> u64 {
        0
    }
    fn asset_resident(&self, _reference: threex_core::AssetRef, _page: u32) -> bool {
        false
    }
    fn upload_asset(
        &mut self,
        _document: &Document,
        _entity: u32,
        _manifest: AssetManifest,
        _level: u32,
        _page: Result<ValidatedPage, PageFailure>,
    ) -> Result<AssetDelivery, SurfaceFailure> {
        Err(SurfaceFailure::Unavailable)
    }

    fn sync_document_textures(&mut self, _document: &Document) {}
    fn take_document_mips(&mut self) -> Vec<NativeMipRequest> {
        Vec::new()
    }
    fn complete_document_mip(
        &mut self,
        _document: &Document,
        _request: NativeMipRequest,
        _bytes: Result<&[u8], MipError>,
    ) -> bool {
        false
    }

    fn configure(&mut self, width: u32, height: u32) -> Result<(), SurfaceFailure>;
    fn geometry_prefetch_budget(
        &self,
        base: crate::streaming::RequestBudget,
    ) -> crate::streaming::RequestBudget {
        base
    }
    fn supports_interaction_quality(&self) -> bool {
        false
    }
    fn draw_with_quality(
        &mut self,
        scene: &Scene,
        camera: &[f32; 16],
        _quality: InteractionQuality,
    ) -> Result<(), AcquireFailure> {
        self.draw(scene, camera)
    }
    fn draw(&mut self, scene: &Scene, camera: &[f32; 16]) -> Result<(), AcquireFailure>;
}
struct Target {
    generation: u64,
    size: (u32, u32),
    suspended: bool,
    failed: Option<SurfaceFailure>,
    backend: Box<dyn SurfaceBackend>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AssetMemoryStatus {
    pub limit_bytes: u64,
    pub cpu_reserved_bytes: u64,
    pub gpu_page_bytes: u64,
    pub registration_bytes: u64,
    pub retiring_bytes: u64,
}
struct Targets {
    next: u64,
    memory: AssetMemoryStatus,
    entries: BTreeMap<u64, Target>,
    retiring: Vec<RetiredAssets>,
}
struct RetiredAssets {
    bytes: u64,
    complete: Box<dyn Fn() -> bool + Send>,
    references: Vec<threex_core::AssetRef>,
}

impl AssetMemoryStatus {
    fn total_bytes(self) -> u64 {
        self.cpu_reserved_bytes
            .saturating_add(self.gpu_page_bytes)
            .saturating_add(self.registration_bytes)
            .saturating_add(self.retiring_bytes)
    }
}
impl Default for Targets {
    fn default() -> Self {
        Self {
            next: 0,
            memory: AssetMemoryStatus {
                limit_bytes: 128 * 1024 * 1024,
                cpu_reserved_bytes: 0,
                gpu_page_bytes: 0,
                registration_bytes: 0,
                retiring_bytes: 0,
            },
            entries: BTreeMap::new(),
            retiring: Vec::new(),
        }
    }
}
impl Targets {
    fn retire(&mut self, target: Target) {
        let bytes = target
            .backend
            .asset_page_bytes()
            .saturating_add(target.backend.asset_registration_bytes());
        if bytes > 0
            && let Some(complete) = target.backend.asset_retirement()
        {
            self.retiring.push(RetiredAssets {
                bytes,
                complete,
                references: target.backend.asset_references(),
            });
        }
    }

    fn memory_status(&mut self) -> AssetMemoryStatus {
        self.retiring.retain(|entry| !(entry.complete)());

        AssetMemoryStatus {
            gpu_page_bytes: self.entries.values().fold(0u64, |sum, target| {
                sum.saturating_add(target.backend.asset_page_bytes())
            }),
            registration_bytes: self.entries.values().fold(0u64, |sum, target| {
                sum.saturating_add(target.backend.asset_registration_bytes())
            }),
            retiring_bytes: self
                .retiring
                .iter()
                .fold(0u64, |sum, entry| sum.saturating_add(entry.bytes)),
            ..self.memory
        }
    }
}
/// Shared control registry; only the worker's ordered render command receives a Scene reference.
type SceneWake = Arc<dyn Fn() + Send + Sync>;
type AssetWake = Arc<dyn Fn(SurfaceHandle) + Send + Sync>;
#[derive(Clone, Default)]
pub struct NativeSurfaces(
    Arc<Mutex<Targets>>,
    Arc<Mutex<Option<SceneWake>>>,
    Arc<Mutex<Option<AssetWake>>>,
);
impl NativeSurfaces {
    pub fn asset_memory_status(&self) -> Result<AssetMemoryStatus, SurfaceFailure> {
        Ok(self
            .0
            .lock()
            .map_err(|_| SurfaceFailure::Poisoned)?
            .memory_status())
    }

    pub fn set_asset_memory_budget(&self, limit_bytes: u64) -> Result<(), SurfaceFailure> {
        let mut targets = self.0.lock().map_err(|_| SurfaceFailure::Poisoned)?;
        let usage = targets.memory_status();
        if usage.total_bytes() > limit_bytes {
            return Err(SurfaceFailure::Capacity);
        }
        targets.memory.limit_bytes = limit_bytes;
        Ok(())
    }

    /// Reserve capacity for the CPU asset loader before starting its lanes.
    pub fn reserve_asset_loader_memory(&self, bytes: u64) -> Result<(), SurfaceFailure> {
        let mut targets = self.0.lock().map_err(|_| SurfaceFailure::Poisoned)?;
        let usage = targets.memory_status();
        if bytes
            .saturating_add(usage.gpu_page_bytes)
            .saturating_add(usage.registration_bytes)
            .saturating_add(usage.retiring_bytes)
            > usage.limit_bytes
        {
            return Err(SurfaceFailure::Capacity);
        }
        targets.memory.cpu_reserved_bytes = bytes;
        Ok(())
    }

    pub fn set_asset_waker(&self, wake: AssetWake) {
        if let Ok(mut signal) = self.2.lock() {
            *signal = Some(wake);
        }
    }
    pub fn asset_changed(&self, handle: SurfaceHandle) {
        let wake = self.2.lock().ok().and_then(|s| s.clone());
        if let Some(wake) = wake {
            wake(handle);
        } else {
            self.scene_changed();
        }
    }
    pub fn asset_resident(
        &self,
        handle: SurfaceHandle,
        reference: threex_core::AssetRef,
        page: u32,
    ) -> bool {
        self.0
            .lock()
            .ok()
            .and_then(|targets| {
                targets
                    .entries
                    .get(&handle.id)
                    .filter(|t| {
                        t.generation == handle.generation && !t.suspended && t.failed.is_none()
                    })
                    .map(|t| t.backend.asset_resident(reference, page))
            })
            .unwrap_or(false)
    }
    pub fn upload_asset(
        &self,
        document: &Document,
        handle: SurfaceHandle,
        entity: u32,
        manifest: AssetManifest,
        level: u32,
        page: Result<ValidatedPage, PageFailure>,
    ) -> Result<AssetDelivery, SurfaceFailure> {
        let mut targets = self.0.lock().map_err(|_| SurfaceFailure::Poisoned)?;
        let usage = targets.memory_status();
        let target = targets
            .entries
            .get_mut(&handle.id)
            .filter(|t| t.generation == handle.generation)
            .ok_or(SurfaceFailure::Stale)?;
        if let Some(failure) = target.failed {
            return Err(failure);
        }
        let registration = target.backend.new_asset_registration_bytes(&manifest);
        let registered_total = usage.total_bytes().saturating_add(registration);
        if registered_total > usage.limit_bytes {
            return Ok(AssetDelivery {
                changed: false,
                ready: false,
                failure: Some(PageFailure::Capacity),
            });
        }
        let page = page.and_then(|page| {
            if target.backend.asset_resident(manifest.reference(), level)
                || registered_total.saturating_add(page.gpu_bytes()) <= usage.limit_bytes
            {
                Ok(page)
            } else {
                Err(PageFailure::Capacity)
            }
        });
        let result = target
            .backend
            .upload_asset(document, entity, manifest, level, page);
        if let Err(error @ (SurfaceFailure::DeviceLost | SurfaceFailure::OutOfMemory)) = result {
            target.failed = Some(error);
        }
        result
    }

    pub fn supports_interaction_quality(&self, handle: SurfaceHandle) -> bool {
        self.0.lock().ok().is_some_and(|targets| {
            targets.entries.get(&handle.id).is_some_and(|t| {
                t.generation == handle.generation && t.backend.supports_interaction_quality()
            })
        })
    }

    pub fn geometry_prefetch_budget(
        &self,
        handle: SurfaceHandle,
        base: crate::streaming::RequestBudget,
    ) -> crate::streaming::RequestBudget {
        self.0
            .lock()
            .ok()
            .and_then(|targets| {
                let target = targets.entries.get(&handle.id)?;
                (target.generation == handle.generation)
                    .then(|| target.backend.geometry_prefetch_budget(base))
            })
            .unwrap_or(base)
    }

    /// References held by active surfaces and by GPU submissions awaiting retirement.
    pub fn retained_asset_revisions(&self) -> Result<Vec<threex_core::AssetRef>, SurfaceFailure> {
        let mut targets = self.0.lock().map_err(|_| SurfaceFailure::Poisoned)?;
        targets.retiring.retain(|entry| !(entry.complete)());
        Ok(targets
            .entries
            .values()
            .flat_map(|target| target.backend.asset_references())
            .chain(
                targets
                    .retiring
                    .iter()
                    .flat_map(|entry| entry.references.iter().copied()),
            )
            .collect())
    }

    pub fn size(&self, handle: SurfaceHandle) -> Result<(u32, u32), SurfaceFailure> {
        let targets = self.0.lock().map_err(|_| SurfaceFailure::Poisoned)?;
        targets
            .entries
            .get(&handle.id)
            .filter(|v| v.generation == handle.generation)
            .map(|v| v.size)
            .ok_or(SurfaceFailure::Stale)
    }
    pub fn set_scene_waker(&self, wake: SceneWake) {
        if let Ok(mut signal) = self.1.lock() {
            *signal = Some(wake);
        }
    }
    /// Called only after durable publication, without holding the GPU registry lock.
    pub fn scene_changed(&self) {
        let wake = self.1.lock().ok().and_then(|s| s.clone());
        if let Some(wake) = wake {
            wake();
        }
    }

    /// Prepare/configure before replacing the old target, preserving it on a failed attachment.
    /// Call on the platform's required native event-loop thread. IDs are trusted Rust view identities.
    pub fn attach(
        &self,
        id: u64,
        mut backend: Box<dyn SurfaceBackend>,
        width: u32,
        height: u32,
    ) -> Result<SurfaceHandle, SurfaceFailure> {
        let mut targets = self.0.lock().map_err(|_| SurfaceFailure::Poisoned)?;
        if id == 0 || (!targets.entries.contains_key(&id) && targets.entries.len() >= 16) {
            return Err(SurfaceFailure::Capacity);
        }
        let usage = targets.memory_status();
        if usage
            .total_bytes()
            .saturating_add(backend.asset_page_bytes())
            .saturating_add(backend.asset_registration_bytes())
            > usage.limit_bytes
        {
            return Err(SurfaceFailure::Capacity);
        }
        let generation = targets
            .next
            .checked_add(1)
            .ok_or(SurfaceFailure::Capacity)?;
        if width > 0 && height > 0 {
            backend.configure(width, height)?;
        }
        if let Some(old) = targets.entries.insert(
            id,
            Target {
                generation,
                size: (width, height),
                suspended: false,
                failed: None,
                backend,
            },
        ) {
            targets.retire(old);
        }
        targets.next = generation;
        Ok(SurfaceHandle { id, generation })
    }
    pub fn sync_document_textures(&self, handle: SurfaceHandle, document: &Document) {
        if let Ok(mut targets) = self.0.lock()
            && let Some(target) = targets
                .entries
                .get_mut(&handle.id)
                .filter(|t| t.generation == handle.generation)
        {
            target.backend.sync_document_textures(document);
        }
    }

    pub fn take_document_mips(&self, handle: SurfaceHandle) -> Vec<NativeMipRequest> {
        self.0
            .lock()
            .ok()
            .and_then(|mut targets| {
                targets
                    .entries
                    .get_mut(&handle.id)
                    .filter(|t| t.generation == handle.generation)
                    .map(|t| t.backend.take_document_mips())
            })
            .unwrap_or_default()
    }

    pub fn complete_document_mip(
        &self,
        handle: SurfaceHandle,
        document: &Document,
        request: NativeMipRequest,
        bytes: Result<&[u8], MipError>,
    ) -> bool {
        self.0.lock().ok().is_some_and(|mut targets| {
            targets
                .entries
                .get_mut(&handle.id)
                .filter(|t| t.generation == handle.generation)
                .is_some_and(|t| t.backend.complete_document_mip(document, request, bytes))
        })
    }

    pub fn execute(
        &self,
        scene: &Scene,
        request: &SurfaceRequest,
    ) -> Result<FrameStatus, SurfaceFailure> {
        let mut targets = self.0.lock().map_err(|_| SurfaceFailure::Poisoned)?;
        let target = targets
            .entries
            .get_mut(&request.handle.id)
            .filter(|t| t.generation == request.handle.generation)
            .ok_or(SurfaceFailure::Stale)?;
        if matches!(request.op, SurfaceOp::Detach) {
            let removed = targets.entries.remove(&request.handle.id).unwrap();
            targets.retire(removed);
            return Ok(FrameStatus::Detached);
        }
        if let Some(failure) = target.failed {
            return Err(failure);
        }
        match request.op {
            SurfaceOp::Resize { width, height } => {
                if width > 0 && height > 0 && !target.suspended {
                    target.backend.configure(width, height)?;
                }
                target.size = (width, height);
                Ok(if width == 0 || height == 0 || target.suspended {
                    FrameStatus::Suspended
                } else {
                    FrameStatus::Ready
                })
            }
            SurfaceOp::Suspend => {
                target.suspended = true;
                Ok(FrameStatus::Suspended)
            }
            SurfaceOp::Resume => {
                if target.size.0 > 0 && target.size.1 > 0 {
                    target.backend.configure(target.size.0, target.size.1)?;
                }
                target.suspended = false;
                Ok(if target.size.0 == 0 || target.size.1 == 0 {
                    FrameStatus::Suspended
                } else {
                    FrameStatus::Ready
                })
            }
            SurfaceOp::Draw { camera } | SurfaceOp::DrawWithQuality { camera, .. } => {
                let quality = match request.op {
                    SurfaceOp::DrawWithQuality { quality, .. } => quality,
                    _ => InteractionQuality::Settled,
                };
                let camera = camera.map(f32::from_bits);
                if !camera.iter().all(|v| v.is_finite()) {
                    return Err(SurfaceFailure::InvalidCamera);
                }
                if target.suspended || target.size.0 == 0 || target.size.1 == 0 {
                    return Ok(FrameStatus::Suspended);
                }
                for attempt in 0..2 {
                    match target.backend.draw_with_quality(scene, &camera, quality) {
                        Ok(()) => return Ok(FrameStatus::Presented),
                        Err(AcquireFailure::Lost | AcquireFailure::Outdated) => {
                            if attempt == 1 {
                                return Ok(FrameStatus::Reconfigure);
                            }
                            target.backend.configure(target.size.0, target.size.1)?;
                        }
                        Err(AcquireFailure::Timeout) => return Ok(FrameStatus::Timeout),
                        Err(AcquireFailure::Other) => return Err(SurfaceFailure::Unavailable),
                        Err(AcquireFailure::DeviceLost) => {
                            target.failed = Some(SurfaceFailure::DeviceLost);
                            return Err(SurfaceFailure::DeviceLost);
                        }
                        Err(AcquireFailure::OutOfMemory) => {
                            target.failed = Some(SurfaceFailure::OutOfMemory);
                            return Err(SurfaceFailure::OutOfMemory);
                        }
                    }
                }
                unreachable!()
            }
            SurfaceOp::Detach => unreachable!(),
        }
    }
    /// Destroy only the matching generation; late close events cannot remove a replacement.
    pub fn detach(&self, handle: SurfaceHandle) -> Result<(), SurfaceFailure> {
        let mut targets = self.0.lock().map_err(|_| SurfaceFailure::Poisoned)?;
        if !targets
            .entries
            .get(&handle.id)
            .is_some_and(|t| t.generation == handle.generation)
        {
            return Err(SurfaceFailure::Stale);
        }
        let removed = targets.entries.remove(&handle.id).unwrap();
        targets.retire(removed);
        Ok(())
    }
    pub fn clear(&self) -> Result<(), SurfaceFailure> {
        let mut targets = self.0.lock().map_err(|_| SurfaceFailure::Poisoned)?;
        for (_, target) in std::mem::take(&mut targets.entries) {
            targets.retire(target);
        }
        Ok(())
    }
}
type FrameUpdate =
    Box<dyn FnMut(&mut Renderer, std::time::Instant) -> Result<(), AcquireFailure> + Send>;

/// Actual wgpu native surface. Surface creation stays with the native event-loop caller.
pub struct WgpuSurface {
    surface: wgpu::Surface<'static>,
    renderer: Renderer,
    frame_update: Option<FrameUpdate>,
    config: wgpu::SurfaceConfiguration,
    lost: Arc<AtomicBool>,
    fault: Arc<AtomicU8>,
}
const QUALITY_STEP_INTERVAL: std::time::Duration = std::time::Duration::from_millis(400);

impl WgpuSurface {
    /// Configure adaptive quality with a minimum step interval for presented frames.
    pub fn set_adaptive_quality(&mut self, target: Option<std::time::Duration>) -> bool {
        self.renderer
            .configure_adaptive_quality(target, QUALITY_STEP_INTERVAL)
    }

    /// Override the automatic native profile for trusted settings or repeatable measurements.
    pub fn set_quality_profile_override(&mut self, profile: Option<crate::QualityProfile>) {
        self.renderer
            .power_quality
            .get_or_insert_with(Default::default)
            .set_override(profile);
    }

    /// Trusted Rust configuration and diagnostics for this surface's renderer.
    pub fn renderer_mut(&mut self) -> &mut Renderer {
        &mut self.renderer
    }

    /// Update transient renderer resources before a native frame is drawn.
    pub fn set_frame_update(
        &mut self,
        update: impl FnMut(&mut Renderer, std::time::Instant) -> Result<(), AcquireFailure>
        + Send
        + 'static,
    ) {
        self.frame_update = Some(Box::new(update));
    }

    pub fn set_gpu_timing(&mut self, enabled: bool) -> bool {
        self.renderer.set_gpu_timing(enabled)
    }

    pub fn take_gpu_timing(&mut self) -> Option<crate::GpuFrameTiming> {
        self.renderer.take_gpu_timing()
    }

    pub fn set_hiz_occlusion(&mut self, enabled: bool) -> bool {
        self.renderer.set_hiz_occlusion(enabled)
    }

    pub fn set_gpu_culling(&mut self, enabled: bool) -> bool {
        self.renderer.set_gpu_culling(enabled)
    }

    pub async fn prepare(
        instance: &wgpu::Instance,
        surface: wgpu::Surface<'static>,
    ) -> Result<Self, SurfaceFailure> {
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                compatible_surface: Some(&surface),
                ..Default::default()
            })
            .await
            .map_err(|_| SurfaceFailure::Unavailable)?;
        let capabilities = surface.get_capabilities(&adapter);
        let format = capabilities
            .formats
            .iter()
            .copied()
            .find(wgpu::TextureFormat::is_srgb)
            .or_else(|| capabilities.formats.first().copied())
            .ok_or(SurfaceFailure::Unavailable)?;
        let alpha_mode = *capabilities
            .alpha_modes
            .first()
            .ok_or(SurfaceFailure::Unavailable)?;
        if !capabilities
            .usages
            .contains(wgpu::TextureUsages::RENDER_ATTACHMENT)
            || !capabilities
                .present_modes
                .contains(&wgpu::PresentMode::Fifo)
        {
            return Err(SurfaceFailure::Unavailable);
        }
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                required_features: adapter.features()
                    & (wgpu::Features::INDIRECT_FIRST_INSTANCE | crate::GPU_TIMING_FEATURES),
                ..Default::default()
            })
            .await
            .map_err(|_| SurfaceFailure::Unavailable)?;
        let lost = Arc::new(AtomicBool::new(false));
        let signal = lost.clone();
        device.set_device_lost_callback(move |_, _| {
            signal.store(true, Ordering::Release);
        });
        let fault = Arc::new(AtomicU8::new(0));
        let signal = fault.clone();
        device.on_uncaptured_error(Arc::new(move |error| {
            signal.store(
                if matches!(error, wgpu::Error::OutOfMemory { .. }) {
                    1
                } else {
                    2
                },
                Ordering::Release,
            );
        }));
        let mut renderer = Renderer::new(device, queue, format);
        renderer.power_quality = Some(Default::default());
        renderer.configure_adaptive_quality(
            Some(std::time::Duration::from_nanos(16_666_667)),
            QUALITY_STEP_INTERVAL,
        );
        if fault.load(Ordering::Acquire) != 0 {
            return Err(SurfaceFailure::Unavailable);
        }
        Ok(Self {
            surface,
            renderer,
            frame_update: None,
            lost,
            fault,
            config: wgpu::SurfaceConfiguration {
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                format,
                width: 1,
                height: 1,
                present_mode: wgpu::PresentMode::Fifo,
                desired_maximum_frame_latency: 2,
                alpha_mode,
                view_formats: vec![],
            },
        })
    }
}
fn registration_bytes(manifest: &AssetManifest) -> u64 {
    // Reserve a copy of the hierarchy for CPU LOD planning, including the tiny V1 tree.
    let planner = manifest.hierarchy().map_or(
        (2 * size_of::<threex_core::lod_hierarchy::LodNode>() + size_of::<usize>()) as u64,
        |tree| tree.heap_bytes(),
    );
    // The proxy uses the same Box vertex/index layout as MeshBuffers::new.
    const PROXY_BYTES: u64 = 8 * 12 + 36 * 2;
    manifest.decoded_bytes() + planner + PROXY_BYTES
}

fn submitted_asset_work(
    renderer: &Renderer,
    lost: Arc<AtomicBool>,
) -> Box<dyn Fn() -> bool + Send> {
    let device = renderer.device.clone();
    let completed = Arc::new(AtomicBool::new(false));
    let signal = completed.clone();
    renderer
        .queue
        .on_submitted_work_done(move || signal.store(true, Ordering::Release));
    Box::new(move || {
        let _ = device.poll(wgpu::PollType::Poll);
        completed.load(Ordering::Acquire) || lost.load(Ordering::Acquire)
    })
}

impl SurfaceBackend for WgpuSurface {
    fn supports_interaction_quality(&self) -> bool {
        true
    }

    fn draw_with_quality(
        &mut self,
        scene: &Scene,
        camera: &[f32; 16],
        quality: InteractionQuality,
    ) -> Result<(), AcquireFailure> {
        self.renderer.set_interaction_quality(quality);
        self.draw_frame(scene, camera)
    }

    fn geometry_prefetch_budget(
        &self,
        base: crate::streaming::RequestBudget,
    ) -> crate::streaming::RequestBudget {
        self.renderer.geometry_prefetch_budget(base)
    }

    fn sync_document_textures(&mut self, document: &Document) {
        self.renderer.sync_document_textures(document);
    }
    fn take_document_mips(&mut self) -> Vec<NativeMipRequest> {
        self.renderer.take_document_mips()
    }
    fn complete_document_mip(
        &mut self,
        document: &Document,
        request: NativeMipRequest,
        bytes: Result<&[u8], MipError>,
    ) -> bool {
        self.renderer
            .complete_document_mip(document, request, bytes)
    }

    fn asset_retirement(&self) -> Option<Box<dyn Fn() -> bool + Send>> {
        Some(submitted_asset_work(&self.renderer, self.lost.clone()))
    }
    fn asset_references(&self) -> Vec<threex_core::AssetRef> {
        self.renderer.asset_manifests.keys().copied().collect()
    }

    fn asset_registration_bytes(&self) -> u64 {
        self.renderer
            .asset_manifests
            .values()
            .map(|(manifest, _)| registration_bytes(manifest))
            .sum()
    }

    fn new_asset_registration_bytes(&self, manifest: &AssetManifest) -> u64 {
        if self
            .renderer
            .asset_manifests
            .contains_key(&manifest.reference())
        {
            0
        } else {
            registration_bytes(manifest)
        }
    }

    fn asset_page_bytes(&self) -> u64 {
        self.renderer.asset_page_status().reserved_bytes
    }

    fn asset_resident(&self, reference: threex_core::AssetRef, page: u32) -> bool {
        self.renderer.asset_pages.is_resident(reference, page)
    }
    fn upload_asset(
        &mut self,
        document: &Document,
        entity: u32,
        manifest: AssetManifest,
        level: u32,
        page: Result<ValidatedPage, PageFailure>,
    ) -> Result<AssetDelivery, SurfaceFailure> {
        if self.lost.load(Ordering::Acquire) {
            return Err(SurfaceFailure::DeviceLost);
        }
        match self.fault.load(Ordering::Acquire) {
            0 => (),
            1 => return Err(SurfaceFailure::OutOfMemory),
            _ => return Err(SurfaceFailure::Unavailable),
        }
        let reference = manifest.reference();
        let before = self.renderer.asset_manifests.contains_key(&reference);
        let mut uploaded = false;
        let result = match self.renderer.request_asset_page_format(
            document,
            entity,
            manifest,
            level,
            page.as_ref().is_ok_and(|p| p.quantized_grid().is_some()),
        ) {
            Ok(PageAdmission::Resident(_)) => Ok(()),
            Ok(PageAdmission::Load(request)) => self
                .renderer
                .complete_asset_page(document, request, page)
                .map(|_| {
                    uploaded = true;
                }),
            Err(e) => Err(e),
        };
        let registered = self.renderer.asset_manifests.contains_key(&reference);
        Ok(AssetDelivery {
            changed: uploaded || (!before && registered),
            ready: result.is_ok(),
            failure: result.err(),
        })
    }

    fn configure(&mut self, width: u32, height: u32) -> Result<(), SurfaceFailure> {
        if self.lost.load(Ordering::Acquire) {
            return Err(SurfaceFailure::DeviceLost);
        }
        match self.fault.load(Ordering::Acquire) {
            0 => {}
            1 => return Err(SurfaceFailure::OutOfMemory),
            _ => return Err(SurfaceFailure::Unavailable),
        }
        let limit = self.renderer.device.limits().max_texture_dimension_2d;
        if width == 0 || height == 0 || width > limit || height > limit {
            return Err(SurfaceFailure::InvalidSize);
        }
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&self.renderer.device, &self.config);
        Ok(())
    }
    fn draw(&mut self, scene: &Scene, camera: &[f32; 16]) -> Result<(), AcquireFailure> {
        self.draw_with_quality(scene, camera, InteractionQuality::Settled)
    }
}

impl WgpuSurface {
    fn draw_frame(&mut self, scene: &Scene, camera: &[f32; 16]) -> Result<(), AcquireFailure> {
        if self.lost.load(Ordering::Acquire) {
            return Err(AcquireFailure::DeviceLost);
        }
        match self.fault.load(Ordering::Acquire) {
            0 => {}
            1 => return Err(AcquireFailure::OutOfMemory),
            _ => return Err(AcquireFailure::Other),
        }
        let frame = self.surface.get_current_texture().map_err(|e| match e {
            wgpu::SurfaceError::Lost => AcquireFailure::Lost,
            wgpu::SurfaceError::Outdated => AcquireFailure::Outdated,
            wgpu::SurfaceError::Timeout => AcquireFailure::Timeout,
            wgpu::SurfaceError::OutOfMemory => AcquireFailure::OutOfMemory,
            wgpu::SurfaceError::Other => AcquireFailure::Other,
        })?;
        if let Some(power) = &mut self.renderer.power_quality {
            power.begin_frame(std::time::Instant::now());
        }
        if let Some(update) = &mut self.frame_update {
            update(&mut self.renderer, std::time::Instant::now())?;
        }
        self.renderer.render(
            scene,
            &frame.texture.create_view(&Default::default()),
            self.config.width,
            self.config.height,
            camera,
        );
        match self.fault.load(Ordering::Acquire) {
            0 => {}
            1 => return Err(AcquireFailure::OutOfMemory),
            _ => return Err(AcquireFailure::Other),
        }
        let suboptimal = frame.suboptimal;
        frame.present();
        if suboptimal {
            self.surface.configure(&self.renderer.device, &self.config);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    #[derive(Default)]
    struct Log {
        sizes: Vec<(u32, u32)>,
        draws: usize,
        drops: usize,
        failures: VecDeque<AcquireFailure>,
        configure_fail: bool,
    }
    struct Fake(Arc<Mutex<Log>>);
    impl Drop for Fake {
        fn drop(&mut self) {
            self.0.lock().unwrap().drops += 1;
        }
    }
    impl SurfaceBackend for Fake {
        fn configure(&mut self, w: u32, h: u32) -> Result<(), SurfaceFailure> {
            let mut log = self.0.lock().unwrap();
            if log.configure_fail || w > 4096 || h > 4096 {
                return Err(SurfaceFailure::InvalidSize);
            }
            log.sizes.push((w, h));
            Ok(())
        }
        fn draw(&mut self, _: &Scene, _: &[f32; 16]) -> Result<(), AcquireFailure> {
            let mut log = self.0.lock().unwrap();
            log.draws += 1;
            log.failures.pop_front().map_or(Ok(()), Err)
        }
    }
    fn attach(manager: &NativeSurfaces, id: u64) -> (SurfaceHandle, Arc<Mutex<Log>>) {
        let log = Arc::new(Mutex::new(Log::default()));
        (
            manager
                .attach(id, Box::new(Fake(log.clone())), 64, 48)
                .unwrap(),
            log,
        )
    }
    fn run(
        manager: &NativeSurfaces,
        h: SurfaceHandle,
        op: SurfaceOp,
    ) -> Result<FrameStatus, SurfaceFailure> {
        manager.execute(&Scene::default(), &SurfaceRequest { handle: h, op })
    }
    fn draw() -> SurfaceOp {
        SurfaceOp::Draw {
            camera: bytemuck::cast::<_, [f32; 16]>(threex_core::identity()).map(f32::to_bits),
        }
    }
    #[test]
    fn zero_extent_suspend_resume_resize_and_detach_release_resources() {
        let m = NativeSurfaces::default();
        let (h, log) = attach(&m, 1);
        assert_eq!(
            run(
                &m,
                h,
                SurfaceOp::Resize {
                    width: 0,
                    height: 48
                }
            ),
            Ok(FrameStatus::Suspended)
        );
        assert_eq!(run(&m, h, draw()), Ok(FrameStatus::Suspended));
        assert_eq!(log.lock().unwrap().draws, 0);
        run(
            &m,
            h,
            SurfaceOp::Resize {
                width: 100,
                height: 60,
            },
        )
        .unwrap();
        run(&m, h, SurfaceOp::Suspend).unwrap();
        run(
            &m,
            h,
            SurfaceOp::Resize {
                width: 120,
                height: 80,
            },
        )
        .unwrap();
        assert_eq!(run(&m, h, draw()), Ok(FrameStatus::Suspended));
        assert_eq!(run(&m, h, SurfaceOp::Resume), Ok(FrameStatus::Ready));
        assert_eq!(run(&m, h, draw()), Ok(FrameStatus::Presented));
        assert_eq!(
            log.lock().unwrap().sizes,
            vec![(64, 48), (100, 60), (120, 80)]
        );
        assert_eq!(run(&m, h, SurfaceOp::Detach), Ok(FrameStatus::Detached));
        assert_eq!(log.lock().unwrap().drops, 1);
        assert_eq!(run(&m, h, draw()), Err(SurfaceFailure::Stale));
    }
    #[test]
    fn replacement_is_transactional_and_stale_events_cannot_affect_new_surface() {
        let m = NativeSurfaces::default();
        let (old, log) = attach(&m, 1);
        let bad = Arc::new(Mutex::new(Log {
            configure_fail: true,
            ..Default::default()
        }));
        assert_eq!(
            m.attach(1, Box::new(Fake(bad.clone())), 20, 20),
            Err(SurfaceFailure::InvalidSize)
        );
        assert_eq!(run(&m, old, draw()), Ok(FrameStatus::Presented));
        assert_eq!(log.lock().unwrap().drops, 0);
        assert_eq!(bad.lock().unwrap().drops, 1);
        let (new, next) = attach(&m, 1);
        assert!(new.generation > old.generation);
        assert_eq!(log.lock().unwrap().drops, 1);
        for op in [
            SurfaceOp::Detach,
            SurfaceOp::Resize {
                width: 1,
                height: 1,
            },
            SurfaceOp::Suspend,
            draw(),
        ] {
            assert_eq!(run(&m, old, op), Err(SurfaceFailure::Stale));
        }
        assert_eq!(run(&m, new, draw()), Ok(FrameStatus::Presented));
        m.clear().unwrap();
        assert_eq!(next.lock().unwrap().drops, 1);
    }
    #[test]
    fn lost_outdated_retry_is_bounded_and_timeout_does_not_recreate() {
        let m = NativeSurfaces::default();
        let (h, log) = attach(&m, 1);
        log.lock().unwrap().failures.push_back(AcquireFailure::Lost);
        assert_eq!(run(&m, h, draw()), Ok(FrameStatus::Presented));
        assert_eq!(log.lock().unwrap().draws, 2);
        assert_eq!(log.lock().unwrap().sizes.len(), 2);
        log.lock()
            .unwrap()
            .failures
            .extend([AcquireFailure::Outdated, AcquireFailure::Lost]);
        assert_eq!(run(&m, h, draw()), Ok(FrameStatus::Reconfigure));
        assert_eq!(log.lock().unwrap().draws, 4);
        assert_eq!(log.lock().unwrap().sizes.len(), 3);
        log.lock()
            .unwrap()
            .failures
            .push_back(AcquireFailure::Timeout);
        assert_eq!(run(&m, h, draw()), Ok(FrameStatus::Timeout));
        assert_eq!(log.lock().unwrap().sizes.len(), 3);
        assert_eq!(run(&m, h, draw()), Ok(FrameStatus::Presented));
    }
    #[test]
    fn device_loss_and_oom_are_terminal_until_explicit_replacement() {
        for (error, expected) in [
            (AcquireFailure::DeviceLost, SurfaceFailure::DeviceLost),
            (AcquireFailure::OutOfMemory, SurfaceFailure::OutOfMemory),
        ] {
            let m = NativeSurfaces::default();
            let (h, log) = attach(&m, 1);
            log.lock().unwrap().failures.push_back(error);
            assert_eq!(run(&m, h, draw()), Err(expected));
            assert_eq!(run(&m, h, draw()), Err(expected));
            assert_eq!(run(&m, h, SurfaceOp::Resume), Err(expected));
            assert_eq!(log.lock().unwrap().draws, 1);
            let (new, _) = attach(&m, 1);
            assert_eq!(run(&m, new, draw()), Ok(FrameStatus::Presented));
        }
    }
    #[test]
    fn bounded_registry_invalid_size_and_camera_do_not_draw_or_destroy_old_target() {
        let m = NativeSurfaces::default();
        let (h, log) = attach(&m, 1);
        assert_eq!(
            run(
                &m,
                h,
                SurfaceOp::Resize {
                    width: 9999,
                    height: 1
                }
            ),
            Err(SurfaceFailure::InvalidSize)
        );
        assert_eq!(
            run(
                &m,
                h,
                SurfaceOp::Draw {
                    camera: [f32::NAN.to_bits(); 16]
                }
            ),
            Err(SurfaceFailure::InvalidCamera)
        );
        assert_eq!(log.lock().unwrap().draws, 0);
        assert_eq!(run(&m, h, draw()), Ok(FrameStatus::Presented));
        for id in 2..=16 {
            attach(&m, id);
        }
        let log = Arc::new(Mutex::new(Log::default()));
        assert_eq!(
            m.attach(17, Box::new(Fake(log)), 1, 1),
            Err(SurfaceFailure::Capacity)
        );
        let (new, _) = attach(&m, 1);
        assert_ne!(h, new);
    }
}

#[cfg(test)]
mod gpu_retirement_tests {
    use super::*;

    struct OffscreenBackend {
        renderer: Renderer,
        observe_completion: Arc<AtomicBool>,
    }

    impl SurfaceBackend for OffscreenBackend {
        fn asset_page_bytes(&self) -> u64 {
            self.renderer.asset_page_status().reserved_bytes
        }

        fn asset_retirement(&self) -> Option<Box<dyn Fn() -> bool + Send>> {
            let complete = submitted_asset_work(&self.renderer, Arc::default());
            let observe = self.observe_completion.clone();
            Some(Box::new(move || {
                observe.load(Ordering::Acquire) && complete()
            }))
        }

        fn configure(&mut self, _: u32, _: u32) -> Result<(), SurfaceFailure> {
            Ok(())
        }

        fn draw(&mut self, _: &Scene, _: &[f32; 16]) -> Result<(), AcquireFailure> {
            Ok(())
        }

        fn upload_asset(
            &mut self,
            document: &Document,
            entity: u32,
            manifest: AssetManifest,
            level: u32,
            page: Result<ValidatedPage, PageFailure>,
        ) -> Result<AssetDelivery, SurfaceFailure> {
            let result =
                match self
                    .renderer
                    .request_asset_page(document, entity, manifest.clone(), level)
                {
                    Ok(PageAdmission::Resident(_)) => Ok(()),
                    Ok(PageAdmission::Load(request)) => self
                        .renderer
                        .complete_asset_page(document, request, page)
                        .map(|_| ()),
                    Err(error) => Err(error),
                };
            let lod = self.renderer.asset_pages.select(&manifest, false).lod;
            assert_eq!(
                lod,
                if result.is_ok() {
                    crate::asset_pages::Lod::Root
                } else {
                    crate::asset_pages::Lod::BoundsProxy
                }
            );
            let texture = self
                .renderer
                .device
                .create_texture(&wgpu::TextureDescriptor {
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
            let vp: [f32; 16] = bytemuck::cast(threex_core::identity());
            self.renderer.render(
                document.scene(),
                &texture.create_view(&Default::default()),
                32,
                32,
                &vp,
            );
            Ok(AssetDelivery {
                changed: true,
                ready: result.is_ok(),
                failure: result.err(),
            })
        }
    }

    #[test]
    #[ignore = "requires a hardware GPU adapter"]
    fn hardware_retirement_reuses_budget_after_callback() {
        pollster::block_on(async {
            let instance = wgpu::Instance::default();
            let adapter = instance
                .request_adapter(&Default::default())
                .await
                .expect("hardware GPU adapter");
            assert_ne!(adapter.get_info().device_type, wgpu::DeviceType::Cpu);
            let (device, queue) = adapter.request_device(&Default::default()).await.unwrap();
            let observe = Arc::new(AtomicBool::new(false));
            let backend = || {
                Box::new(OffscreenBackend {
                    renderer: Renderer::new(
                        device.clone(),
                        queue.clone(),
                        wgpu::TextureFormat::Rgba8Unorm,
                    ),
                    observe_completion: observe.clone(),
                })
            };
            let (manifest, bytes) = crate::asset_pages::tests::fixture();
            let document = crate::asset_pages::tests::document(manifest.reference());
            let surfaces = NativeSurfaces::default();
            let first = surfaces.attach(1, backend(), 32, 32).unwrap();
            let second = surfaces.attach(2, backend(), 32, 32).unwrap();
            let upload = |target| {
                surfaces
                    .upload_asset(
                        &document,
                        target,
                        1,
                        manifest.clone(),
                        0,
                        manifest
                            .decode_page(0, bytes[0].clone())
                            .map_err(|_| PageFailure::InvalidPage),
                    )
                    .unwrap()
            };
            surfaces
                .set_asset_memory_budget(manifest.page(0).unwrap().length)
                .unwrap();
            assert!(upload(first).ready);
            surfaces.detach(first).unwrap();
            assert!(surfaces.asset_memory_status().unwrap().retiring_bytes > 0);
            assert_eq!(upload(second).failure, Some(PageFailure::Capacity));
            observe.store(true, Ordering::Release);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while surfaces.asset_memory_status().unwrap().retiring_bytes > 0 {
                assert!(
                    std::time::Instant::now() < deadline,
                    "GPU work completion timed out"
                );
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            assert!(upload(second).ready);
            assert_eq!(
                surfaces.asset_memory_status().unwrap().gpu_page_bytes,
                manifest.page(0).unwrap().length
            );
        });
    }
}
