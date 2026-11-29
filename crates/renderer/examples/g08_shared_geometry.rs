//! G08-B fixed and moving views of shared primitive geometry.
use std::{
    error::Error,
    io::{self, Write},
    time::Instant,
};
use threex_core::{Scene, asset_pages::page_hash};
use threex_renderer::{GPU_TIMING_FEATURES, Renderer};

const WIDTH: u32 = 640;
const HEIGHT: u32 = 480;
const WARMUP: usize = 16;

fn command(op: u32, id: u32, position: [f32; 3], flags: u32) -> [u8; 64] {
    let mut bytes = [0; 64];
    for (offset, value) in [(0, op), (4, id), (56, flags)] {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    for (offset, value) in (8..20).step_by(4).zip(position).chain([
        (32, 0.007f32),
        (36, 0.007),
        (40, 0.007),
        (44, 1.),
        (48, 1.),
        (52, 1.),
    ]) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    bytes
}

fn fixture(count: u32, mixed: bool) -> Vec<u8> {
    let side = f64::from(count).cbrt().ceil() as u32;
    let mut bytes = Vec::with_capacity(count as usize * 128);
    for index in 0..count {
        let [x, y, z] = [index % side, index / side % side, index / (side * side)]
            .map(|axis| (axis as f32 + 0.5) / side as f32);
        bytes.extend(command(1, index + 1, [0.; 3], 3));
        bytes.extend(command(
            2,
            index + 1,
            [1.8 * x - 0.9, 1.8 * y - 0.9, z],
            if mixed && index % 2 != 0 { 7 } else { 3 },
        ));
    }
    bytes
}

fn report(label: &str, samples: &mut [f64]) {
    samples.sort_by(f64::total_cmp);
    let percentile = |p: usize| samples[(samples.len() * p).div_ceil(100) - 1];
    eprintln!(
        "{label}: median={:.4} p95={:.4} p99={:.4} max={:.4} ms",
        percentile(50),
        percentile(95),
        percentile(99),
        percentile(100)
    );
}

fn main() -> Result<(), Box<dyn Error>> {
    let frames = std::env::args()
        .nth(1)
        .map_or(Ok(128), |arg| arg.parse::<usize>())?;
    if !(1..=100_000).contains(&frames) {
        return Err("sample count must be in 1..=100000".into());
    }
    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))?;
    let info = adapter.get_info();
    if info.device_type == wgpu::DeviceType::Cpu {
        return Err("G08 GPU timing requires a hardware adapter".into());
    }
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_features: GPU_TIMING_FEATURES | wgpu::Features::INDIRECT_FIRST_INSTANCE,
        ..Default::default()
    }))?;
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let target = device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("G08 offscreen target"),
            size: wgpu::Extent3d {
                width: WIDTH,
                height: HEIGHT,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
        .create_view(&Default::default());
    eprintln!(
        "adapter={info:?} size={WIDTH}x{HEIGHT} release={} warmup={WARMUP} frames={frames}",
        !cfg!(debug_assertions)
    );
    let mut csv = io::BufWriter::new(io::stdout().lock());
    writeln!(
        csv,
        "instances,fixture_sha256,view,frame,cache_phase,cpu_edit_ms,cpu_submit_ms,gpu_culling_ms,gpu_hiz_ms,gpu_draw_ms,direct_draws,indirect_draws,instance_upload_slots,instance_upload_bytes,bank_copies,gather_dispatches,gather_index_uploads,gather_index_reuses"
    )?;
    for count in [100, 1_000, 10_000, 100_000] {
        for view in ["fixed", "moving", "fixed_edit", "mixed_full_edit"] {
            let mixed = view == "mixed_full_edit";
            let fixture = fixture(count, mixed);
            let mut original_update = Vec::new();
            let full_update = if mixed {
                let mut update = Vec::with_capacity(count as usize * 64);
                for commands in fixture.as_chunks::<128>().0 {
                    let mut command: [u8; 64] = commands[64..].try_into().unwrap();
                    original_update.extend(command);
                    let x = f32::from_le_bytes(command[8..12].try_into().unwrap());
                    command[8..12].copy_from_slice(&(x + 0.025).to_le_bytes());
                    update.extend(command);
                }
                update
            } else {
                Vec::new()
            };
            let hash: String = page_hash(&fixture)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            let mut scene = Scene::default();
            scene.apply(&fixture)?;
            let mut renderer = Renderer::new(device.clone(), queue.clone(), format);
            if !renderer.set_gpu_timing(true)
                || !renderer.set_gpu_culling(true)
                || !renderer.set_hiz_occlusion(true)
            {
                return Err("timestamps, indirect culling and Hi-Z are required".into());
            }
            let mut columns = [const { Vec::new() }; 5];
            let mut initial_gather_uploads = 0;
            for frame in 0..WARMUP + frames + 1 {
                let offset = if view == "moving" {
                    (frame as f32 * 0.05).sin() * 0.45
                } else {
                    0.
                };
                let vp = [
                    1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., offset, 0., 0., 1.,
                ];
                let edit = Instant::now();
                if view == "fixed_edit" && frame != 0 {
                    let y = if frame % 2 == 0 { -0.8 } else { -0.7 };
                    scene.apply(&command(2, 1, [-0.8, y, 0.1], 3))?;
                }
                if mixed && frame != 0 {
                    if frame % 2 == 0 {
                        scene.apply(&original_update)?;
                    } else {
                        scene.apply(&full_update)?;
                    }
                }
                let edit_ms = edit.elapsed().as_secs_f64() * 1000.;
                let submit = Instant::now();
                renderer.render(&scene, &target, WIDTH, HEIGHT, &vp);
                let submit_ms = submit.elapsed().as_secs_f64() * 1000.;
                let work = renderer.frame_work();
                let expected_slots = if frame == 0 || mixed {
                    count as usize
                } else {
                    usize::from(view == "fixed_edit")
                };
                assert_eq!(work.instance_upload_slots, expected_slots);
                assert_eq!(
                    work.instance_upload_bytes,
                    expected_slots * std::mem::size_of::<threex_core::Instance>()
                );
                assert!(work.direct_draws + work.indirect_draws > 0);
                if frame == 0 {
                    initial_gather_uploads = work.gather_index_uploads;
                } else if mixed && initial_gather_uploads > 0 {
                    assert_eq!(work.gather_index_uploads, 0);
                    assert_eq!(work.gather_index_reuses, initial_gather_uploads);
                }
                device.poll(wgpu::PollType::wait_indefinitely())?;
                let timing = if let Some(timing) = renderer.take_gpu_timing() {
                    timing
                } else {
                    // The first poll can enqueue the query resolve and readback.
                    device.poll(wgpu::PollType::wait_indefinitely())?;
                    renderer
                        .take_gpu_timing()
                        .ok_or("missing GPU timing sample")?
                };
                let values = [
                    edit_ms,
                    submit_ms,
                    timing.culling_ns / 1e6,
                    timing.hiz_build_ns / 1e6,
                    timing.drawing_ns / 1e6,
                ];
                let [edit, submit, cull, hiz, draw] = values;
                if frame == 0 || frame > WARMUP {
                    let phase = if frame == 0 { "first" } else { "warm" };
                    writeln!(
                        csv,
                        "{count},{hash},{view},{frame},{phase},{edit:.6},{submit:.6},{cull:.6},{hiz:.6},{draw:.6},{},{},{},{},{},{},{},{}",
                        work.direct_draws,
                        work.indirect_draws,
                        work.instance_upload_slots,
                        work.instance_upload_bytes,
                        work.bank_copies,
                        work.gather_dispatches,
                        work.gather_index_uploads,
                        work.gather_index_reuses
                    )?;
                }
                if frame > WARMUP {
                    for (column, value) in columns.iter_mut().zip(values) {
                        column.push(value);
                    }
                }
            }
            eprintln!("instances={count} view={view}");
            for (name, samples) in [
                "cpu_edit",
                "cpu_submit",
                "gpu_culling",
                "gpu_hiz",
                "gpu_draw",
            ]
            .into_iter()
            .zip(&mut columns)
            {
                report(name, samples);
            }
        }
    }
    csv.flush()?;
    Ok(())
}
