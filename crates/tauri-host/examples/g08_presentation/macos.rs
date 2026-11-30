#![allow(unexpected_cfgs)] // objc 0.2 macros probe the cargo-clippy feature.

#[path = "../../../storage/test_support/g08.rs"]
mod fixture;

use block::ConcreteBlock;
use core_graphics_types::geometry::CGRect;
use objc::{
    class,
    declare::ClassDecl,
    msg_send,
    runtime::{Class, Object, Sel},
    sel, sel_impl,
};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use threex_core::{
    AssetId, AssetRef, Document, DocumentId, asset_command,
    asset_pages::{AssetManifest, ValidatedPage},
    visibility::BoundsView,
};
use threex_renderer::{
    asset_pages::PageAdmission,
    native::{SurfaceBackend, WgpuSurface},
    spatial::SpatialIndex,
};
use threex_storage::{asset_pages::AssetReader, hierarchy_asset::write_hierarchy_asset};

const PAGE_BYTES: u64 = 12_288;
const WARMUP: usize = fixture::TILE_ROUTE.len() * 2;
const SAMPLES: usize = fixture::TILE_ROUTE.len() * 20;

thread_local! {
    static PRESENTATION: RefCell<Option<mpsc::Sender<f64>>> = const { RefCell::new(None) };
}

extern "C" fn next_drawable(layer: &Object, _: Sel) -> *mut Object {
    // SAFETY: the receiver is an instance of our CAMetalLayer subclass. The
    // superclass returns a drawable owned by Core Animation.
    unsafe {
        let drawable: *mut Object = msg_send![super(layer, class!(CAMetalLayer)), nextDrawable];
        if !drawable.is_null()
            && let Some(send) = PRESENTATION.with(|slot| slot.borrow_mut().take())
        {
            let callback = ConcreteBlock::new(move |drawable: &metal::DrawableRef| {
                let _ = send.send(drawable.presented_time());
            })
            .copy();
            let _: () = msg_send![drawable, addPresentedHandler: &*callback];
        }
        drawable
    }
}

fn presentation_layer_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    CLASS.get_or_init(|| {
        let mut declaration =
            ClassDecl::new("ThreeXPresentationLayer", class!(CAMetalLayer)).unwrap();
        // SAFETY: this method has the same signature and ownership convention
        // as CAMetalLayer's nextDrawable.
        unsafe {
            declaration.add_method(
                sel!(nextDrawable),
                next_drawable as extern "C" fn(&Object, Sel) -> *mut Object,
            );
        }
        declaration.register()
    })
}

fn attach_layer(window: &tauri::WebviewWindow) -> *mut std::ffi::c_void {
    let ns_window = window.ns_window().unwrap().cast::<Object>();
    // SAFETY: setup runs on the AppKit thread. The window content layer
    // retains the Metal sublayer for the life of the surface.
    unsafe {
        let content: *mut Object = msg_send![ns_window, contentView];
        let frame: CGRect = msg_send![content, bounds];
        let _: () = msg_send![content, setWantsLayer: objc::runtime::YES];
        let root: *mut Object = msg_send![content, layer];
        assert!(!root.is_null());
        let layer: *mut Object = msg_send![presentation_layer_class(), new];
        let scale = window.scale_factor().unwrap();
        let _: () = msg_send![layer, setFrame: frame];
        let _: () = msg_send![layer, setContentsScale: scale];
        let _: () = msg_send![layer, setZPosition: 100f64];
        let _: () = msg_send![root, addSublayer: layer];
        let _: () = msg_send![layer, release];
        layer.cast()
    }
}

const ROUTE_HISTORY_BYTES: usize = 8 * 1024;

