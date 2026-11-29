use super::*;
use threex_core::asset_pages::AssetManifest;

pub(super) fn device(timestamps: bool) -> (wgpu::Device, wgpu::Queue) {
    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_features: if timestamps {
            GPU_TIMING_FEATURES
        } else {
            wgpu::Features::empty()
        },
        ..Default::default()
    }))
    .unwrap()
}

pub(super) fn texture(renderer: &Renderer) -> wgpu::Texture {
    renderer.device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d {
            width: 64,
            height: 64,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    })
}

fn upload(
    renderer: &mut Renderer,
    doc: &Document,
    manifest: &AssetManifest,
    node: u32,
    bytes: Vec<u8>,
    compact: bool,
) -> Result<ResourceHandle, PageFailure> {
    let PageAdmission::Load(request) =
        renderer.request_asset_page_format(doc, 1, manifest.clone(), node, compact)?
    else {
        panic!()
    };
    let page = if compact {
        manifest.decode_gpu_page(node, bytes)
    } else {
        manifest.decode_page(node, bytes)
    };
    renderer.complete_asset_page(doc, request, page.map_err(|_| PageFailure::InvalidPage))
}

pub(super) fn draw(renderer: &mut Renderer, doc: &Document, texture: &wgpu::Texture) {
    let mut vp = threex_core::identity();
    vp[0][0] = 0.75;
    vp[1][1] = 0.75;
    vp[2][2] = 0.25;
    vp[3][2] = 0.5;
    renderer.render(
        doc.scene(),
        &texture.create_view(&Default::default()),
        64,
        64,
        &bytemuck::cast(vp),
    );
}

pub(super) fn pixels(renderer: &Renderer, texture: &wgpu::Texture) -> Vec<u8> {
    let buffer = renderer.device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: 64 * 256,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = renderer.device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(256),
                rows_per_image: None,
            },
        },
        texture.size(),
    );
    renderer.queue.submit([encoder.finish()]);
    let (send, recv) = std::sync::mpsc::channel();
    buffer
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |result| {
            send.send(result).unwrap()
        });
    renderer
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    recv.recv().unwrap().unwrap();
    buffer.slice(..).get_mapped_range().to_vec()
}

#[test]
#[ignore = "requires hardware GPU adapter"]
fn hardware_quantized_asset_pixels_and_corrupt_fallback() {
    let (device, queue) = device(false);
    device.push_error_scope(wgpu::ErrorFilter::Validation);
    let mut renderer = Renderer::new(device, queue, wgpu::TextureFormat::Rgba8Unorm);
    let target = texture(&renderer);
    let (quantized, pages) = asset_pages::hierarchy_tests::fixture_format(4, true);
    let (legacy, raw) = asset_pages::hierarchy_tests::fixture_format(4, false);
    let doc = asset_pages::tests::document(quantized.reference());
    let old = asset_pages::tests::document(legacy.reference());
    let mut corrupt = pages[0].clone();
    corrupt[0] ^= 0xff;
    assert_eq!(
        upload(&mut renderer, &doc, &quantized, 0, corrupt, true),
        Err(PageFailure::InvalidPage)
    );
    assert_eq!(
        renderer.asset_pages.select(&quantized, false).lod,
        asset_pages::Lod::BoundsProxy
    );
    draw(&mut renderer, &doc, &target);
    let proxy = pixels(&renderer, &target);
    upload(&mut renderer, &doc, &quantized, 0, pages[0].clone(), true).unwrap();
    draw(&mut renderer, &doc, &target);
    let root = pixels(&renderer, &target);
    assert_ne!(proxy, root);
    let mut corrupt = pages[1].clone();
    corrupt[0] ^= 0xff;
    assert_eq!(
        upload(&mut renderer, &doc, &quantized, 1, corrupt, true),
        Err(PageFailure::InvalidPage)
    );
    draw(&mut renderer, &doc, &target);
    assert!(
        renderer
            .asset_pages
            .select_cut(&quantized, Default::default(), |_, _| true)
            .iter()
            .all(|page| page.lod == asset_pages::Lod::Root)
    );
    assert_eq!(pixels(&renderer, &target), root);
    for node in 1..3 {
        upload(
            &mut renderer,
            &doc,
            &quantized,
            node,
            pages[node as usize].clone(),
            true,
        )
        .unwrap();
    }
    draw(&mut renderer, &doc, &target);
    let compact_pixels = pixels(&renderer, &target);
    renderer.clear_assets();
    for node in 0..3 {
        upload(
            &mut renderer,
            &doc,
            &quantized,
            node,
            pages[node as usize].clone(),
            false,
        )
        .unwrap();
    }
    draw(&mut renderer, &doc, &target);
    assert_eq!(pixels(&renderer, &target), compact_pixels);
    renderer.clear_assets();
    for node in 0..3 {
        upload(
            &mut renderer,
            &old,
            &legacy,
            node,
            raw[node as usize].clone(),
            false,
        )
        .unwrap();
    }
    draw(&mut renderer, &old, &target);
    assert_eq!(pixels(&renderer, &target), compact_pixels);
    assert!(pollster::block_on(renderer.device.pop_error_scope()).is_none());
}

