use super::*;
use crate::{asset_pages::read_meter, hierarchy_asset::write_hierarchy_asset};
use std::time::Duration;
use threex_core::{AssetId, Document, DocumentId, asset_command};
use threex_renderer::{Renderer, asset_pages::PageAdmission, resource_handles::ResourcePool};

#[path = "../../test_support/g08.rs"]
mod fixture_support;
use fixture_support::{TILE_ROUTE, fixture};

const PAGES: usize = 31;

struct MeteredDisk {
    started: mpsc::Sender<()>,
    reads: mpsc::Sender<(u64, u64)>,
    gate: Arc<Mutex<()>>,
}

impl PageSource for MeteredDisk {
    fn read(&self, path: &Path, reference: AssetRef, level: u32) -> Loaded {
        self.read_known(path, reference, level, None)
    }

    fn read_known(
        &self,
        path: &Path,
        reference: AssetRef,
        level: u32,
        known: Option<&AssetManifest>,
    ) -> Loaded {
        self.started.send(()).unwrap();
        // Pause only before I/O to observe a reproducibly full waiting queue.
        drop(self.gate.lock().unwrap());
        read_meter::BYTES.set((0, 0));
        let loaded = DiskSource.read_known(path, reference, level, known);
        self.reads.send(read_meter::BYTES.get()).unwrap();
        loaded
    }
}

fn document(reference: AssetRef) -> Document {
    let mut doc = Document::default();
    doc.bind_document_id(DocumentId::from_bytes([92; 16]).unwrap())
        .unwrap();
    let mut create = [0u8; 64];
    create[0] = 1;
    create[4] = 1;
    let mut update = create;
    update[0] = 2;
    update[56] = 7;
    for offset in [32, 36, 40, 44, 48, 52] {
        update[offset..offset + 4].copy_from_slice(&1f32.to_le_bytes());
    }
    doc.commit(
        0,
        &[create, update, asset_command(1, Some(reference))].concat(),
    )
    .unwrap();
    doc
}

fn image(renderer: &mut Renderer, document: &Document, texture: &wgpu::Texture) -> Vec<u8> {
    image_at(renderer, document, texture, camera(0., 0.75))
}

fn camera(x: f32, zoom: f32) -> [f32; 16] {
    let mut camera = [0.; 16];
    for (index, value) in [
        (0, zoom),
        (5, zoom),
        (10, 0.25),
        (12, x),
        (14, 0.5),
        (15, 1.),
    ] {
        camera[index] = value;
    }
    camera
}

fn image_at(
    renderer: &mut Renderer,
    document: &Document,
    texture: &wgpu::Texture,
    camera: [f32; 16],
) -> Vec<u8> {
    renderer.render(
        document.scene(),
        &texture.create_view(&Default::default()),
        64,
        64,
        &camera,
    );
    let bytes_per_row = 256;
    let readback = renderer.device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: 64 * u64::from(bytes_per_row),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = renderer.device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bytes_per_row),
                rows_per_image: None,
            },
        },
        texture.size(),
    );
    renderer.queue.submit([encoder.finish()]);
    let (send, recv) = mpsc::channel();
    readback
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |r| send.send(r).unwrap());
    renderer
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    recv.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
    readback.slice(..).get_mapped_range().to_vec()
}