fn update_document(
    doc: &mut Document,
    previous: &BTreeSet<u32>,
    next: &BTreeSet<u32>,
    refs: &[AssetRef],
    shared: bool,
) {
    let mut commands = Vec::new();
    for &tile in previous.difference(next) {
        let mut record = [0u8; 64];
        record[0] = 3;
        record[4..8].copy_from_slice(&(tile + 1).to_le_bytes());
        commands.extend(record);
    }
    for &tile in next.difference(previous) {
        let entity = tile + 1;
        let mut record = [0u8; 64];
        record[0] = 1;
        record[4..8].copy_from_slice(&entity.to_le_bytes());
        commands.extend(record);
        record[0] = 2;
        record[8..12].copy_from_slice(&(tile as f32 * 2.).to_le_bytes());
        record[56] = 7;
        for offset in [32, 36, 40, 44, 48, 52] {
            record[offset..offset + 4].copy_from_slice(&1f32.to_le_bytes());
        }
        commands.extend(record);
        commands.extend(asset_command(
            entity,
            Some(refs[if shared { 0 } else { tile as usize }]),
        ));
    }
    if !commands.is_empty() {
        doc.commit(doc.revision(), &commands).unwrap();
        assert!(doc.history_bytes() <= ROUTE_HISTORY_BYTES);
    }
}

struct Pose {
    camera: [f32; 16],
    tiles: BTreeSet<u32>,
    wanted: BTreeMap<u32, u32>,
}

type Roots = BTreeMap<u32, (AssetManifest, ValidatedPage)>;

#[derive(Default)]
struct StressTelemetry {
    previous_quality: Option<(threex_renderer::QualityProfile, (u32, u32), usize)>,
    quality_changes: usize,
    peak_footprint: u64,
}

impl StressTelemetry {
    fn observe_quality(&mut self, surface: &mut WgpuSurface) {
        let renderer = surface.renderer_mut();
        let quality = (
            renderer.quality_profile(),
            renderer.rendered_size(),
            renderer
                .geometry_prefetch_budget(Default::default())
                .requests,
        );
        if self
            .previous_quality
            .replace(quality)
            .is_some_and(|previous| previous != quality)
        {
            self.quality_changes += 1;
        }
    }

    fn report(&mut self, started: Instant) {
        let (profile, size, prefetch_requests) = self.previous_quality.unwrap();
        let footprint = process_footprint();
        self.peak_footprint = self.peak_footprint.max(footprint.unwrap_or(0));
        println!(
            "stress telemetry: elapsed_s={:.2} thermal={} footprint_bytes={footprint:?} peak_footprint_bytes={} memory_pressure={:?} profile={profile:?} render={}x{} prefetch_requests={prefetch_requests} quality_changes={}",
            started.elapsed().as_secs_f64(),
            thermal_state(),
            self.peak_footprint,
            memory_pressure(),
            size.0,
            size.1,
            self.quality_changes
        );
    }
}

fn thermal_state() -> &'static str {
    objc::rc::autoreleasepool(|| {
        // SAFETY: NSProcessInfo is thread-safe and thermalState returns an NSInteger.
        let state: isize = unsafe {
            let info: *mut Object = msg_send![class!(NSProcessInfo), processInfo];
            msg_send![info, thermalState]
        };
        match state {
            0 => "nominal",
            1 => "fair",
            2 => "serious",
            3 => "critical",
            _ => "unknown",
        }
    })
}

fn process_footprint() -> Option<u64> {
    // SAFETY: this is a zero-valid C struct. The buffer matches RUSAGE_INFO_V2
    // and remains exclusive until proc_pid_rusage returns.
    unsafe {
        let mut usage: libc::rusage_info_v2 = std::mem::zeroed();
        let result = libc::proc_pid_rusage(
            libc::getpid(),
            libc::RUSAGE_INFO_V2,
            (&mut usage as *mut libc::rusage_info_v2).cast(),
        );
        (result == 0).then_some(usage.ri_phys_footprint)
    }
}

