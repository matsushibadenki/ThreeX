//! Metal comparison using independent, visible Tauri WebviewWindows.
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use threex_core::{
    AssetId, Document, DocumentId, asset_command,
    asset_pages::{AssetManifest, DESCRIPTOR_BYTES, HEADER_BYTES, PageDescriptor, page_hash},
    texture_mips::{MipDescriptor, MipError, MipLayout, TexturedVertex},
};
use threex_renderer::{
    QualityProfile,
    asset_pages::PageFailure,
    native::{SurfaceBackend, WgpuSurface},
    streaming::RequestBudget,
};

const FULL_BUDGET: RequestBudget = RequestBudget {
    requests: 32,
    visits: 256,
    bytes: 1 << 20,
};
const WARMUP: Duration = Duration::from_secs(2);
const TRIAL: Duration = Duration::from_secs(4);

fn geometry() -> (Document, AssetManifest, Vec<u8>) {
    let root: Vec<_> = [-0.7f32, -0.7, 0.99, 0.7, -0.7, 0.99, 0.0, 0.7, 0.99]
        .into_iter()
        .flat_map(f32::to_le_bytes)
        .chain([0u32, 1, 2].into_iter().flat_map(u32::to_le_bytes))
        .collect();
    let offset = (HEADER_BYTES + 2 * DESCRIPTOR_BYTES) as u64;
    let descriptor = |index: u64| PageDescriptor {
        offset: offset + index * root.len() as u64,
        length: root.len() as u64,
        vertices: 3,
        indices: 3,
        error: if index == 0 { 1. } else { 0. },
        hash: page_hash(&root),
    };
    let (reference, metadata) = AssetManifest::encode(
        AssetId::from_bytes([1; 16]).unwrap(),
        1,
        [-0.7, -0.7, 0.98, 0.7, 0.7, 1.],
        offset + 2 * root.len() as u64,
        &[descriptor(0), descriptor(1)],
    )
    .unwrap();
    let mut doc = Document::default();
    doc.bind_document_id(DocumentId::from_bytes([2; 16]).unwrap())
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
    doc.commit(
        0,
        &[create, update, asset_command(1, Some(reference))].concat(),
    )
    .unwrap();
    (
        doc,
        AssetManifest::decode(&metadata, reference).unwrap(),
        root,
    )
}

fn configure(
    surface: &mut WgpuSurface,
    doc: &Document,
    manifest: &AssetManifest,
    root: &[u8],
) -> u64 {
    assert!(
        surface
            .upload_asset(
                doc,
                1,
                manifest.clone(),
                0,
                manifest
                    .decode_page(0, root.to_vec())
                    .map_err(|_| PageFailure::InvalidPage)
            )
            .unwrap()
            .ready
    );
    assert_eq!(
        surface
            .upload_asset(doc, 1, manifest.clone(), 1, Err(PageFailure::InvalidPage))
            .unwrap()
            .failure,
        Some(PageFailure::InvalidPage)
    );
    let renderer = surface.renderer_mut();
    assert!(renderer.set_gpu_timing(true));
    let coarse = [20, 180, 60, 255].repeat(16);
    let fine = [180, 20, 60, 255].repeat(64);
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
    layer.set_budgets(320, 256).unwrap();
    let texture = layer.register(&device, &queue, layout, &coarse).unwrap();
    // Back-to-front opaque quads make the identical scene fragment-heavy on both surfaces.
    for depth in (1..=48).rev() {
        let vertices = [[-1., -1.], [1., -1.], [1., 1.], [-1., 1.]].map(|[x, y]| TexturedVertex {
            position: [x, y, depth as f32 / 50.],
            uv: [(x + 1.) / 2., (1. - y) / 2.],
        });
        layer
            .add_mesh(&device, texture, &vertices, &[0, 1, 2, 0, 2, 3])
            .unwrap();
    }
    texture
}

fn frame(surface: &mut WgpuSurface, doc: &Document, texture: u64, heavy: bool) -> Option<f64> {
    let mut camera: [f32; 16] = [
        1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.,
    ];
    // In light phases the geometry remains on screen while most textured fragments are clipped.
    if !heavy {
        camera[0] = 0.05;
        camera[5] = 0.05;
    }
    surface.draw(doc.scene(), &camera).unwrap();
    let renderer = surface.renderer_mut();
    assert!(renderer.view_draw_status().drawn.triangles > 0);
    let device = renderer.device.clone();
    let queue = renderer.queue.clone();
    let layer = renderer.textured_scene();
    for page in layer.take_requests() {
        assert_eq!(
            layer.complete(&device, &queue, page, Err(MipError::Checksum)),
            Err(MipError::Checksum)
        );
    }
    assert_eq!(layer.drawn_mip(texture), Some(1));
    renderer
        .take_gpu_timing()
        .map(|sample| (sample.culling_ns + sample.drawing_ns + sample.hiz_build_ns) / 1e6)
}