#[test]
#[ignore = "requires hardware GPU timestamps"]
fn hardware_quantized_residency_and_draw_comparison() {
    use threex_core::{
        cluster_builder::SimplifiedClusters,
        hierarchy_asset::{HierarchyManifest, encode_quantized_page},
        lod_hierarchy::{LodHierarchy, LodNode},
        simplify::{SimplifiedMesh, SimplifyStop},
    };
    const SIDE: u32 = 128;
    let vertices = (0..SIDE * SIDE)
        .map(|i| [(i % SIDE) as f32 / 127., (i / SIDE) as f32 / 127., 0.])
        .collect();
    let mut triangles = Vec::new();
    for y in 0..SIDE - 1 {
        for x in 0..SIDE - 1 {
            let a = y * SIDE + x;
            triangles.extend([[a, a + 1, a + SIDE], [a + 1, a + SIDE + 1, a + SIDE]]);
        }
    }
    let source = SimplifiedClusters {
        vertices,
        hierarchy: LodHierarchy::new(
            vec![LodNode {
                bounds: [0., 0., 0., 1., 1., 0.],
                error: 0.,
                page: 0,
                children: vec![],
            }],
            1,
        )
        .unwrap(),
        meshes: vec![SimplifiedMesh {
            triangles,
            error: 0.,
            vertex_remap: Default::default(),
            attempts: 0,
            stop: SimplifyStop::Target,
        }],
    };
    let (metadata, header) = HierarchyManifest::prepare_quantized(
        threex_core::AssetId::from_bytes([97; 16]).unwrap(),
        1,
        &source,
    )
    .unwrap();
    let manifest = AssetManifest::decode(&header, metadata.reference()).unwrap();
    let payload = encode_quantized_page(&source, 0).unwrap().1;
    let doc = asset_pages::tests::document(manifest.reference());
    let (device, queue) = device(true);
    device.push_error_scope(wgpu::ErrorFilter::Validation);
    let mut renderer = Renderer::new(device, queue, wgpu::TextureFormat::Rgba8Unorm);
    let target = texture(&renderer);
    assert!(renderer.set_gpu_timing(true));
    let mut results = [Vec::new(), Vec::new()];
    for round in 0..4 {
        for compact in [round % 2 == 1, round % 2 == 0] {
            renderer.clear_assets();
            let handle =
                upload(&mut renderer, &doc, &manifest, 0, payload.clone(), compact).unwrap();
            let mesh = renderer.asset_pages.get(handle).unwrap();
            let bytes = mesh.vertices.size()
                + mesh.indices.size()
                + if mesh.quantized.is_some() { 64 } else { 0 };
            assert_eq!(renderer.asset_page_status().resident_bytes, bytes);
            for i in 0..20 {
                draw(&mut renderer, &doc, &target);
                renderer
                    .device
                    .poll(wgpu::PollType::wait_indefinitely())
                    .unwrap();
                let timing = if let Some(timing) = renderer.take_gpu_timing() {
                    timing
                } else {
                    renderer
                        .device
                        .poll(wgpu::PollType::wait_indefinitely())
                        .unwrap();
                    renderer.take_gpu_timing().unwrap()
                };
                assert!(timing.drawing_ns > 0.);
                if i >= 5 {
                    results[usize::from(compact)].push(timing.drawing_ns / 1_000_000.);
                }
            }
            if round == 0 {
                println!("compact={compact}: resident {bytes} bytes");
            }
        }
    }
    for (compact, samples) in results.iter_mut().enumerate() {
        samples.sort_by(f64::total_cmp);
        println!(
            "compact={compact}: draw median {:.3} ms, p95 {:.3} ms",
            (samples[29] + samples[30]) / 2.,
            samples[56]
        );
    }
    assert!(pollster::block_on(renderer.device.pop_error_scope()).is_none());
}