#[test]
#[ignore = "G08-C requires a hardware GPU adapter"]
fn hardware_disk_queue_preserves_parent_lod() {
    let temp = crate::tests::Temp::new();
    let path = temp.0.join("g08.threex");
    let reference = write_hierarchy_asset(
        &path,
        AssetId::from_bytes([91; 16]).unwrap(),
        1,
        &fixture(PAGES),
        1 << 20,
    )
    .unwrap();
    let document = document(reference);
    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    assert_ne!(adapter.get_info().device_type, wgpu::DeviceType::Cpu);
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
    device.push_error_scope(wgpu::ErrorFilter::Validation);
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("G08-C"),
        size: wgpu::Extent3d {
            width: 64,
            height: 64,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let mut renderer = Renderer::new(device, queue, format);

    let (completion_tx, completion_rx) = mpsc::sync_channel(ASSET_LOAD_CAPACITY as usize);
    let (started_tx, started_rx) = mpsc::channel();
    let (read_tx, read_rx) = mpsc::channel();
    let gate = Arc::new(Mutex::new(()));
    let loader = Loader::new(
        completion_tx,
        Arc::new(MeteredDisk {
            started: started_tx,
            reads: read_tx,
            gate: gate.clone(),
        }),
    )
    .unwrap();
    let mut tickets = ResourcePool::<()>::new(ASSET_LOAD_CAPACITY);
    let timeout = Duration::from_secs(5);
    let task = |ticket, level, manifest| Task {
        priority: 0.,
        cancelled: false,
        ticket,
        path: path.clone(),
        reference,
        level,
        manifest,
    };
    let receive = || {
        let Envelope::Asset(completion) = completion_rx.recv_timeout(timeout).unwrap() else {
            panic!("expected native disk completion");
        };
        completion
    };
    let root_ticket = tickets.reserve().unwrap();
    loader.submit(task(root_ticket, 0, None)).unwrap();
    started_rx.recv_timeout(timeout).unwrap();
    let root = receive();
    assert_eq!(root.ticket, root_ticket);
    tickets.release(root.ticket);
    let manifest = Arc::new(root.loaded.manifest.unwrap());
    let page_bytes = manifest.page(0).unwrap().length;
    let metadata_bytes = manifest.page(0).unwrap().offset;
    assert_eq!(
        read_rx.recv_timeout(timeout).unwrap(),
        (metadata_bytes, page_bytes)
    );
    let hashes: std::collections::HashSet<_> = (0..PAGES as u32)
        .map(|id| manifest.page(id).unwrap().hash)
        .collect();
    assert_eq!(hashes.len(), PAGES);
    assert!(manifest.file_len() - metadata_bytes > 2 * page_bytes);

    let gpu_budget = 2 * page_bytes;
    renderer.set_asset_page_budget(gpu_budget, 2);
    let upload = |renderer: &mut Renderer, level, page: ValidatedPage| {
        let bytes = (page.vertex_bytes().len() + page.index_bytes().len()) as u64;
        assert!(bytes <= page_bytes);
        let PageAdmission::Load(request) = renderer
            .request_asset_page(&document, 1, (*manifest).clone(), level)
            .unwrap()
        else {
            panic!("expected upload reservation")
        };
        assert!(renderer.asset_page_status().reserved_bytes <= gpu_budget);
        renderer
            .complete_asset_page(&document, request, Ok(page))
            .unwrap();
        assert!(renderer.asset_page_status().resident_bytes <= gpu_budget);
        bytes
    };
    let mut uploaded = upload(&mut renderer, 0, root.loaded.page.unwrap());
    let parent = image(&mut renderer, &document, &target);
    assert!(
        parent
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| pixel != &parent[..4])
    );

    // Exercise the native lane with the same eight outstanding leases used by
    // the worker. Pause both readers to make the physical waiting depth exact.
    let guard = gate.lock().unwrap();
    for level in 1..=ASSET_LOAD_THREADS as u32 {
        loader
            .submit(task(
                tickets.reserve().unwrap(),
                level,
                Some(manifest.clone()),
            ))
            .unwrap();
    }
    for _ in 0..ASSET_LOAD_THREADS {
        started_rx.recv_timeout(timeout).unwrap();
    }
    for level in ASSET_LOAD_THREADS as u32 + 1..=ASSET_LOAD_CAPACITY {
        loader
            .submit(task(
                tickets.reserve().unwrap(),
                level,
                Some(manifest.clone()),
            ))
            .unwrap();
    }
    let waiting = loader.queue.0.lock().unwrap().0.len();
    assert_eq!(waiting + ASSET_LOAD_THREADS, ASSET_LOAD_CAPACITY as usize);
    assert!(tickets.reserve().is_none());
    drop(guard);

    let mut payload_bytes = page_bytes;
    let mut rejected = 0;
    // Completions can arrive out of order. Admit only the first root child,
    // then verify that every other loaded page is denied by the GPU pool.
    let mut details = (0..ASSET_LOAD_CAPACITY)
        .map(|_| receive())
        .collect::<Vec<_>>();
    details.sort_unstable_by_key(|completion| completion.level);
    for completion in details {
        let (metadata, payload) = read_rx.recv_timeout(timeout).unwrap();
        assert_eq!((metadata, payload), (0, page_bytes));
        payload_bytes += payload;
        tickets.release(completion.ticket);
        let page = completion.loaded.page.unwrap();
        if completion.level == 1 {
            uploaded += upload(&mut renderer, 1, page);
        } else {
            assert_eq!(
                renderer.request_asset_page(&document, 1, (*manifest).clone(), completion.level),
                Err(PageFailure::Capacity)
            );
            rejected += 1;
        }
        assert!(renderer.asset_page_status().reserved_bytes <= gpu_budget);
    }
    assert_eq!(rejected, ASSET_LOAD_CAPACITY - 1);
    assert_eq!(
        payload_bytes,
        (1 + u64::from(ASSET_LOAD_CAPACITY)) * page_bytes
    );
    assert_eq!(uploaded, gpu_budget);
    assert_eq!(renderer.asset_page_status().resident_bytes, gpu_budget);
    assert_eq!(image(&mut renderer, &document, &target), parent);
    assert!(pollster::block_on(renderer.device.pop_error_scope()).is_none());
    println!(
        "G08-C disk: pages={PAGES} waiting={waiting} active={ASSET_LOAD_THREADS} payload_read={payload_bytes} metadata_read={metadata_bytes} uploaded={uploaded} resident={gpu_budget} rejected={rejected}"
    );
}