fn memory_pressure() -> Option<libc::c_int> {
    let mut level: libc::c_int = 0;
    let mut size = std::mem::size_of_val(&level);
    // SAFETY: the name is NUL-terminated and the kernel may write at most
    // size bytes into level. No sysctl value is written back to the OS.
    let status = unsafe {
        libc::sysctlbyname(
            c"kern.memorystatus_vm_pressure_level".as_ptr(),
            (&mut level as *mut libc::c_int).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    (status == 0 && size == std::mem::size_of_val(&level)).then_some(level)
}

#[derive(Default)]
struct PresentationDiagnostics {
    last_sample: Option<Instant>,
    pending: Arc<AtomicBool>,
    last_presented: Option<bool>,
    missed_streak: usize,
    max_missed_streak: usize,
}

impl PresentationDiagnostics {
    fn observe(
        &mut self,
        window: &tauri::WebviewWindow,
        frame: usize,
        started: Instant,
        presented: bool,
    ) {
        if presented {
            self.missed_streak = 0;
        } else {
            self.missed_streak += 1;
            self.max_missed_streak = self.max_missed_streak.max(self.missed_streak);
        }
        let changed = self.last_presented.replace(presented) != Some(presented);
        let now = Instant::now();
        let periodic = self
            .last_sample
            .is_none_or(|last| now.duration_since(last) >= Duration::from_secs(1));
        if (!changed && !periodic) || self.pending.swap(true, Ordering::Relaxed) {
            return;
        }
        self.last_sample = Some(now);
        let pending = Arc::clone(&self.pending);
        let elapsed = now.duration_since(started).as_secs_f64();
        let target = window.clone();
        if window.run_on_main_thread(move || {
            if let Ok(DisplaySnapshot { visible, occlusion, display }) = display_state(&target) {
                println!(
                    "presentation state: elapsed_s={elapsed:.3} frame={frame} presented={presented} visible={visible:?} occlusion={occlusion} display={display:?}",
                );
            }
            pending.store(false, Ordering::Relaxed);
        }).is_err() {
            self.pending.store(false, Ordering::Relaxed);
        }
    }
}

struct DisplaySnapshot {
    visible: objc::runtime::BOOL,
    occlusion: usize,
    display: Option<(u32, bool, bool)>,
}

fn display_state(window: &tauri::WebviewWindow) -> tauri::Result<DisplaySnapshot> {
    let raw = window.ns_window()?.cast::<Object>();
    // SAFETY: this is called on the AppKit thread. AppKit owns the window,
    // screen and NSNumber for the scope of the callback.
    unsafe {
        let visible = msg_send![raw, isVisible];
        let occlusion = msg_send![raw, occlusionState];
        let screen: *mut Object = msg_send![raw, screen];
        let display = if screen.is_null() {
            None
        } else {
            let description: *mut Object = msg_send![screen, deviceDescription];
            let key: *mut Object =
                msg_send![class!(NSString), stringWithUTF8String: c"NSScreenNumber".as_ptr()];
            let number: *mut Object = msg_send![description, objectForKey: key];
            if number.is_null() {
                None
            } else {
                let id: u32 = msg_send![number, unsignedIntValue];
                let display = core_graphics::display::CGDisplay::new(id);
                Some((id, display.is_online(), display.is_asleep()))
            }
        };
        Ok(DisplaySnapshot {
            visible,
            occlusion,
            display,
        })
    }
}

#[derive(Default)]
struct PresentationRecovery {
    consecutive_misses: usize,
    attempts: usize,
    recovered_streaks: usize,
}

impl PresentationRecovery {
    const FIRST_ATTEMPT: usize = 15;
    const RETRY_INTERVAL: usize = 60;

    fn observe(&mut self, presented: bool) -> bool {
        if presented {
            if self.consecutive_misses >= Self::FIRST_ATTEMPT {
                self.recovered_streaks += 1;
            }
            self.consecutive_misses = 0;
            return false;
        }
        self.consecutive_misses += 1;
        if self.consecutive_misses == Self::FIRST_ATTEMPT
            || self.consecutive_misses == Self::FIRST_ATTEMPT + Self::RETRY_INTERVAL
        {
            self.attempts += 1;
            true
        } else {
            false
        }
    }
}

fn measure(
    window: &tauri::WebviewWindow,
    surface: &mut WgpuSurface,
    [width, height]: [u32; 2],
    directory: &Path,
    refs: &[AssetRef],
    shared: bool,
    stress: Option<Duration>,
) -> bool {
    let mode = if shared { "shared" } else { "unique" };
    let mut index = SpatialIndex::default();
    index.rebuild(
        (0..64)
            .map(|id| {
                let x = id as f32 * 2.;
                (id, Some([x - 0.95, -0.8, 0., x + 0.95, 0.9, 0.]))
            })
            .collect(),
    );
    surface.renderer_mut().clear_assets();
    surface
        .renderer_mut()
        .set_asset_page_budget(5 * PAGE_BYTES, 5);
    let mut active = BTreeMap::new();
    let mut timings = Vec::new();
    let mut timestamps = Vec::new();
    let mut gpu = Vec::new();
    let mut dropped = 0;
    let mut telemetry = StressTelemetry::default();
    let mut diagnostics = PresentationDiagnostics::default();
    let mut recovery = PresentationRecovery::default();
    let check_reconfigure = std::env::var_os("THREEX_G08_CHECK_RECONFIGURE").is_some();
    let poses = fixture::TILE_ROUTE.map(|tile| {
        let camera = [
            0.29,
            0.,
            0.,
            0.,
            0.,
            0.29,
            0.,
            0.,
            0.,
            0.,
            0.25,
            0.,
            -2. * tile as f32 * 0.29,
            0.,
            0.5,
            1.,
        ];
        let query = index.query_budget(BoundsView::new(&camera, width, height).as_ref(), 32);
        assert_eq!(query.deferred, 0);
        assert!((3..=5).contains(&query.visible.len()));
        let wanted = query
            .visible
            .iter()
            .map(|&tile| (if shared { 0 } else { tile }, tile + 1))
            .collect();
        Pose {
            camera,
            tiles: query.visible,
            wanted,
        }
    });
    let (request, requests) = mpsc::sync_channel::<Vec<u32>>(1);
    let (ready, results) = mpsc::sync_channel::<Roots>(1);
    let directory = directory.to_path_buf();
    let source_refs = refs.to_vec();
    let loader = std::thread::spawn(move || {
        while let Ok(keys) = requests.recv() {
            assert!(keys.len() <= 5);
            let roots = keys
                .into_iter()
                .map(|key| {
                    let mut reader = AssetReader::open(
                        directory.join(format!("{key}.threex")),
                        source_refs[key as usize],
                    )
                    .unwrap();
                    let manifest = reader.manifest().clone();
                    (key, (manifest, reader.read_gpu_page(0).unwrap()))
                })
                .collect();
            if ready.send(roots).is_err() {
                break;
            }
        }
    });
    request
        .send(poses[0].wanted.keys().copied().collect())
        .unwrap();
    let frame_count = if stress.is_some() {
        usize::MAX
    } else {
        WARMUP + SAMPLES
    };
    let pose_index = |frame: usize| {
        if stress.is_none() {
            return frame % poses.len();
        }
        let cycle = frame % (90 + 60);
        if cycle >= 90 { 0 } else { cycle % poses.len() }
    };
    let run_start = Instant::now();
    let mut previous_pose: Option<usize> = None;
    let mut doc = Document::new(ROUTE_HISTORY_BYTES, ROUTE_HISTORY_BYTES);
    doc.bind_document_id(DocumentId::from_bytes([94; 16]).unwrap())
        .unwrap();
    let empty = BTreeSet::new();
    let mut callback_timeouts = 0;
    let mut uploaded_bytes = 0;
    let mut full_update_bytes = 0;
    let mut peak_history_bytes = 0;
    let mut passed = true;
    let (mut moving, mut stationary, mut missed_moving, mut missed_stationary) = (0, 0, 0, 0);
    let (mut root_reads, mut peak_prefetch, mut peak_gpu, mut stationary_uploads) = (0, 0, 0, 0);
    for frame in 0..frame_count {
        let frame_start = Instant::now();
        let pose_id = pose_index(frame);
        let pose = &poses[pose_id];
        let unchanged = previous_pose.is_some_and(|previous| poses[previous].camera == pose.camera);
        let previous_tiles = previous_pose.map_or(&empty, |previous| &poses[previous].tiles);
        // CAMetalLayer and command buffers return autoreleased objects.
        let (receive, elapsed) = objc::rc::autoreleasepool(|| {
            let start = Instant::now();
            let mut roots = results
                .recv_timeout(Duration::from_secs(5))
                .expect("root prefetch completion");
            root_reads += roots.len();
            peak_prefetch = peak_prefetch.max(roots.len());
            let wanted = &pose.wanted;
            let renderer = surface.renderer_mut();
            active.retain(|key, reference| {
                if wanted.contains_key(key) {
                    true
                } else {
                    renderer.release_asset(*reference);
                    false
                }
            });
            update_document(&mut doc, previous_tiles, &pose.tiles, refs, shared);
            peak_history_bytes = peak_history_bytes.max(doc.history_bytes());
            for (&key, &entity) in wanted {
                if let std::collections::btree_map::Entry::Vacant(entry) = active.entry(key) {
                    let reference = refs[key as usize];
                    let (manifest, page) = roots.remove(&key).expect("missing prefetched root");
                    let PageAdmission::Load(request) = renderer
                        .request_asset_page(&doc, entity, manifest, 0)
                        .unwrap()
                    else {
                        panic!("new tile must need a root page")
                    };
                    renderer
                        .complete_asset_page(&doc, request, Ok(page))
                        .unwrap();
                    entry.insert(reference);
                }
            }
            peak_gpu = peak_gpu.max(renderer.asset_page_status().reserved_bytes);
            assert!(peak_gpu <= 5 * PAGE_BYTES);
            assert!(roots.is_empty());
            if frame + 1 < frame_count {
                let next = &poses[pose_index(frame + 1)];
                request
                    .send(
                        next.wanted
                            .keys()
                            .filter(|key| !active.contains_key(key))
                            .copied()
                            .collect(),
                    )
                    .unwrap();
            }
            let (send, receive) = mpsc::channel();
            PRESENTATION.with(|slot| assert!(slot.replace(Some(send)).is_none()));
            surface.draw(doc.scene(), &pose.camera).unwrap();
            PRESENTATION.with(|slot| {
                assert!(
                    slot.borrow_mut().take().is_none(),
                    "Metal surface did not acquire its drawable on the render thread"
                );
            });
            let upload = surface.renderer_mut().frame_work().instance_upload_bytes;
            if unchanged {
                stationary_uploads += upload;
            }
            if frame >= WARMUP {
                uploaded_bytes += upload;
                if previous_tiles != &pose.tiles {
                    full_update_bytes +=
                        pose.tiles.len() * std::mem::size_of::<threex_core::Instance>();
                }
            }
            assert_eq!(
                surface.renderer_mut().view_draw_status().drawn.triangles,
                256 * pose.tiles.len() as u64
            );
            (receive, start.elapsed().as_secs_f64() * 1000.)
        });
        surface
            .renderer_mut()
            .device
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        let timing = if let Some(timing) = surface.take_gpu_timing() {
            timing
        } else {
            surface
                .renderer_mut()
                .device
                .poll(wgpu::PollType::wait_indefinitely())
                .unwrap();
            surface.take_gpu_timing().expect("GPU timestamp")
        };
        let callback_wait = if stress.is_some() {
            Duration::from_millis(500)
        } else {
            Duration::from_secs(5)
        };
        let presented = match receive.recv_timeout(callback_wait) {
            Ok(timestamp) => timestamp,
            Err(error) if stress.is_some() => {
                callback_timeouts += usize::from(error == mpsc::RecvTimeoutError::Timeout);
                eprintln!(
                    "presentation notification unavailable: frame={frame} elapsed_s={:.3} reason={error}",
                    run_start.elapsed().as_secs_f64()
                );
                0.
            }
            Err(error) => panic!("Metal drawable presentation callback: {error}"),
        };
        assert!(presented.is_finite() && presented >= 0.);
        previous_pose = Some(pose_id);
        if stress.is_some() && frame >= WARMUP {
            diagnostics.observe(window, frame, run_start, presented > 0.);
            let requested = check_reconfigure && frame == WARMUP + 30;
            if recovery.observe(presented > 0.) || requested {
                let before = surface.renderer_mut().asset_page_status();
                surface
                    .configure(width, height)
                    .expect("reconfigure after presentation misses");
                assert_eq!(surface.renderer_mut().asset_page_status(), before);
                println!(
                    "presentation reconfigure: elapsed_s={:.3} frame={frame} streak={} retained_pages={} controlled={requested}",
                    run_start.elapsed().as_secs_f64(),
                    recovery.consecutive_misses,
                    before.resident_pages
                );
            }
        }
        if presented == 0. {
            // Without a real presentation the display no longer paces the loop.
            std::thread::sleep(
                Duration::from_secs_f64(1. / 30.).saturating_sub(frame_start.elapsed()),
            );
        }
        if frame >= WARMUP {
            if stress.is_some() {
                telemetry.observe_quality(surface);
            }
            timings.push(elapsed);
            gpu.push(timing.drawing_ns / 1e6);
            if unchanged {
                stationary += 1;
                missed_stationary += usize::from(presented == 0.);
            } else {
                moving += 1;
                missed_moving += usize::from(presented == 0.);
            }
            if presented > 0. {
                timestamps.push(presented);
            } else {
                dropped += 1;
            }
        }
        if timings.len() == SAMPLES {
            if stress.is_some() {
                telemetry.report(run_start);
            }
            passed &= report_window(mode, &mut timings, &mut gpu, &timestamps, dropped);
            timings.clear();
            gpu.clear();
            let boundary = timestamps.last().copied();
            timestamps.clear();
            timestamps.extend(boundary);
            dropped = 0;
        }
        if stress.is_some_and(|duration| run_start.elapsed() >= duration) {
            break;
        }
    }
    drop(request);
    drop(results);
    loader.join().unwrap();
    if !timings.is_empty() {
        if stress.is_some() {
            telemetry.report(run_start);
        }
        passed &= report_window(mode, &mut timings, &mut gpu, &timestamps, dropped);
    }
    println!(
        "instance transfer {mode}: actual_bytes={uploaded_bytes} full_update_bytes={full_update_bytes} peak_history_bytes={peak_history_bytes}"
    );
    assert!(uploaded_bytes <= full_update_bytes);
    if stress.is_some() {
        println!(
            "stress {mode}: elapsed_s={:.2} moving={moving} stationary={stationary} missed_moving={missed_moving} missed_stationary={missed_stationary} root_reads={root_reads} peak_prefetch_pages={peak_prefetch} peak_gpu_bytes={peak_gpu} stationary_uploads={stationary_uploads} max_missed_streak={} reconfigures={} recovered_streaks={} callback_timeouts={callback_timeouts}",
            run_start.elapsed().as_secs_f64(),
            diagnostics.max_missed_streak,
            recovery.attempts,
            recovery.recovered_streaks
        );
        assert_eq!(stationary_uploads, 0);
        assert!(stationary > 0 && moving > 0);
    }
    passed
}

fn report_window(
    mode: &str,
    timings: &mut [f64],
    gpu: &mut [f64],
    timestamps: &[f64],
    dropped: usize,
) -> bool {
    let report = |label, samples: &mut [f64]| {
        samples.sort_by(f64::total_cmp);
        let q = |p: usize| samples[(samples.len() * p).div_ceil(100) - 1];
        println!(
            "{mode} {label}: p50={:.3} p95={:.3} p99={:.3} max={:.3} ms",
            q(50),
            q(95),
            q(99),
            q(100)
        );
        q(95)
    };
    report("frame_processing", timings);
    println!("{mode}: gpu_samples={}", gpu.len());
    if !gpu.is_empty() {
        report("gpu_render_pass", gpu);
    }
    let presented = timings.len() - dropped;
    println!("{mode}: presented={presented} dropped={dropped}");
    if timestamps.len() < 2 {
        eprintln!("{mode}: insufficient displayed drawables to measure FPS");
        return false;
    }
    let mut intervals: Vec<_> = timestamps
        .windows(2)
        .map(|t| (t[1] - t[0]) * 1000.)
        .collect();
    assert!(intervals.iter().all(|ms| *ms > 0.));
    let seconds = timestamps.last().unwrap() - timestamps[0];
    let fps = intervals.len() as f64 / seconds;
    let over = intervals
        .iter()
        .filter(|&&ms| ms > 1000. / 30. + 0.1)
        .count();
    println!("{mode}: presented={presented} fps={fps:.2} over_33_33ms={over}");
    let p95 = report("presentation_interval", &mut intervals);
    let limit = 1000. / 30. + 0.1;
    dropped == 0 && seconds * 1000. / intervals.len() as f64 <= limit && p95 <= limit
}

pub fn run() {
    let modes: &[bool] = match std::env::args().nth(1).as_deref() {
        None => &[true, false],
        Some("--shared") => &[true],
        Some("--unique") => &[false],
        Some(_) => panic!("expected --shared or --unique"),
    };
    let stress = std::env::var("THREEX_G08_STRESS_SECONDS")
        .ok()
        .map(|value| {
            let seconds: u64 = value.parse().expect("stress duration in seconds");
            assert!(seconds >= 6);
            Duration::from_secs(seconds)
        });
    tauri::Builder::default()
        .setup(move |app| {
            app.set_activation_policy(tauri::ActivationPolicy::Regular);
            let window = tauri::WebviewWindowBuilder::new(
                app,
                "g08-presentation",
                tauri::WebviewUrl::External("about:blank".parse().unwrap()),
            )
            .title("ThreeX · G08")
            .inner_size(640., 480.)
            .resizable(false)
            .always_on_top(true)
            .build()?;
            window.show()?;
            window.set_focus()?;
            let diagnostic = window.clone();
            app.run_on_main_thread(move || {
                let raw = diagnostic.ns_window().unwrap().cast::<Object>();
                // SAFETY: the diagnostic closure runs on the AppKit thread.
                let (visible, occlusion): (objc::runtime::BOOL, usize) =
                    unsafe { (msg_send![raw, isVisible], msg_send![raw, occlusionState]) };
                println!("window_visible={visible:?} occlusion_state={occlusion}");
            })?;
            let size = window.inner_size()?;
            let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
                backends: wgpu::Backends::METAL,
                ..Default::default()
            });
            let layer = attach_layer(&window);
            // SAFETY: the window and its attached layer remain alive until
            // the render thread drops the surface and exits the app.
            let native = unsafe {
                instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::CoreAnimationLayer(layer))
            }
            .unwrap();
            let surface =
                tauri::async_runtime::block_on(WgpuSurface::prepare(&instance, native)).unwrap();
            println!(
                "backend=Metal viewport={}x{} route={:?}",
                size.width,
                size.height,
                fixture::TILE_ROUTE
            );
            let app = app.handle().clone();
            std::thread::spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let directory = std::env::temp_dir()
                        .join(format!("threex-g08-window-{}", std::process::id()));
                    std::fs::create_dir(&directory).unwrap();
                    struct Temp(std::path::PathBuf);
                    impl Drop for Temp {
                        fn drop(&mut self) {
                            let _ = std::fs::remove_dir_all(&self.0);
                        }
                    }
                    let directory = Temp(directory);
                    let refs = (0..64)
                        .map(|tile| {
                            let mut source = fixture::fixture(31);
                            for vertex in &mut source.vertices {
                                vertex[0] *= 1. - tile as f32 / 256.;
                            }
                            write_hierarchy_asset(
                                directory.0.join(format!("{tile}.threex")),
                                AssetId::from_bytes((tile as u128 + 1).to_le_bytes()).unwrap(),
                                1,
                                &source,
                                1 << 20,
                            )
                            .unwrap()
                        })
                        .collect::<Vec<_>>();
                    let mut surface = surface;
                    surface.configure(size.width, size.height).unwrap();
                    assert!(surface.set_gpu_timing(true));
                    if stress.is_some() {
                        assert!(
                            surface.set_adaptive_quality(Some(Duration::from_secs_f64(1. / 30.)))
                        );
                        surface.renderer_mut().set_dynamic_resolution(true);
                    }
                    let mut passed = true;
                    for &shared in modes {
                        passed &= measure(
                            &window,
                            &mut surface,
                            [size.width, size.height],
                            &directory.0,
                            &refs,
                            shared,
                            stress,
                        );
                    }
                    assert!(passed, "30 fps presentation criterion not met");
                }));
                drop(window);
                app.exit(i32::from(result.is_err()));
            });
            Ok(())
        })
        .run(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
}

#[cfg(test)]
mod tests {
    use super::PresentationRecovery;

    #[test]
    fn reconfigure_attempts_are_bounded_per_streak_and_rearm_after_presentation() {
        let mut recovery = PresentationRecovery::default();
        let attempts: Vec<_> = (1..=250).filter(|_| recovery.observe(false)).collect();
        assert_eq!(attempts, [15, 75]);
        assert!(!recovery.observe(true));
        assert_eq!(recovery.recovered_streaks, 1);
        assert!(!recovery.observe(true));
        let next: Vec<_> = (1..=16).filter(|_| recovery.observe(false)).collect();
        assert_eq!(next, [15]);
        assert_eq!(recovery.attempts, 3);
    }
}