#[test]
#[ignore = "G08-C requires an accessible hardware GPU"]
fn hardware_unique_geometry_stays_within_streaming_budget() {
    use threex_core::{
        cluster_builder::SimplifiedClusters,
        hierarchy_asset::{HierarchyManifest, encode_page},
        lod_hierarchy::{LodHierarchy, LodNode},
        simplify::{SimplifiedMesh, SimplifyStop},
    };

    const PAGES: usize = 31;
    const TRIANGLES_PER_PAGE: usize = 256;
    // Every split tiles its parent exactly. Build the hierarchy first, then
    // tessellate each node independently to give each page a unique payload.
    let mut regions = vec![[[-0.95, -0.8, 0.], [0.95, -0.8, 0.], [0., 0.9, 0.]]];
    let split = |[a, b, c]: [[f32; 3]; 3]| {
        let midpoint = std::array::from_fn(|axis| (a[axis] + b[axis]) * 0.5);
        [[a, midpoint, c], [midpoint, b, c]]
    };
    let mut nodes = Vec::new();
    let mut vertices = Vec::new();
    let mut meshes = Vec::new();
    for id in 0..PAGES {
        let region = regions[id];
        let children = if 2 * id + 1 < PAGES {
            regions.extend(split(region));
            vec![2 * id + 1, 2 * id + 2]
        } else {
            vec![]
        };
        nodes.push(LodNode {
            bounds: std::array::from_fn(|lane| {
                let axis = lane % 3;
                let coordinates = region.map(|vertex| vertex[axis]);
                if lane < 3 {
                    coordinates.into_iter().reduce(f32::min).unwrap()
                } else {
                    coordinates.into_iter().reduce(f32::max).unwrap()
                }
            }),
            error: if children.is_empty() { 0. } else { 1. },
            page: id as u32,
            children,
        });
        let mut tiles = vec![region];
        while tiles.len() < TRIANGLES_PER_PAGE {
            tiles = tiles.into_iter().flat_map(split).collect();
        }
        let triangles = tiles
            .into_iter()
            .map(|tile| {
                let first = vertices.len() as u32;
                vertices.extend(tile);
                [first, first + 1, first + 2]
            })
            .collect();
        meshes.push(SimplifiedMesh {
            triangles,
            error: 0.,
            vertex_remap: Default::default(),
            attempts: 0,
            stop: SimplifyStop::Target,
        });
    }
    let source = SimplifiedClusters {
        vertices,
        hierarchy: LodHierarchy::new(nodes, PAGES).unwrap(),
        meshes,
    };
    let (header, metadata) = HierarchyManifest::prepare(
        threex_core::AssetId::from_bytes([92; 16]).unwrap(),
        1,
        &source,
    )
    .unwrap();
    let manifest = AssetManifest::decode(&metadata, header.reference()).unwrap();
    let descriptor = |id| manifest.page(id).unwrap();
    let hashes: std::collections::HashSet<_> =
        (0..PAGES as u32).map(|id| descriptor(id).hash).collect();
    assert_eq!(hashes.len(), PAGES);
    let total: u64 = (0..PAGES as u32).map(|id| descriptor(id).length).sum();
    let page_budget = descriptor(0).length.max(descriptor(1).length);
    let resident_budget = 2 * page_budget;
    assert!(total > 10 * resident_budget);

    let (device, queue) = device(false);
    device.push_error_scope(wgpu::ErrorFilter::Validation);
    let mut renderer = Renderer::new(device, queue, wgpu::TextureFormat::Rgba8Unorm);
    let target = texture(&renderer);
    let doc = asset_pages::tests::document(manifest.reference());
    renderer.set_asset_page_budget(resident_budget, 2);

    let mut vp = threex_core::identity();
    vp[0][0] = 0.75;
    vp[1][1] = 0.75;
    vp[2][2] = 0.25;
    vp[3][2] = 0.5;
    let view = streaming::StreamingView {
        camera: bytemuck::cast::<_, [f32; 16]>(vp).map(f32::to_bits),
        size: [64; 2],
        error_pixels: 1f32.to_bits(),
    };
    let mut budget = streaming::RequestBudget {
        requests: 6,
        visits: 7,
        bytes: 6 * page_budget,
    };
    let plan = streaming::plan(&manifest, &threex_core::identity(), view, &mut budget);
    let planned_bytes: u64 = plan.pages.iter().map(|&id| descriptor(id).length).sum();
    assert_eq!(plan.pages.len(), 6);
    assert!(plan.visited <= 7 && planned_bytes <= 6 * page_budget);

    let mut peak_pending = 0;
    let mut peak_resident = 0;
    let mut uploaded_bytes = 0;
    let mut submit = |renderer: &mut Renderer, request, id| {
        let payload = encode_page(&source, id).unwrap().1;
        let page = manifest.decode_page(id, payload).unwrap();
        let bytes = (page.vertex_bytes().len() + page.index_bytes().len()) as u64;
        assert!(bytes <= page_budget);
        let handle = renderer
            .complete_asset_page(&doc, request, Ok(page))
            .unwrap();
        let mesh = renderer.asset_pages.get(handle).unwrap();
        assert_eq!(bytes, mesh.vertices.size() + mesh.indices.size());
        uploaded_bytes += bytes;
        let status = renderer.asset_page_status();
        peak_resident = peak_resident.max(status.resident_bytes);
        assert!(
            status.resident_bytes <= status.reserved_bytes
                && status.reserved_bytes <= resident_budget
        );
    };
    let mut enqueue = |renderer: &mut Renderer, id| {
        let result = renderer.request_asset_page(&doc, 1, manifest.clone(), id);
        let status = renderer.asset_page_status();
        peak_pending = peak_pending.max(status.pending_pages);
        assert!(status.pending_pages <= 1 && status.resident_pages + status.pending_pages <= 2);
        assert!(
            status.resident_bytes <= status.reserved_bytes
                && status.reserved_bytes <= resident_budget
        );
        result
    };
    let PageAdmission::Load(root) = enqueue(&mut renderer, 0).unwrap() else {
        panic!()
    };
    submit(&mut renderer, root, 0);
    draw(&mut renderer, &doc, &target);
    let root_image = pixels(&renderer, &target);
    assert!(
        root_image
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| pixel != &root_image[..4])
    );

    let first = plan.pages[0];
    let PageAdmission::Load(detail) = enqueue(&mut renderer, first).unwrap() else {
        panic!()
    };
    // While one child is queued, its sibling and deeper candidates cannot fit.
    for &id in &plan.pages[1..] {
        assert_eq!(enqueue(&mut renderer, id), Err(PageFailure::Capacity));
    }
    draw(&mut renderer, &doc, &target);
    assert_eq!(pixels(&renderer, &target), root_image);

    submit(&mut renderer, detail, first);
    assert_eq!(
        enqueue(&mut renderer, plan.pages[1]),
        Err(PageFailure::Capacity)
    );
    let cut = renderer
        .asset_pages
        .select_cut(&manifest, Default::default(), |_, _| true);
    assert_eq!(cut.len(), 1);
    assert_eq!(cut[0].lod, asset_pages::Lod::Root);
    draw(&mut renderer, &doc, &target);
    assert_eq!(pixels(&renderer, &target), root_image);
    assert!(renderer.frame_work().direct_draws + renderer.frame_work().indirect_draws > 0);
    assert!(uploaded_bytes <= 2 * page_budget);
    assert!(pollster::block_on(renderer.device.pop_error_scope()).is_none());
    println!(
        "G08-C pages={PAGES} dataset={total} resident={peak_resident}/{resident_budget} pending={peak_pending}/1 planned={planned_bytes} uploaded={uploaded_bytes} per_page_limit={page_budget}"
    );
}
