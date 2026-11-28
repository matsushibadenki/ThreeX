//! Metal smoke test for interaction refinement through the real IpcHost scheduler.
use std::{
    path::Path,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use threex_core::{
    AssetId, Document, Scene, asset_command,
    asset_pages::{AssetManifest, DESCRIPTOR_BYTES, HEADER_BYTES, PageDescriptor, page_hash},
    texture_mips::{
        MipDescriptor, MipLayout, TextureMaterial, TextureScene, TexturedMesh, TexturedVertex,
    },
};
use threex_renderer::{
    QualityProfile,
    native::{AcquireFailure, InteractionQuality, SurfaceBackend, SurfaceFailure, WgpuSurface},
    textured_scene::NativeMipRequest,
};
use threex_storage::DocumentStore;
use threex_tauri_host::{HostConfig, IpcHost, redraw::RedrawHandle};

#[derive(Debug)]
struct Presented {
    quality: InteractionQuality,
    mips: [usize; 2],
    wants_detail: bool,
}

struct ObservedSurface {
    gpu: WgpuSurface,
    frames: Arc<Mutex<Vec<Presented>>>,
}

impl SurfaceBackend for ObservedSurface {
    fn configure(&mut self, width: u32, height: u32) -> Result<(), SurfaceFailure> {
        self.gpu.configure(width, height)
    }
    fn supports_interaction_quality(&self) -> bool {
        true
    }
    fn draw(&mut self, scene: &Scene, camera: &[f32; 16]) -> Result<(), AcquireFailure> {
        self.draw_with_quality(scene, camera, InteractionQuality::Settled)
    }
    fn draw_with_quality(
        &mut self,
        scene: &Scene,
        camera: &[f32; 16],
        quality: InteractionQuality,
    ) -> Result<(), AcquireFailure> {
        self.gpu.draw_with_quality(scene, camera, quality)?;
        let renderer = self.gpu.renderer_mut();
        assert_eq!(renderer.view_draw_status().drawn.triangles, 1);
        self.frames.lock().unwrap().push(Presented {
            quality,
            mips: [0, 1].map(|index| renderer.document_drawn_mip(index).unwrap()),
            wants_detail: renderer.cpu_lod_status().detail_wanted != 0,
        });
        Ok(())
    }
    fn sync_document_textures(&mut self, doc: &Document) {
        self.gpu.sync_document_textures(doc);
    }
    fn take_document_mips(&mut self) -> Vec<NativeMipRequest> {
        self.gpu.take_document_mips()
    }
    fn complete_document_mip(
        &mut self,
        doc: &Document,
        request: NativeMipRequest,
        data: Result<&[u8], threex_core::texture_mips::MipError>,
    ) -> bool {
        self.gpu.complete_document_mip(doc, request, data)
    }
}

fn fixture(root: &Path) -> (Document, AssetManifest, Vec<u8>) {
    let store = DocumentStore::new(root);
    let mut document = Document::default();
    let mut materials = Vec::new();
    let mut meshes = Vec::new();
    for (index, x) in [(0, -1.), (1, 0.)] {
        let source = [index as u8 + 1; 32];
        let mut data = Vec::new();
        let descriptors = [32, 16, 8].map(|side| {
            let page = [side as u8, 128, 64, 255].repeat(side * side);
            let descriptor = MipDescriptor {
                offset: data.len() as u64,
                hash: page_hash(&page),
            };
            data.extend(page);
            descriptor
        });
        let layout = MipLayout::new([32; 2], &descriptors, data.len() as u64).unwrap();
        let coarse = data[descriptors[2].offset as usize..].to_vec();
        if index == 1 {
            data[0] ^= 1;
        }
        std::fs::write(store.texture_path(source), data).unwrap();
        materials.push(Arc::new(TextureMaterial {
            source,
            layout,
            coarse,
        }));
        let vertices =
            [[x, -1.], [x + 1., -1.], [x + 1., 0.], [x, 0.]].map(|[px, y]| TexturedVertex {
                position: [px, y, 0.4],
                uv: [px - x, y + 1.],
            });
        meshes.push(Arc::new(TexturedMesh {
            material: index,
            vertices: vertices.into(),
            indices: [0, 1, 2, 0, 2, 3].into(),
        }));
    }
    document
        .set_textures(TextureScene { materials, meshes })
        .unwrap();

    let page: Vec<_> = [-0.7f32, 0.1, 0.5, 0.7, 0.1, 0.5, 0.0, 0.9, 0.5]
        .into_iter()
        .flat_map(f32::to_le_bytes)
        .chain([0u32, 1, 2].into_iter().flat_map(u32::to_le_bytes))
        .collect();
    let offset = (HEADER_BYTES + 2 * DESCRIPTOR_BYTES) as u64;
    let pages = [0, 1].map(|n| PageDescriptor {
        offset: offset + n * page.len() as u64,
        length: page.len() as u64,
        vertices: 3,
        indices: 3,
        error: if n == 0 { 1. } else { 0. },
        hash: page_hash(&page),
    });
    let (reference, manifest) = AssetManifest::encode(
        AssetId::from_bytes([7; 16]).unwrap(),
        1,
        [-0.7, 0.1, 0.5, 0.7, 0.9, 0.5],
        offset + 2 * page.len() as u64,
        &pages,
    )
    .unwrap();
    let mut create = [0; 64];
    create[..4].copy_from_slice(&1u32.to_le_bytes());
    create[4..8].copy_from_slice(&1u32.to_le_bytes());
    let mut update = create;
    update[..4].copy_from_slice(&2u32.to_le_bytes());
    for at in [32, 36, 40, 44, 48, 52] {
        update[at..at + 4].copy_from_slice(&1f32.to_le_bytes());
    }
    update[56..60].copy_from_slice(&7u32.to_le_bytes());
    document
        .commit(
            document.revision(),
            &[create, update, asset_command(1, Some(reference))].concat(),
        )
        .unwrap();
    store.save(&document).unwrap();
    (
        store.load().unwrap().document,
        AssetManifest::decode(&manifest, reference).unwrap(),
        page,
    )
}

fn camera(x: f32) -> [f32; 16] {
    [
        1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., x, 0., 0., 1.,
    ]
}

fn wait_until(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(Instant::now() < deadline, "redraw timed out");
        thread::sleep(Duration::from_millis(5));
    }
}

