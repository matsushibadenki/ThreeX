//! Bounded reads against a caller-supplied, trusted mip catalog.
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
};
use threex_core::texture_mips::{MipError, MipLayout};

#[derive(Debug)]
pub enum MipReadError {
    Io(std::io::Error),
    Page(MipError),
}

/// The caller shares `remaining` across requests in the same batch.
/// Failed I/O keeps its charge. Budget rejection occurs before seek/allocation.
pub fn read_mip(
    file: &mut File,
    layout: &MipLayout,
    level: usize,
    remaining: &mut u64,
) -> Result<Vec<u8>, MipReadError> {
    let descriptor = layout
        .descriptor(level)
        .ok_or(MipReadError::Page(MipError::Layout))?;
    let bytes = layout.bytes(level).unwrap();
    *remaining = remaining
        .checked_sub(bytes)
        .ok_or(MipReadError::Page(MipError::Budget))?;
    file.seek(SeekFrom::Start(descriptor.offset))
        .map_err(MipReadError::Io)?;
    let mut data = vec![0; bytes as usize];
    file.read_exact(&mut data).map_err(MipReadError::Io)?;
    layout.validate(level, &data).map_err(MipReadError::Page)?;
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use threex_core::{asset_pages::page_hash, texture_mips::MipDescriptor};
    use threex_renderer::texture_mips::TextureMips;

    struct Fixture {
        path: std::path::PathBuf,
        layout: MipLayout,
    }
    impl Fixture {
        fn new(side: u32, levels: usize) -> Self {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "threex-mips-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            let mut file = File::options()
                .write(true)
                .create_new(true)
                .open(&path)
                .unwrap();
            let mut offset = 0;
            let mut descriptors = Vec::new();
            for level in 0..levels {
                let color = if level == 0 {
                    [255, 0, 0, 255]
                } else {
                    [0, 255, 0, 255]
                };
                let data = color.repeat(((side >> level).max(1).pow(2)) as usize);
                descriptors.push(MipDescriptor {
                    offset,
                    hash: page_hash(&data),
                });
                offset += data.len() as u64;
                file.write_all(&data).unwrap();
            }
            let layout = MipLayout::new([side; 2], &descriptors, offset).unwrap();
            Self { path, layout }
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    fn gpu() -> (wgpu::Device, wgpu::Queue) {
        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
        pollster::block_on(adapter.request_device(&Default::default())).unwrap()
    }

    fn draw_color(device: &wgpu::Device, queue: &wgpu::Queue, mip: &wgpu::TextureView) -> [u8; 4] {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label:Some("streaming mip sample"),
            source:wgpu::ShaderSource::Wgsl("
                @group(0) @binding(0) var source: texture_2d<f32>;
                @vertex fn vs(@builtin(vertex_index) i:u32) -> @builtin(position) vec4<f32> {
                    return vec4<f32>(array<vec2<f32>,3>(vec2<f32>(-1,-1),vec2<f32>(3,-1),vec2<f32>(-1,3))[i],0,1);
                }
                @fragment fn fs() -> @location(0) vec4<f32> {
                    return textureLoad(source,vec2<i32>(0),0);
                }".into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: None,
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::TextureFormat::Rgba8Unorm.into())],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(mip),
            }],
        });
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 4,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target.create_view(&Default::default()),
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
        }
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: Default::default(),
            },
            target.size(),
        );
        queue.submit([encoder.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| tx.send(result).unwrap());
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        rx.recv().unwrap().unwrap();
        (*readback.slice(..).get_mapped_range()).try_into().unwrap()
    }

    #[test]
    fn read_budget_precedes_io_and_rejects_invalid_layout() {
        let fixture = Fixture::new(8, 3);
        let mut file = File::open(&fixture.path).unwrap();
        let mut remaining = 255;
        assert!(matches!(
            read_mip(&mut file, &fixture.layout, 0, &mut remaining),
            Err(MipReadError::Page(MipError::Budget))
        ));
        assert_eq!(file.stream_position().unwrap(), 0);
        assert_eq!(remaining, 255);
        assert!(
            MipLayout::new(
                [u32::MAX; 2],
                &[fixture.layout.descriptor(0).unwrap()],
                u64::MAX
            )
            .is_err()
        );
    }

    #[test]
    #[ignore = "requires hardware Metal/WebGPU"]
    fn hardware_mips_keep_coarse_pixels_after_budget_and_corruption() {
        let fixture = Fixture::new(8, 3);
        let (device, queue) = gpu();
        device.push_error_scope(wgpu::ErrorFilter::Validation);
        let mut file = File::options()
            .read(true)
            .write(true)
            .open(&fixture.path)
            .unwrap();
        let mut remaining = 16;
        let mut pool = TextureMips::new(fixture.layout.clone(), 272);
        let coarse = read_mip(&mut file, &fixture.layout, 2, &mut remaining).unwrap();
        pool.upload(&device, &queue, 2, &coarse).unwrap();
        let check = |pool: &TextureMips, level, color| {
            let (actual, view) = pool.select(0).unwrap();
            assert_eq!(actual, level);
            assert_eq!(draw_color(&device, &queue, view), color);
        };
        let coarse = [0, 255, 0, 255];
        let fine = [255, 0, 0, 255];
        assert!(matches!(
            read_mip(&mut file, &fixture.layout, 0, &mut remaining),
            Err(MipReadError::Page(MipError::Budget))
        ));
        check(&pool, 2, coarse);
        let valid = read_mip(&mut file, &fixture.layout, 0, &mut 256).unwrap();
        let mut limited = TextureMips::new(fixture.layout.clone(), 16);
        let base = read_mip(&mut file, &fixture.layout, 2, &mut 16).unwrap();
        limited.upload(&device, &queue, 2, &base).unwrap();
        assert_eq!(
            limited.upload(&device, &queue, 0, &valid),
            Err(MipError::Budget)
        );
        check(&limited, 2, coarse);

        file.seek(SeekFrom::Start(0)).unwrap();
        file.write_all(&[1]).unwrap();
        assert!(matches!(
            read_mip(&mut file, &fixture.layout, 0, &mut 256),
            Err(MipReadError::Page(MipError::Checksum))
        ));
        check(&pool, 2, coarse);
        pool.upload(&device, &queue, 0, &valid).unwrap();
        check(&pool, 0, fine);
        assert!(!pool.evict_detail(2));
        assert!(pool.evict_detail(0));
        assert_eq!(pool.resident_bytes(), 16);
        check(&pool, 2, coarse);
        assert!(pollster::block_on(device.pop_error_scope()).is_none());
    }

    #[test]
    #[ignore = "Requires an accessible hardware GPU"]
    fn hardware_scene_streams_textured_uv_meshes_under_shared_budget() {
        use threex_renderer::{
            Renderer,
            textured_scene::{MipRequest, TexturedVertex},
        };
        let fixture = Fixture::new(8, 2);
        let mut file = File::options()
            .read(true)
            .write(true)
            .open(&fixture.path)
            .unwrap();
        let fine = read_mip(&mut file, &fixture.layout, 0, &mut 256).unwrap();
        let coarse = read_mip(&mut file, &fixture.layout, 1, &mut 64).unwrap();
        // Authored UVs select different texels of the same coarse page.
        let mut coarse = coarse;
        for texel in &mut coarse.as_chunks_mut::<4>().0[8..] {
            texel.copy_from_slice(&[0, 0, 255, 255]);
        }
        let layout = MipLayout::new(
            [8; 2],
            &[
                fixture.layout.descriptor(0).unwrap(),
                MipDescriptor {
                    offset: 256,
                    hash: page_hash(&coarse),
                },
            ],
            320,
        )
        .unwrap();
        let (device, queue) = gpu();
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let mut renderer = Renderer::new(device.clone(), queue.clone(), format);
        let layer = renderer.textured_scene();
        layer.set_budgets(384, 0).unwrap();
        let left = layer
            .register(&device, &queue, layout.clone(), &coarse)
            .unwrap();
        let right = layer
            .register(&device, &queue, layout.clone(), &coarse)
            .unwrap();
        let indices = [0, 1, 2, 0, 2, 3];
        for (material, x, y, half) in [(left, -0.5, 0.0, 0.45), (right, 0.5, 1.0, 0.35)] {
            let vertices = [
                [x - half, -half],
                [x + half, -half],
                [x + half, half],
                [x - half, half],
            ]
            .map(|[x, z]| TexturedVertex {
                position: [x, z, 0.5],
                uv: [x + 0.5, y],
            });
            layer
                .add_mesh(&device, material, &vertices, &indices)
                .unwrap();
        }
        let width = 32;
        let height = 32;
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let scene = threex_core::Scene::default();
        let vp = [
            1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.,
        ];
        let render = |renderer: &mut Renderer, vp: &[f32; 16], x_values: [u32; 2]| {
            renderer.render(
                &scene,
                &target.create_view(&Default::default()),
                width,
                height,
                vp,
            );
            let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: 8,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            let mut encoder = device.create_command_encoder(&Default::default());
            for (i, x) in x_values.into_iter().enumerate() {
                encoder.copy_texture_to_buffer(
                    wgpu::TexelCopyTextureInfo {
                        origin: wgpu::Origin3d { x, y: 16, z: 0 },
                        ..target.as_image_copy()
                    },
                    wgpu::TexelCopyBufferInfo {
                        buffer: &buffer,
                        layout: wgpu::TexelCopyBufferLayout {
                            offset: i as u64 * 4,
                            ..Default::default()
                        },
                    },
                    wgpu::Extent3d {
                        width: 1,
                        height: 1,
                        depth_or_array_layers: 1,
                    },
                );
            }
            queue.submit([encoder.finish()]);
            let (tx, rx) = std::sync::mpsc::channel();
            buffer
                .slice(..)
                .map_async(wgpu::MapMode::Read, move |r| tx.send(r).unwrap());
            device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            rx.recv().unwrap().unwrap();
            <[u8; 8]>::try_from(&*buffer.slice(..).get_mapped_range()).unwrap()
        };
        let coarse_pixels = [0, 255, 0, 255, 0, 0, 255, 255];
        assert_eq!(render(&mut renderer, &vp, [8, 24]), coarse_pixels);
        assert!(renderer.textured_scene().take_requests().is_empty());

        renderer.textured_scene().set_budgets(128, 512).unwrap();
        assert_eq!(render(&mut renderer, &vp, [8, 24]), coarse_pixels);
        assert!(renderer.textured_scene().take_requests().is_empty());

        renderer.textured_scene().set_budgets(384, 512).unwrap();
        assert_eq!(render(&mut renderer, &vp, [8, 24]), coarse_pixels);
        let [request]: [MipRequest; 1] = renderer
            .textured_scene()
            .take_requests()
            .try_into()
            .unwrap();
        assert_eq!((request.texture, request.level), (left, 0));
        file.seek(SeekFrom::Start(0)).unwrap();
        file.write_all(&[1]).unwrap();
        assert!(matches!(
            read_mip(&mut file, &layout, request.level, &mut 256),
            Err(MipReadError::Page(MipError::Checksum))
        ));
        assert_eq!(
            renderer
                .textured_scene()
                .complete(&device, &queue, request, Err(MipError::Checksum)),
            Err(MipError::Checksum)
        );
        assert_eq!(render(&mut renderer, &vp, [8, 24]), coarse_pixels);
        let [request]: [MipRequest; 1] = renderer
            .textured_scene()
            .take_requests()
            .try_into()
            .unwrap();
        assert_eq!(request.texture, right);
        let mut away = vp;
        away[12] = 3.;
        render(&mut renderer, &away, [8, 24]);
        assert!(
            !renderer
                .textured_scene()
                .complete(&device, &queue, request, Ok(&fine))
                .unwrap()
        );
        assert!(renderer.textured_scene().take_requests().is_empty());
        let mut moved = vp;
        moved[12] = -0.5;
        assert_eq!(
            &render(&mut renderer, &moved, [0, 16])[4..],
            &[0, 0, 255, 255]
        );
        let [new_request]: [MipRequest; 1] = renderer
            .textured_scene()
            .take_requests()
            .try_into()
            .unwrap();
        assert_eq!(new_request.texture, right);
        assert_ne!(new_request, request);
        assert!(
            !renderer
                .textured_scene()
                .complete(&device, &queue, request, Ok(&fine))
                .unwrap()
        );
        assert!(
            renderer
                .textured_scene()
                .complete(&device, &queue, new_request, Ok(&fine))
                .unwrap()
        );
        assert_eq!(
            &render(&mut renderer, &moved, [0, 16])[4..],
            &[255, 0, 0, 255]
        );
        assert_eq!(renderer.textured_scene().resident_bytes(), 384);
        renderer.textured_scene().set_budgets(128, 512).unwrap();
        assert_eq!(render(&mut renderer, &vp, [8, 24]), coarse_pixels);
        assert_eq!(renderer.textured_scene().resident_bytes(), 128);
    }

    #[test]
    #[ignore = "requires hardware GPU and warm filesystem cache"]
    fn hardware_mip_eager_vs_coarse_read_comparison() {
        let fixture = Fixture::new(2048, 7);
        let (device, queue) = gpu();
        let mut file = File::open(&fixture.path).unwrap();
        let mut samples = [Vec::new(), Vec::new()];
        let mut sizes = [0; 2];
        for i in 0..34 {
            for eager in [i % 2 == 0, i % 2 != 0] {
                let start = std::time::Instant::now();
                let mut budget = 32 * 1024 * 1024;
                let mut mips = TextureMips::new(fixture.layout.clone(), budget);
                let base = fixture.layout.count() - 1;
                let first = if eager { 0 } else { base };
                for level in (first..=base).rev() {
                    let bytes = read_mip(&mut file, &fixture.layout, level, &mut budget).unwrap();
                    mips.upload(&device, &queue, level, &bytes).unwrap();
                }
                queue.submit([]);
                device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
                let elapsed = start.elapsed().as_secs_f64() * 1_000.;
                let mode = usize::from(eager);
                sizes[mode] = mips.resident_bytes();
                if i >= 4 {
                    samples[mode].push(elapsed);
                }
            }
        }
        for (mode, samples) in samples.iter_mut().enumerate() {
            samples.sort_by(f64::total_cmp);
            println!(
                "eager={}: {} bytes, median {:.3} ms, p95 {:.3} ms",
                mode == 1,
                sizes[mode],
                (samples[14] + samples[15]) / 2.,
                samples[28]
            );
        }
    }
}