fn measure(
    surface: &mut WgpuSurface,
    doc: &Document,
    texture: u64,
    heavy: bool,
    duration: Duration,
) -> Vec<f64> {
    let start = Instant::now();
    let mut samples = Vec::new();
    while start.elapsed() < duration {
        samples.extend(frame(surface, doc, texture, heavy));
    }
    samples.sort_unstable_by(f64::total_cmp);
    assert!(samples.len() >= 5, "missing GPU samples: {}", samples.len());
    samples
}

fn summary(name: &str, samples: &[f64], size: (u32, u32)) {
    println!(
        "{name}: n={} internal={}x{} median={:.3}ms p95={:.3}ms",
        samples.len(),
        size.0,
        size.1,
        samples[samples.len() / 2],
        samples[(samples.len() - 1) * 95 / 100]
    );
}

fn compare_profiles(
    surface: &mut WgpuSurface,
    doc: &Document,
    manifest: &AssetManifest,
    texture: u64,
    size: (u32, u32),
) {
    frame(surface, doc, texture, true);
    println!(
        "Detected native profile: {:?}",
        surface.renderer_mut().quality_profile()
    );
    surface.set_adaptive_quality(None);
    let profiles = [
        QualityProfile::Standard,
        QualityProfile::Battery,
        QualityProfile::LowPower,
        QualityProfile::SustainedLoad,
    ];
    for index in [0, 1, 2, 3, 3, 2, 1, 0] {
        let profile = profiles[index];
        surface.set_quality_profile_override(Some(profile));
        measure(surface, doc, texture, true, WARMUP);
        let samples = measure(surface, doc, texture, true, TRIAL);
        let renderer = surface.renderer_mut();
        let actual = renderer.rendered_size();
        let factor = [8, 8, 4, 4][index];
        assert_eq!(actual, (size.0 * factor / 8, size.1 * factor / 8));
        assert_eq!(renderer.quality_profile(), profile);
        assert_eq!(
            renderer.geometry_prefetch_budget(FULL_BUDGET).requests,
            FULL_BUDGET.requests >> index
        );
        assert!(surface.asset_resident(manifest.reference(), 0));
        assert!(!surface.asset_resident(manifest.reference(), 1));
        summary(&format!("profile={profile:?}"), &samples, actual);
    }
    println!("PASS profiles: all four floors presented, root LOD and coarse mip retained");
}

fn run(
    mut surfaces: [WgpuSurface; 2],
    size: (u32, u32),
    stress: Duration,
    adjacent_only: bool,
    boundary: bool,
    profiles: bool,
) {
    let (doc, manifest, root) = geometry();
    let textures = surfaces.each_mut().map(|surface| {
        surface.configure(size.0, size.1).unwrap();
        configure(surface, &doc, &manifest, &root)
    });
    surfaces[0].renderer_mut().set_dynamic_resolution(false);
    surfaces[1].renderer_mut().set_dynamic_resolution(true);
    println!("Metal native output={}x{}", size.0, size.1);
    if profiles {
        compare_profiles(&mut surfaces[1], &doc, &manifest, textures[1], size);
        return;
    }
    for surface in &mut surfaces {
        surface.set_quality_profile_override(Some(QualityProfile::Standard));
    }
    if !adjacent_only {
        for index in [0, 1, 1, 0] {
            let surface = &mut surfaces[index];
            let texture = textures[index];
            // Force the same bottom LOD/streaming tier on both windows to isolate resolution.
            assert!(surface.set_adaptive_quality(Some(Duration::from_nanos(1))));
            measure(surface, &doc, texture, true, WARMUP);
            assert_eq!(
                surface
                    .renderer_mut()
                    .geometry_prefetch_budget(FULL_BUDGET)
                    .requests,
                4
            );
            let size = surface.renderer_mut().rendered_size();
            let samples = measure(surface, &doc, texture, true, TRIAL);
            summary(
                if index == 0 {
                    "resolution-off"
                } else {
                    "resolution-on"
                },
                &samples,
                size,
            );
            assert!(surface.asset_resident(manifest.reference(), 0));
            assert!(!surface.asset_resident(manifest.reference(), 1));
        }
        assert_eq!(surfaces[0].renderer_mut().rendered_size(), size);
        assert_eq!(
            surfaces[1].renderer_mut().rendered_size(),
            (size.0 / 2, size.1 / 2)
        );
    }

    let surface = &mut surfaces[1];
    let texture = textures[1];
    surface.set_adaptive_quality(None);
    let low = measure(surface, &doc, texture, false, WARMUP);
    let high = measure(surface, &doc, texture, true, WARMUP);
    let (light_ms, heavy_ms) = (low[low.len() / 2], high[high.len() / 2]);
    let budget_ms = light_ms + (heavy_ms - light_ms) * 0.65;
    println!("calibration light={light_ms:.3}ms heavy={heavy_ms:.3}ms target={budget_ms:.3}ms");
    for prediction in [false, true] {
        assert!(surface.set_adaptive_quality(Some(Duration::from_secs_f64(budget_ms / 1000.))));
        surface
            .renderer_mut()
            .set_adaptive_quality_prediction(prediction);
        stress_test(
            surface,
            &doc,
            &manifest,
            texture,
            stress,
            (budget_ms, prediction, boundary),
        );
    }
}