#[test]
#[ignore = "G08-D requires a hardware GPU adapter"]
fn hardware_ssd_camera_cold_warm() {
    run_ssd_camera("default", Arc::new(DiskSource));
}

#[cfg(target_os = "macos")]
struct UncachedDisk;

#[cfg(target_os = "macos")]
impl PageSource for UncachedDisk {
    fn read(&self, path: &Path, reference: AssetRef, level: u32) -> Loaded {
        self.read_known(path, reference, level, None)
    }

    fn read_known(
        &self,
        path: &Path,
        reference: AssetRef,
        level: u32,
        known: Option<&AssetManifest>,
    ) -> Loaded {
        // These loader threads are dedicated to this source.
        crate::asset_pages::cache_probe::BYPASS.set(true);
        DiskSource.read_known(path, reference, level, known)
    }
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "G08-D requires macOS and an accessible hardware GPU adapter"]
fn hardware_ssd_camera_os_cache_policy() {
    run_ssd_camera("default", Arc::new(DiskSource));
    run_ssd_camera("no_cache", Arc::new(UncachedDisk));
}

fn run_ssd_camera(cache_policy: &str, source: Arc<dyn PageSource>) {
    use std::time::Instant;
    use threex_renderer::streaming::{self, RequestBudget, StreamingView};

    const SIZES: [usize; 3] = [127, 1023, 4095];
    const GPU_PAGES: u32 = 12;
    const PATH: [(f32, f32); 9] = [
        (0., 0.75),
        (0.65, 1.65),
        (1.35, 2.5),
        (0.6, 3.),
        (0., 3.),
        (-0.6, 3.),
        (-1.35, 2.5),
        (-0.65, 1.65),
        (0., 0.75),
    ];
    let temp = crate::tests::Temp::new();
    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    let adapter_info = adapter.get_info();
    assert_ne!(adapter_info.device_type, wgpu::DeviceType::Cpu);
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
    device.push_error_scope(wgpu::ErrorFilter::Validation);
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("G08-D"),
        size: wgpu::Extent3d {
            width: 64,
            height: 64,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let (completion_tx, completion_rx) = mpsc::sync_channel(ASSET_LOAD_CAPACITY as usize);
    let loader = Loader::new(completion_tx, source).unwrap();
    println!(
        "adapter={adapter_info:?} target=64x64 gpu_pages={GPU_PAGES} poses={}",
        PATH.len()
    );
    println!(
        "cache_policy,pages,file_bytes,manifest_sha256,trial,phase,first_visible_ms,hits,requests,hit_pct,io_count,io_bytes,io_p50_ms,io_p95_ms,io_p99_ms,io_max_ms,evicted_pages,evicted_page_reloads,repeat_detail_reads"
    );
    for pages in SIZES {
        let path = temp.0.join(format!("g08-d-{pages}.threex"));
        let reference = write_hierarchy_asset(
            &path,
            AssetId::from_bytes([93; 16]).unwrap(),
            1,
            &fixture(pages),
            64 << 20,
        )
        .unwrap();
        let file_bytes = std::fs::metadata(&path).unwrap().len();
        let document = document(reference);
        let mut tickets = ResourcePool::<()>::new(1);
        let mut load = |level, known| {
            let ticket = tickets.reserve().unwrap();
            let start = Instant::now();
            loader
                .submit(Task {
                    priority: 0.,
                    cancelled: false,
                    ticket,
                    path: path.clone(),
                    reference,
                    level,
                    manifest: known,
                })
                .unwrap();
            let Envelope::Asset(result) =
                completion_rx.recv_timeout(Duration::from_secs(5)).unwrap()
            else {
                panic!("expected native disk completion")
            };
            let elapsed = start.elapsed().as_secs_f64() * 1000.;
            assert_eq!((result.ticket, result.level), (ticket, level));
            assert!(tickets.release(ticket));
            (result.loaded, elapsed)
        };

        for trial in 1..=3 {
            let mut renderer = Renderer::new(device.clone(), queue.clone(), format);
            let gpu_budget = u64::from(GPU_PAGES) * 12_288;
            renderer.set_asset_page_budget(gpu_budget, GPU_PAGES);
            let mut manifest: Option<Arc<AssetManifest>> = None;
            let mut expected_plan = Vec::new();
            let mut cold_hits = 0;
            let mut resident_details = std::collections::HashSet::new();
            let mut root_pixels = Vec::new();
            for phase in ["cold", "warm", "warm_evict"] {
                let warm = phase != "cold";
                let mut evicted = std::collections::HashSet::new();
                let mut read_details = std::collections::HashSet::new();
                let mut evicted_pages = 0;
                let mut evicted_reloads = 0;
                let mut repeat_detail_reads = 0;
                let mut samples = Vec::new();
                let mut io_bytes = 0;
                let mut hits = 0;
                let mut requests = 1;
                let first = Instant::now();
                if warm {
                    let known = manifest.as_ref().unwrap();
                    assert!(matches!(
                        renderer.request_asset_page(&document, 1, (**known).clone(), 0),
                        Ok(PageAdmission::Resident(_))
                    ));
                    hits += 1;
                } else {
                    let (loaded, ms) = load(0, None);
                    let known = Arc::new(loaded.manifest.unwrap());
                    let root = known.page(0).unwrap();
                    io_bytes += root.offset + root.length;
                    samples.push(ms);
                    let PageAdmission::Load(request) = renderer
                        .request_asset_page(&document, 1, (*known).clone(), 0)
                        .unwrap()
                    else {
                        panic!("empty GPU cache must miss")
                    };
                    renderer
                        .complete_asset_page(&document, request, loaded.page)
                        .unwrap();
                    manifest = Some(known);
                }
                let picture = image_at(
                    &mut renderer,
                    &document,
                    &target,
                    camera(PATH[0].0, PATH[0].1),
                );
                let first_visible = first.elapsed().as_secs_f64() * 1000.;
                assert!(
                    picture
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .any(|pixel| pixel != &picture[..4])
                );
                if !warm {
                    root_pixels = picture.clone();
                }
                let known = manifest.as_ref().unwrap();
                let hashes: std::collections::HashSet<_> = (0..pages as u32)
                    .map(|level| known.page(level).unwrap().hash)
                    .collect();
                assert_eq!(hashes.len(), pages);
                let metadata_hash = reference
                    .hash()
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>();
                for (pose, (x, zoom)) in PATH.into_iter().enumerate() {
                    let vp = camera(x, zoom);
                    if phase == "warm_evict" && [2, 5, 8].contains(&pose) {
                        evicted_pages += resident_details.len();
                        evicted.extend(resident_details.drain());
                        renderer.evict_asset_detail(reference);
                        let status = renderer.asset_page_status();
                        assert_eq!(status.resident_pages, 1);
                        assert_eq!(
                            image_at(
                                &mut renderer,
                                &document,
                                &target,
                                camera(PATH[0].0, PATH[0].1)
                            ),
                            root_pixels
                        );
                    }
                    // Keep the same streaming budget at each camera pose.
                    let plan = streaming::plan(
                        known,
                        &threex_core::identity(),
                        StreamingView {
                            camera: vp.map(f32::to_bits),
                            size: [64; 2],
                            error_pixels: 1f32.to_bits(),
                        },
                        &mut RequestBudget {
                            requests: 32,
                            visits: 64,
                            bytes: 32 * 12_288,
                        },
                    );
                    assert!(!plan.pages.is_empty());
                    if warm {
                        assert_eq!(plan.pages, expected_plan[pose]);
                    } else {
                        expected_plan.push(plan.pages.clone());
                    }
                    for level in plan.pages {
                        requests += 1;
                        match renderer.request_asset_page(&document, 1, (**known).clone(), level) {
                            Ok(PageAdmission::Resident(_)) => hits += 1,
                            admission => {
                                // Native disk loading can precede final GPU admission.
                                let (loaded, ms) = load(level, Some(known.clone()));
                                samples.push(ms);
                                repeat_detail_reads += usize::from(!read_details.insert(level));
                                evicted_reloads += usize::from(evicted.remove(&level));
                                io_bytes += known.page(level).unwrap().length;
                                let page = loaded.page.unwrap();
                                match admission {
                                    Ok(PageAdmission::Load(request)) => {
                                        renderer
                                            .complete_asset_page(&document, request, Ok(page))
                                            .unwrap();
                                        resident_details.insert(level);
                                    }
                                    Err(PageFailure::Capacity) => {}
                                    other => panic!("unexpected renderer admission: {other:?}"),
                                }
                            }
                        }
                        assert!(renderer.asset_page_status().reserved_bytes <= gpu_budget);
                    }
                    let pixels = image_at(&mut renderer, &document, &target, vp);
                    assert!(
                        pixels
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .any(|pixel| pixel != &picture[..4])
                    );
                }
                assert_eq!(hits + samples.len(), requests);
                if phase == "warm" {
                    assert!(hits > cold_hits);
                } else if phase == "warm_evict" {
                    assert!(evicted_pages > 0 && evicted_reloads > 0);
                    assert!(repeat_detail_reads > 0);
                } else {
                    cold_hits = hits;
                    assert!(expected_plan.windows(2).any(|pair| pair[0] != pair[1]));
                }
                samples.sort_by(f64::total_cmp);
                let percentile = |p: usize| samples[(samples.len() * p).div_ceil(100) - 1];
                println!(
                    "{cache_policy},{pages},{file_bytes},{metadata_hash},{trial},{phase},{first_visible:.3},{hits},{requests},{:.2},{},{io_bytes},{:.4},{:.4},{:.4},{:.4},{evicted_pages},{evicted_reloads},{repeat_detail_reads}",
                    100. * hits as f64 / requests as f64,
                    samples.len(),
                    percentile(50),
                    percentile(95),
                    percentile(99),
                    percentile(100),
                );
            }
        }
    }
    assert!(pollster::block_on(device.pop_error_scope()).is_none());
}

#[test]
#[ignore = "G08-E requires an accessible hardware GPU adapter"]
fn hardware_logical_scene_metadata_window() {
    run_logical_scene(0);
}

#[test]
#[ignore = "G08-E requires an accessible hardware GPU adapter"]
fn hardware_logical_scene_visible_tiles() {
    run_logical_scene(1);
}

#[test]
#[ignore = "G08 frame budget requires an accessible hardware GPU adapter"]
fn hardware_logical_scene_frame_budget() {
    run_logical_scene(60);
}

fn run_logical_scene(repeats: usize) {
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::time::Instant;

    const TILES: u64 = 64;
    const SHARED_COPIES_PER_TILE: u64 = 20_000;
    const SHARED_LOGICAL_TRIANGLES: u64 = 250_000;
    const UNIQUE_LOGICAL_TRIANGLES_PER_TILE: u64 = 5_000_000_000;
    const RECORD_BYTES: u64 = 56;
    const PATH: [u64; 9] = TILE_ROUTE;

    let temp = crate::tests::Temp::new();
    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    let adapter_info = adapter.get_info();
    assert_ne!(adapter_info.device_type, wgpu::DeviceType::Cpu);
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
    device.push_error_scope(wgpu::ErrorFilter::Validation);
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("G08-E"),
        size: wgpu::Extent3d {
            width: 64,
            height: 64,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    println!("adapter={adapter_info:?} poses={}", PATH.len());
    if repeats == 0 {
        println!(
            "mode,logical_triangles,catalog_bytes,asset_files,asset_file_bytes,metadata_total_bytes,metadata_peak_bytes,metadata_read_bytes,catalog_read_bytes,root_read_bytes,gpu_resident_bytes,route_ms"
        );
    }
    for shared in [true, false] {
        let mode = if shared { "shared" } else { "unique" };
        let asset_path = |tile| temp.0.join(format!("{mode}-{tile}.threex"));
        let catalog_path = temp.0.join(format!("{mode}.catalog"));
        let mut writer = std::io::BufWriter::new(std::fs::File::create(&catalog_path).unwrap());
        let mut metadata_total = 0;
        let mut asset_file_bytes = 0;
        let asset_files = if shared { 1 } else { TILES };
        let mut hashes = std::collections::HashSet::new();
        for tile in 0..asset_files {
            let mut source = fixture(PAGES);
            let scale = 1. - tile as f32 / 256.;
            for vertex in &mut source.vertices {
                vertex[0] *= scale;
            }
            let path = asset_path(tile);
            let reference = write_hierarchy_asset(
                &path,
                AssetId::from_bytes((tile as u128 + 1).to_le_bytes()).unwrap(),
                1,
                &source,
                1 << 20,
            )
            .unwrap();
            let reader = crate::asset_pages::AssetReader::open(&path, reference).unwrap();
            assert!(hashes.insert(reader.manifest().page(0).unwrap().hash));
            metadata_total += reader.manifest().decoded_bytes();
            asset_file_bytes += std::fs::metadata(path).unwrap().len();
            writer.write_all(&reference.id().bytes()).unwrap();
            writer
                .write_all(&reference.revision().to_le_bytes())
                .unwrap();
            writer.write_all(&reference.hash()).unwrap();
        }
        writer.flush().unwrap();
        drop(writer);
        let mut catalog = std::fs::File::open(catalog_path).unwrap();
        let catalog_bytes = catalog.metadata().unwrap().len();
        assert_eq!(catalog_bytes, asset_files * RECORD_BYTES);
        let logical_triangles = TILES
            * if shared {
                SHARED_COPIES_PER_TILE * SHARED_LOGICAL_TRIANGLES
            } else {
                UNIQUE_LOGICAL_TRIANGLES_PER_TILE
            };
        assert_eq!(logical_triangles, 320_000_000_000);

        let mut renderer = Renderer::new(device.clone(), queue.clone(), format);
        renderer.set_asset_page_budget(12_288, 1);
        if repeats > 0 {
            visible_tiles(
                &mut renderer,
                &target,
                catalog,
                asset_path,
                shared,
                (&PATH, repeats),
                metadata_total,
            );
            continue;
        }
        let mut current = None;
        let mut metadata_peak = 0;
        let mut metadata_read = 0;
        let mut catalog_read = 0;
        let mut root_read = 0;
        let start = Instant::now();
        read_meter::BYTES.set((0, 0));
        for (pose, tile) in PATH.into_iter().enumerate() {
            let entry = if shared { 0 } else { tile };
            if current.as_ref().is_none_or(|(old, _)| *old != entry) {
                renderer.clear_assets();
                catalog.seek(SeekFrom::Start(entry * RECORD_BYTES)).unwrap();
                let mut record = [0; RECORD_BYTES as usize];
                catalog.read_exact(&mut record).unwrap();
                catalog_read += RECORD_BYTES;
                let reference = AssetRef::new(
                    AssetId::from_bytes(record[..16].try_into().unwrap()).unwrap(),
                    u64::from_le_bytes(record[16..24].try_into().unwrap()),
                    record[24..].try_into().unwrap(),
                )
                .unwrap();
                let mut reader =
                    crate::asset_pages::AssetReader::open(asset_path(entry), reference).unwrap();
                let manifest = reader.manifest().clone();
                metadata_peak = metadata_peak.max(manifest.decoded_bytes());
                metadata_read += manifest.page(0).unwrap().offset;
                root_read += manifest.page(0).unwrap().length;
                let page = reader.read_gpu_page(0).unwrap();
                let doc = document(reference);
                let PageAdmission::Load(request) =
                    renderer.request_asset_page(&doc, 1, manifest, 0).unwrap()
                else {
                    panic!("root must miss after changing active asset")
                };
                renderer
                    .complete_asset_page(&doc, request, Ok(page))
                    .unwrap();
                current = Some((entry, doc));
            }
            let doc = &current.as_ref().unwrap().1;
            let pixels = image_at(
                &mut renderer,
                doc,
                &target,
                camera((pose as f32 - 4.) * 0.04, 0.75),
            );
            assert!(
                pixels
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|pixel| pixel != &pixels[..4])
            );
            assert_eq!(renderer.asset_page_status().resident_pages, 1);
        }
        let route_ms = start.elapsed().as_secs_f64() * 1000.;
        assert_eq!(read_meter::BYTES.get(), (metadata_read, root_read));
        assert_eq!(
            catalog_read,
            RECORD_BYTES * if shared { 1 } else { PATH.len() as u64 }
        );
        assert_eq!(metadata_total, metadata_peak * asset_files);
        let resident = renderer.asset_page_status().resident_bytes;
        assert_eq!(resident, 12_288);
        println!(
            "{mode},{logical_triangles},{catalog_bytes},{asset_files},{asset_file_bytes},{metadata_total},{metadata_peak},{metadata_read},{catalog_read},{root_read},{resident},{route_ms:.3}"
        );
    }
    assert!(pollster::block_on(device.pop_error_scope()).is_none());
}

fn visible_tiles(
    renderer: &mut Renderer,
    target: &wgpu::Texture,
    mut catalog: std::fs::File,
    asset_path: impl Fn(u64) -> PathBuf,
    shared: bool,
    (route, repeats): (&[u64], usize),
    metadata_total: u64,
) {
    use std::{
        collections::BTreeMap,
        io::{Read, Seek, SeekFrom},
        time::Instant,
    };
    use threex_core::visibility::BoundsView;
    use threex_renderer::spatial::SpatialIndex;

    const GPU_PAGES: u32 = 5;
    const PAGE_BYTES: u64 = 12_288;
    const VISITS: usize = 32;
    let mut spatial = SpatialIndex::default();
    spatial.rebuild(
        (0..64)
            .map(|tile| {
                let x = tile as f32 * 2.;
                (tile, Some([x - 0.95, -0.8, 0., x + 0.95, 0.9, 0.]))
            })
            .collect(),
    );
    renderer.set_asset_page_budget(u64::from(GPU_PAGES) * PAGE_BYTES, GPU_PAGES);
    let (tx, rx) = mpsc::sync_channel(ASSET_LOAD_CAPACITY as usize);
    let (started, started_rx) = mpsc::channel();
    let (reads, read_rx) = mpsc::channel();
    let loader = Loader::new(
        tx,
        Arc::new(MeteredDisk {
            started,
            reads,
            gate: Default::default(),
        }),
    )
    .unwrap();
    let mut tickets = ResourcePool::<()>::new(ASSET_LOAD_CAPACITY);
    let timeout = Duration::from_secs(5);
    let mut active = BTreeMap::<u64, (AssetRef, u64)>::new();
    let mut peak_tiles = 0;
    let mut peak_visits = 0;
    let mut peak_jobs = 0;
    let mut peak_metadata = 0;
    let mut peak_gpu = 0;
    let mut metadata_read = 0;
    let mut geometry_read = 0;
    let mut jobs = 0;
    let mut frame_samples = Vec::with_capacity(route.len() * repeats);
    let start = Instant::now();
    for &tile in route.iter().cycle().take(route.len() * repeats) {
        let frame_start = Instant::now();
        let vp = camera(-2. * tile as f32 * 0.29, 0.29);
        let view = BoundsView::new(&vp, 64, 64).unwrap();
        let query = spatial.query_budget(Some(&view), VISITS);
        assert_eq!(query.deferred, 0);
        // The equally spaced tiles have an independent flat visibility oracle.
        let expected: std::collections::BTreeSet<_> = (0..64)
            .filter(|&candidate| (i64::from(candidate) - tile as i64).abs() <= 2)
            .collect();
        assert_eq!(query.visible, expected);
        peak_tiles = peak_tiles.max(query.visible.len());
        peak_visits = peak_visits.max(query.visited);
        let visible: std::collections::BTreeSet<_> = query
            .visible
            .iter()
            .map(|&tile| if shared { 0 } else { u64::from(tile) })
            .collect();
        active.retain(|entry, (reference, _)| {
            if visible.contains(entry) {
                true
            } else {
                renderer.release_asset(*reference);
                false
            }
        });
        let mut pending = BTreeMap::new();
        for &entry in &visible {
            if active.contains_key(&entry) {
                continue;
            }
            let mut record = [0; 56];
            catalog
                .seek(SeekFrom::Start(entry * record.len() as u64))
                .unwrap();
            catalog.read_exact(&mut record).unwrap();
            let reference = AssetRef::new(
                AssetId::from_bytes(record[..16].try_into().unwrap()).unwrap(),
                u64::from_le_bytes(record[16..24].try_into().unwrap()),
                record[24..].try_into().unwrap(),
            )
            .unwrap();
            let ticket = tickets.reserve().unwrap();
            loader
                .submit(Task {
                    priority: 0.,
                    cancelled: false,
                    ticket,
                    path: asset_path(entry),
                    reference,
                    level: 0,
                    manifest: None,
                })
                .unwrap();
            pending.insert(ticket, (entry, reference));
        }
        peak_jobs = peak_jobs.max(pending.len());
        assert!(pending.len() <= GPU_PAGES as usize);
        let mut loaded = Vec::new();
        while !pending.is_empty() {
            let Envelope::Asset(result) = rx.recv_timeout(timeout).unwrap() else {
                panic!()
            };
            let (entry, reference) = pending.remove(&result.ticket).unwrap();
            assert!(tickets.release(result.ticket));
            started_rx.recv_timeout(timeout).unwrap();
            let (metadata, geometry) = read_rx.recv_timeout(timeout).unwrap();
            metadata_read += metadata;
            geometry_read += geometry;
            jobs += 1;
            let manifest = result.loaded.manifest.unwrap();
            assert_eq!(manifest.reference(), reference);
            active.insert(entry, (reference, manifest.decoded_bytes()));
            loaded.push((entry, manifest, result.loaded.page.unwrap()));
        }
        let mut doc = Document::default();
        doc.bind_document_id(DocumentId::from_bytes([94; 16]).unwrap())
            .unwrap();
        let mut commands = Vec::new();
        for &tile in &query.visible {
            let entity = tile + 1;
            let mut create = [0u8; 64];
            create[0] = 1;
            create[4..8].copy_from_slice(&entity.to_le_bytes());
            commands.extend(create);
            let mut update = create;
            update[0] = 2;
            update[8..12].copy_from_slice(&(tile as f32 * 2.).to_le_bytes());
            update[56] = 7;
            for offset in [32, 36, 40, 44, 48, 52] {
                update[offset..offset + 4].copy_from_slice(&1f32.to_le_bytes());
            }
            commands.extend(update);
            let entry = if shared { 0 } else { u64::from(tile) };
            commands.extend(asset_command(entity, Some(active[&entry].0)));
        }
        doc.commit(0, &commands).unwrap();
        for (entry, manifest, page) in loaded {
            let entity = if shared {
                query.visible.first().unwrap() + 1
            } else {
                entry as u32 + 1
            };
            let PageAdmission::Load(request) = renderer
                .request_asset_page(&doc, entity, manifest, 0)
                .unwrap()
            else {
                panic!("new visible asset should require upload")
            };
            renderer
                .complete_asset_page(&doc, request, Ok(page))
                .unwrap();
        }
        peak_metadata = peak_metadata.max(active.values().map(|(_, bytes)| bytes).sum::<u64>());
        assert_eq!(active.len(), visible.len());
        let pixels = image_at(renderer, &doc, target, vp);
        assert!(
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel != &pixels[..4])
        );
        let work = renderer.frame_work();
        assert!(work.direct_draws + work.indirect_draws > 0);
        assert_eq!(
            renderer.view_draw_status().drawn.triangles,
            256 * query.visible.len() as u64
        );
        let status = renderer.asset_page_status();
        assert_eq!(status.resident_pages, active.len());
        assert!(status.reserved_bytes <= u64::from(GPU_PAGES) * PAGE_BYTES);
        peak_gpu = peak_gpu.max(status.resident_bytes);
        frame_samples.push(frame_start.elapsed().as_secs_f64() * 1000.);
    }
    if shared {
        assert_eq!(jobs, 1);
        assert_eq!(peak_metadata, metadata_total);
    } else {
        assert!(peak_metadata < metadata_total);
    }
    let route_ms = start.elapsed().as_secs_f64() * 1000.;
    let mode = if shared { "shared" } else { "unique" };
    println!(
        "G08-E {mode}: tiles={peak_tiles} visits={peak_visits}/{VISITS} queue={peak_jobs}/{ASSET_LOAD_CAPACITY} metadata={peak_metadata}/{metadata_total} metadata_read={metadata_read} geometry_read={geometry_read} gpu={peak_gpu} root_jobs={jobs} route_ms={route_ms:.3}"
    );
    if repeats > 1 {
        const FRAME_LIMIT_MS: f64 = 1000. / 30.;
        let cold_first_ms = frame_samples[0];
        let samples = &mut frame_samples[route.len()..];
        samples.sort_by(f64::total_cmp);
        let percentile = |p: usize| samples[(samples.len() * p).div_ceil(100) - 1];
        let over = samples.iter().filter(|&&ms| ms > FRAME_LIMIT_MS).count();
        println!(
            "G08 frame budget {mode}: frames={} cold_first_ms={cold_first_ms:.3} p50_ms={:.3} p95_ms={:.3} p99_ms={:.3} max_ms={:.3} over_33_33ms={over}",
            samples.len(),
            percentile(50),
            percentile(95),
            percentile(99),
            percentile(100),
        );
    }
}

