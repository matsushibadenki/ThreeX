use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use threex_core::{
    AssetId, Document, Object, Scene, asset_command,
    asset_pages::{
        AssetManifest, DESCRIPTOR_BYTES, HEADER_BYTES, PageDescriptor, ValidatedPage, page_hash,
    },
    object_update_command,
};
use threex_renderer::{
    asset_pages::PageFailure,
    native::{AcquireFailure, AssetDelivery, SurfaceBackend, SurfaceFailure},
};
use threex_storage::{AutosaveDocument, DocumentStore};
use threex_tauri_host::IpcHost;

pub(super) fn seed(root: &Path) {
    let mut owner = AutosaveDocument::open(DocumentStore::new(root)).unwrap();
    let page: Vec<_> = [0f32, 0., 0., 1., 0., 0., 0., 1., 0.]
        .into_iter()
        .flat_map(f32::to_le_bytes)
        .chain([0u32, 1, 2].into_iter().flat_map(u32::to_le_bytes))
        .collect();
    let descriptor = PageDescriptor {
        offset: (HEADER_BYTES + DESCRIPTOR_BYTES) as u64,
        length: page.len() as u64,
        vertices: 3,
        indices: 3,
        error: 0.,
        hash: page_hash(&page),
    };
    let mut commands = Vec::new();
    for entity in 1..=2 {
        let (reference, mut manifest) = AssetManifest::encode(
            AssetId::from_bytes([entity as u8; 16]).unwrap(),
            1,
            [0., 0., 0., 1., 1., 0.],
            descriptor.offset + descriptor.length,
            &[descriptor],
        )
        .unwrap();
        manifest.extend(&page);
        std::fs::write(root.join(format!("pick-{entity}")), manifest).unwrap();
        let mut create = [0u8; 64];
        create[0] = 1;
        create[4] = entity as u8;
        commands.extend(create);
        commands.extend(object_update_command(
            entity,
            Object {
                position: [(entity - 1) as f32 * 4., 0., 0.],
                mesh: true,
                ..Object::default()
            },
        ));
        commands.extend(asset_command(entity, Some(reference)));
    }
    owner.commit(0, &commands).unwrap();
}

struct PickBackend(Arc<AtomicUsize>);
impl SurfaceBackend for PickBackend {
    fn configure(&mut self, _: u32, _: u32) -> Result<(), SurfaceFailure> {
        Ok(())
    }
    fn draw(&mut self, _: &Scene, _: &[f32; 16]) -> Result<(), AcquireFailure> {
        Ok(())
    }
    fn upload_asset(
        &mut self,
        _: &Document,
        _: u32,
        _: AssetManifest,
        _: u32,
        page: Result<ValidatedPage, PageFailure>,
    ) -> Result<AssetDelivery, SurfaceFailure> {
        if page.is_ok() {
            self.0.fetch_add(1, Ordering::Release);
        }
        Ok(AssetDelivery {
            changed: page.is_ok(),
            ready: page.is_ok(),
            failure: page.err(),
        })
    }
}

pub(super) fn connect(host: &IpcHost, root: &Path) {
    let loaded = Arc::new(AtomicUsize::new(0));
    let handle = host
        .attach_surface(
            "viewport",
            1,
            Box::new(PickBackend(loaded.clone())),
            320,
            220,
        )
        .unwrap();
    host.bind_proposal_viewport("main", "viewport").unwrap();
    for entity in 1..=2 {
        let status = tauri::async_runtime::block_on(host.load_asset(
            "viewport",
            handle,
            entity,
            root.join(format!("pick-{entity}")),
            false,
        ))
        .unwrap();
        assert_eq!(status, threex_storage::AssetLoadStatus::Queued);
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while loaded.load(Ordering::Acquire) < 2 {
        assert!(Instant::now() < deadline, "pick fixtures did not load");
        std::thread::sleep(Duration::from_millis(2));
    }
}
