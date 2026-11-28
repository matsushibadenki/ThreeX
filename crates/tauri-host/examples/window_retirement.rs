//! Manual macOS GPU regression. Run from a logged-in desktop session.
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use threex_core::{
    AssetId, Document, DocumentId, Scene, asset_command,
    asset_pages::{
        AssetManifest, DESCRIPTOR_BYTES, HEADER_BYTES, PageDescriptor, ValidatedPage, page_hash,
    },
};
use threex_renderer::{
    asset_pages::PageFailure,
    native::{
        AcquireFailure, AssetDelivery, FrameStatus, NativeSurfaces, SurfaceBackend, SurfaceFailure,
        SurfaceOp, SurfaceRequest, WgpuSurface,
    },
};

struct GatedSurface(WgpuSurface, Arc<AtomicBool>);
impl SurfaceBackend for GatedSurface {
    fn configure(&mut self, width: u32, height: u32) -> Result<(), SurfaceFailure> {
        self.0.configure(width, height)
    }
    fn draw(&mut self, scene: &Scene, camera: &[f32; 16]) -> Result<(), AcquireFailure> {
        self.0.draw(scene, camera)
    }
    fn asset_page_bytes(&self) -> u64 {
        self.0.asset_page_bytes()
    }
    fn asset_registration_bytes(&self) -> u64 {
        self.0.asset_registration_bytes()
    }
    fn new_asset_registration_bytes(&self, manifest: &AssetManifest) -> u64 {
        self.0.new_asset_registration_bytes(manifest)
    }
    fn asset_resident(&self, reference: threex_core::AssetRef, level: u32) -> bool {
        self.0.asset_resident(reference, level)
    }
    fn asset_retirement(&self) -> Option<Box<dyn Fn() -> bool + Send>> {
        let complete = self.0.asset_retirement()?;
        let observe = self.1.clone();
        Some(Box::new(move || {
            observe.load(Ordering::Acquire) && complete()
        }))
    }
    fn upload_asset(
        &mut self,
        document: &Document,
        entity: u32,
        manifest: AssetManifest,
        level: u32,
        page: Result<ValidatedPage, PageFailure>,
    ) -> Result<AssetDelivery, SurfaceFailure> {
        self.0.upload_asset(document, entity, manifest, level, page)
    }
}

fn fixture() -> (Document, AssetManifest, Vec<u8>) {
    let payload: Vec<_> = [-0.7f32, -0.7, 0.5, 0.7, -0.7, 0.5, 0.0, 0.7, 0.5]
        .into_iter()
        .flat_map(f32::to_le_bytes)
        .chain([0u32, 1, 2].into_iter().flat_map(u32::to_le_bytes))
        .collect();
    let offset = (HEADER_BYTES + DESCRIPTOR_BYTES) as u64;
    let (reference, metadata) = AssetManifest::encode(
        AssetId::from_bytes([1; 16]).unwrap(),
        1,
        [-0.7, -0.7, 0.4, 0.7, 0.7, 0.6],
        offset + payload.len() as u64,
        &[PageDescriptor {
            offset,
            length: payload.len() as u64,
            vertices: 3,
            indices: 3,
            error: 0.0,
            hash: page_hash(&payload),
        }],
    )
    .unwrap();
    let mut document = Document::default();
    document
        .bind_document_id(DocumentId::from_bytes([2; 16]).unwrap())
        .unwrap();
    let mut create = [0u8; 64];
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
            0,
            &[create, update, asset_command(1, Some(reference))].concat(),
        )
        .unwrap();
    (
        document,
        AssetManifest::decode(&metadata, reference).unwrap(),
        payload,
    )
}

fn upload(
    surfaces: &NativeSurfaces,
    document: &Document,
    manifest: &AssetManifest,
    payload: &[u8],
    target: threex_renderer::native::SurfaceHandle,
) -> AssetDelivery {
    let page = manifest.decode_page(0, payload.to_vec()).unwrap();
    surfaces
        .upload_asset(document, target, 1, manifest.clone(), 0, Ok(page))
        .unwrap()
}

fn present(
    surfaces: &NativeSurfaces,
    document: &Document,
    handle: threex_renderer::native::SurfaceHandle,
) {
    let camera = threex_core::identity()
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    let camera: [f32; 16] = camera.try_into().unwrap();
    assert_eq!(
        surfaces
            .execute(
                document.scene(),
                &SurfaceRequest {
                    handle,
                    op: SurfaceOp::Draw {
                        camera: camera.map(f32::to_bits)
                    }
                }
            )
            .unwrap(),
        FrameStatus::Presented
    );
}

fn main() {
    tauri::Builder::default().setup(|app| {
        let window = |label| tauri::WebviewWindowBuilder::new(app, label,
            tauri::WebviewUrl::App("index.html".into())).title(label).inner_size(400.,300.).build().unwrap();
        let first = Arc::new(window("retirement-source"));
        let second = Arc::new(window("retirement-destination"));
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::METAL, ..Default::default()
        });
        let prepare = |window| {
            let surface = instance.create_surface(window).unwrap();
            tauri::async_runtime::block_on(WgpuSurface::prepare(&instance, surface)).unwrap()
        };
        let observe = Arc::new(AtomicBool::new(false));
        let surfaces = NativeSurfaces::default();
        let source = surfaces.attach(1,Box::new(GatedSurface(prepare(first.clone()),observe.clone())),400,300).unwrap();
        let destination = surfaces.attach(2,Box::new(prepare(second.clone())),400,300).unwrap();
        let (document, manifest, payload) = fixture();
        assert!(upload(&surfaces, &document, &manifest, &payload, source).ready);
        present(&surfaces, &document, source);
        let usage = surfaces.asset_memory_status().unwrap();
        surfaces.set_asset_memory_budget(2 * usage.registration_bytes + usage.gpu_page_bytes).unwrap();
        surfaces.detach(source).unwrap();
        first.destroy().unwrap();
        assert!(surfaces.asset_memory_status().unwrap().retiring_bytes > 0);
        let proxy = upload(&surfaces, &document, &manifest, &payload, destination);
        assert!(proxy.changed);
        assert_eq!(proxy.failure,Some(PageFailure::Capacity));
        assert!(!surfaces.asset_resident(destination, manifest.reference(), 0));
        present(&surfaces, &document, destination);
        let app_handle = app.handle().clone();
        std::thread::spawn(move || {
            // Leave the proxy visible for a desktop event-loop turn.
            std::thread::sleep(Duration::from_millis(500));
            observe.store(true, Ordering::Release);
            let deadline = Instant::now() + Duration::from_secs(5);
            while surfaces.asset_memory_status().unwrap().retiring_bytes > 0 {
                if Instant::now() >= deadline {
                    eprintln!("Metal retirement callback timed out");
                    app_handle.exit(1);
                    return;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            let exit = app_handle.clone();
            app_handle.run_on_main_thread(move || {
                assert!(upload(&surfaces, &document, &manifest, &payload, destination).ready);
                assert!(surfaces.asset_resident(destination, manifest.reference(), 0));
                present(&surfaces, &document, destination);
                println!("PASS: Metal completion released shared budget; destination presented proxy then root");
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(500));
                    exit.exit(0);
                });
            }).unwrap();
        });
        Ok(())
    }).run(tauri::test::mock_context(tauri::test::noop_assets())).unwrap();
}