fn verify(redraw: &RedrawHandle, frames: &Mutex<Vec<Presented>>) {
    wait_until(|| {
        frames
            .lock()
            .unwrap()
            .last()
            .is_some_and(|frame| frame.mips == [0, 1])
            && redraw
                .status()
                .is_some_and(|status| !status.pending && status.last_error.is_none())
    });
    frames.lock().unwrap().clear();
    for index in 1..=9 {
        redraw.set_camera(camera(index as f32 * 0.003)).unwrap();
        thread::sleep(Duration::from_millis(24));
    }
    assert!(
        frames
            .lock()
            .unwrap()
            .iter()
            .all(|frame| frame.quality == InteractionQuality::Interactive)
    );
    wait_until(|| {
        frames.lock().unwrap().last().is_some_and(|frame| {
            frame.quality == InteractionQuality::Settled && frame.mips == [0, 1]
        }) && redraw
            .status()
            .is_some_and(|status| !status.pending && status.last_error.is_none())
    });
    {
        let frames = frames.lock().unwrap();
        assert!(
            frames
                .iter()
                .any(|frame| frame.quality == InteractionQuality::Interactive
                    && frame.mips == [2, 2]
                    && !frame.wants_detail)
        );
        assert!(
            frames
                .iter()
                .any(|frame| frame.quality == InteractionQuality::Refining && frame.mips == [1, 1])
        );
        let last = frames.last().unwrap();
        assert_eq!(last.quality, InteractionQuality::Settled);
        assert_eq!(last.mips, [0, 1]);
        assert!(last.wants_detail);
        println!("Presented interaction sequence: {frames:?}");
    }
    let idle = redraw.status().unwrap();
    thread::sleep(Duration::from_millis(650));
    assert_eq!(redraw.status().unwrap(), idle);
    println!(
        "PASS: Metal, root LOD and corrupt mip fallback, {} presents, no idle redraw for 650 ms",
        idle.presented
    );
}

fn main() {
    let battery = std::env::args().any(|arg| arg == "--battery");
    let root =
        std::env::temp_dir().join(format!("threex-window-interaction-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    tauri::Builder::default()
        .setup(move |app| {
            let window = Arc::new(
                tauri::WebviewWindowBuilder::new(
                    app,
                    "main",
                    tauri::WebviewUrl::App("index.html".into()),
                )
                .title("Interaction Quality")
                .inner_size(640., 480.)
                .build()
                .unwrap(),
            );
            let size = window.inner_size().unwrap();
            let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
                backends: wgpu::Backends::METAL,
                ..Default::default()
            });
            let surface = instance.create_surface(window.clone()).unwrap();
            let mut gpu =
                tauri::async_runtime::block_on(WgpuSurface::prepare(&instance, surface)).unwrap();
            gpu.set_quality_profile_override(Some(if battery {
                QualityProfile::Battery
            } else {
                QualityProfile::Standard
            }));
            let (doc, manifest, page) = fixture(&root);
            assert!(
                gpu.upload_asset(
                    &doc,
                    1,
                    manifest.clone(),
                    0,
                    Ok(manifest.decode_page(0, page).unwrap())
                )
                .unwrap()
                .ready
            );
            let transform = &doc.scene().instances()[0].model;
            let error =
                threex_core::visibility::BoundsView::new(&camera(0.), size.width, size.height)
                    .unwrap()
                    .assess(manifest.bounds(), transform, 1.)
                    .error_pixels;
            gpu.renderer_mut()
                .set_cpu_lod_policy(threex_renderer::cpu_lod::CpuLodPolicy {
                    max_error_pixels: (error * if battery { 0.45 } else { 1. / 1.1 }) as f32,
                    ..Default::default()
                })
                .unwrap();
            let host =
                tauri::async_runtime::block_on(IpcHost::open(root.clone(), HostConfig::default()))
                    .unwrap();
            let frames = Arc::new(Mutex::new(Vec::new()));
            let handle = host
                .attach_surface(
                    "main",
                    1,
                    Box::new(ObservedSurface {
                        gpu,
                        frames: frames.clone(),
                    }),
                    size.width,
                    size.height,
                )
                .unwrap();
            let redraw = host.bind_native_window("main", handle, &window).unwrap();
            let app = app.handle().clone();
            let root = root.clone();
            thread::spawn(move || {
                let result = std::panic::catch_unwind(|| verify(&redraw, &frames));
                println!("battery profile override={battery}");
                tauri::async_runtime::block_on(host.shutdown()).unwrap();
                std::fs::remove_dir_all(root).unwrap();
                app.exit(if result.is_ok() { 0 } else { 1 });
            });
            Ok(())
        })
        .run(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
}