#[test]
#[ignore = "requires an accessible hardware GPU adapter"]
fn hardware_checkpoint_reopens_asset_geometry() {
    let temp = crate::tests::Temp::new();
    let path = temp.0.join("checkpoint-asset.threex");
    let reference = write_hierarchy_asset(
        &path,
        AssetId::from_bytes([95; 16]).unwrap(),
        1,
        &fixture(PAGES),
        1 << 20,
    )
    .unwrap();
    let original = document(reference);
    let stale = original.asset_job_guard(1).unwrap();
    let store = crate::DocumentStore::new(temp.0.join("document"));
    store.save(&original).unwrap();

    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    assert_ne!(adapter.get_info().device_type, wgpu::DeviceType::Cpu);
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
    device.push_error_scope(wgpu::ErrorFilter::Validation);
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("checkpoint asset verification"),
        size: wgpu::Extent3d {
            width: 64,
            height: 64,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let draw_root = |renderer: &mut Renderer, doc: &Document| {
        let loaded = DiskSource.read(&path, doc.asset_job_guard(1).unwrap().reference(), 0);
        let PageAdmission::Load(request) = renderer
            .request_asset_page(doc, 1, loaded.manifest.unwrap(), 0)
            .unwrap()
        else {
            panic!("root must be loaded into the fresh renderer")
        };
        renderer
            .complete_asset_page(doc, request, loaded.page)
            .unwrap();
        assert_eq!(renderer.asset_page_status().resident_pages, 1);
        image(renderer, doc, &target)
    };
    let mut renderer = Renderer::new(device.clone(), queue.clone(), format);
    let before = draw_root(&mut renderer, &original);
    assert!(
        before
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| pixel != &before[..4])
    );
    drop(renderer);
    drop(original);

    let recovered = store.load().unwrap().document;
    assert_eq!(recovered.asset_job_guard(1).unwrap().reference(), reference);
    assert!(!recovered.accepts_asset_result(&stale, reference));
    let mut renderer = Renderer::new(device.clone(), queue, format);
    assert_eq!(draw_root(&mut renderer, &recovered), before);
    assert!(pollster::block_on(device.pop_error_scope()).is_none());
}