fn stress_test(
    surface: &mut WgpuSurface,
    doc: &Document,
    manifest: &AssetManifest,
    texture: u64,
    stress: Duration,
    (budget_ms, prediction, boundary): (f64, bool, bool),
) {
    let start = Instant::now();
    let mut changes = 0;
    let mut frames = 0usize;
    let mut phases = 0;
    let mut previous = 32;
    let mut reversals = 0;
    let mut direction = None;
    let mut lowest = previous;
    let mut recovered = false;
    let mut last_change: Option<Instant> = None;
    let mut shortest = Duration::MAX;
    while start.elapsed() < stress {
        let phase = if boundary {
            0
        } else {
            start.elapsed().as_secs() / 5
        };
        if phases != phase + 1 {
            println!("phase={phase} cap={previous} changes={changes}");
            phases = phase + 1;
            direction = None;
        }
        // Short pulses are layered onto sustained five-second changes in load.
        let pulse = frames.is_multiple_of(8);
        // Controlled boundary: the upper tier keeps a wider projected workload.
        // This models a visible detail cut that becomes expensive when restored.
        let heavy = if boundary {
            previous == FULL_BUDGET.requests
        } else {
            phase.is_multiple_of(2) != pulse
        };
        frame(surface, doc, texture, heavy);
        frames += 1;
        let step = surface
            .renderer_mut()
            .geometry_prefetch_budget(FULL_BUDGET)
            .requests;
        lowest = lowest.min(step);
        recovered |= step > lowest;
        if previous != step {
            let now = Instant::now();
            if let Some(last) = last_change {
                shortest = shortest.min(now - last);
            }
            last_change = Some(now);
            changes += 1;
            let rising = step > previous;
            reversals += usize::from(direction.is_some_and(|last| last != rising));
            direction = Some(rising);
            previous = step;
        }
    }
    assert!(
        lowest < 32 && (boundary || recovered),
        "lowest={lowest} recovered={recovered} changes={changes}"
    );
    assert!(
        boundary || changes <= phases * 4,
        "quality changes={changes}, phases={phases}"
    );
    assert!(surface.asset_resident(manifest.reference(), 0));
    assert!(!surface.asset_resident(manifest.reference(), 1));
    println!(
        "PASS prediction={prediction} boundary={boundary} reversals={reversals} stress={:.1}s target={budget_ms:.3}ms frames={frames} phases={phases} quality_changes={changes} shortest_gap_ms={:.1} LOD=root mip=coarse",
        start.elapsed().as_secs_f64(),
        shortest.as_secs_f64() * 1000.
    );
}

fn main() {
    let seconds = std::env::var("THREEX_STRESS_SECONDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(60_u64)
        .max(10);
    let boundary = std::env::args().any(|arg| arg == "--boundary");
    let profiles = std::env::args().any(|arg| arg == "--profiles");
    let adjacent_only = boundary || std::env::args().any(|arg| arg == "--adjacent-only");
    tauri::Builder::default()
        .setup(move |app| {
            let windows = ["resolution-off", "resolution-on"].map(|label| {
                Arc::new(
                    tauri::WebviewWindowBuilder::new(
                        app,
                        label,
                        tauri::WebviewUrl::App("index.html".into()),
                    )
                    .title(label)
                    .inner_size(880., 620.)
                    .resizable(false)
                    .build()
                    .unwrap(),
                )
            });
            let size = windows[0].inner_size().unwrap();
            assert_eq!(windows[1].inner_size().unwrap(), size);
            let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
                backends: wgpu::Backends::METAL,
                ..Default::default()
            });
            let surfaces = windows.map(|window| {
                let surface = instance.create_surface(window).unwrap();
                tauri::async_runtime::block_on(WgpuSurface::prepare(&instance, surface)).unwrap()
            });
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run(
                        surfaces,
                        (size.width, size.height),
                        Duration::from_secs(seconds),
                        adjacent_only,
                        boundary,
                        profiles,
                    )
                }));
                handle.exit(if result.is_ok() { 0 } else { 1 });
            });
            Ok(())
        })
        .run(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
}
