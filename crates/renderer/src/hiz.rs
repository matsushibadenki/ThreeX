//! Maximum-depth pyramid for standard WebGPU depth (near 0, far 1).
#[derive(PartialEq, Eq)]
pub(crate) struct AssetDepthKey {
    pub reference: threex_core::AssetRef,
    pub range: std::ops::Range<u32>,
    pub page: Option<crate::resource_handles::ResourceHandle>,
    pub bounds: [u32; 6],
}

pub(crate) struct HiZ {
    seed: wgpu::ComputePipeline,
    reduce: wgpu::ComputePipeline,
    texture: Option<wgpu::Texture>,
    dimensions: [u32; 2],
    key: Option<(threex_core::SceneStamp, [u32; 16], [u32; 2])>,
    assets: Vec<AssetDepthKey>,
}

impl HiZ {
    pub fn new(device: &wgpu::Device) -> Option<Self> {
        let limits = device.limits();
        if limits.max_storage_textures_per_shader_stage == 0
            || limits.max_sampled_textures_per_shader_stage == 0
            || limits.max_compute_workgroup_size_y < 8
            || limits.max_bindings_per_bind_group < 7
            || limits.max_uniform_buffers_per_shader_stage < 2
        {
            return None;
        }
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Hi-Z depth reduction"),
            source: wgpu::ShaderSource::Wgsl(include_str!("hiz.wgsl").into()),
        });
        let pipeline = |entry_point| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("Hi-Z depth reduction"),
                layout: None,
                module: &shader,
                entry_point: Some(entry_point),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        Some(Self {
            seed: pipeline("seed"),
            reduce: pipeline("reduce"),
            texture: None,
            dimensions: [0; 2],
            key: None,
            assets: Vec::new(),
        })
    }

    pub fn invalidate(&mut self) {
        self.key = None;
        self.assets.clear();
    }

    pub fn matches(
        &self,
        stamp: &threex_core::SceneStamp,
        vp: &[f32; 16],
        size: [u32; 2],
        assets: &[AssetDepthKey],
    ) -> bool {
        self.key.as_ref().is_some_and(|(old, camera, viewport)| {
            old == stamp
                && *camera == vp.map(f32::to_bits)
                && *viewport == size
                && self.assets == assets
        })
    }

    pub fn view(&self) -> Option<wgpu::TextureView> {
        self.texture
            .as_ref()
            .map(|texture| texture.create_view(&Default::default()))
    }

    pub fn build(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        depth: &wgpu::TextureView,
        size: [u32; 2],
    ) -> bool {
        let [Some(width), Some(height)] = size.map(u32::checked_next_power_of_two) else {
            return false;
        };
        let limits = device.limits();
        // Limit the padded base to 8M texels (at most 8M * 4 bytes before mips).
        if u64::from(width) * u64::from(height) > 8 * 1024 * 1024
            || width.max(height) > limits.max_texture_dimension_2d
            || width.max(height).div_ceil(8) > limits.max_compute_workgroups_per_dimension
        {
            return false;
        }
        let levels = width.max(height).ilog2() + 1;
        if self.dimensions != [width, height] {
            self.texture = Some(device.create_texture(&wgpu::TextureDescriptor {
                label: Some("Hi-Z pyramid"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: levels,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::R32Float,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING,
                view_formats: &[],
            }));
            self.dimensions = [width, height];
        }
        let texture = self.texture.as_ref().unwrap();
        let mip = |level| {
            texture.create_view(&wgpu::TextureViewDescriptor {
                base_mip_level: level,
                mip_level_count: Some(1),
                ..Default::default()
            })
        };
        for level in 0..levels {
            let (pipeline, input, binding) = if level == 0 {
                (&self.seed, depth.clone(), 0)
            } else {
                (&self.reduce, mip(level - 1), 1)
            };
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &pipeline.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry {
                        binding,
                        resource: wgpu::BindingResource::TextureView(&input),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(&mip(level)),
                    },
                ],
            });
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.dispatch_workgroups(
                (width >> level).max(1).div_ceil(8),
                (height >> level).max(1).div_ceil(8),
                1,
            );
        }
        true
    }

    pub fn remember(
        &mut self,
        stamp: threex_core::SceneStamp,
        vp: &[f32; 16],
        size: [u32; 2],
        assets: Vec<AssetDepthKey>,
    ) {
        self.assets = assets;
        self.key = Some((stamp, vp.map(f32::to_bits), size));
    }
}

#[cfg(test)]
mod tests {
    use crate::Renderer;
    use threex_core::{Scene, identity};

    fn update(
        id: u32,
        geometry: u32,
        position: [f32; 3],
        scale: [f32; 3],
        color: [f32; 3],
    ) -> [u8; 64] {
        let mut command = [0; 64];
        command[..4].copy_from_slice(&2u32.to_le_bytes());
        command[4..8].copy_from_slice(&id.to_le_bytes());
        for (i, value) in position
            .into_iter()
            .chain([0.; 3])
            .chain(scale)
            .chain(color)
            .enumerate()
        {
            command[8 + i * 4..12 + i * 4].copy_from_slice(&value.to_le_bytes());
        }
        command[56..60].copy_from_slice(&(3 | geometry).to_le_bytes());
        command
    }

    fn scene() -> Scene {
        let mut scene = Scene::default();
        let mut commands = Vec::new();
        for id in [1u32, 2] {
            let mut create = [0; 64];
            create[..4].copy_from_slice(&1u32.to_le_bytes());
            create[4..8].copy_from_slice(&id.to_le_bytes());
            commands.extend(create);
        }
        commands.extend(update(1, 4, [0., 0., 0.25], [1.9, 1.9, 1.], [1., 0., 0.]));
        commands.extend(update(2, 0, [0., 0., 0.75], [0.15; 3], [0., 1., 0.]));
        scene.apply(&commands).unwrap();
        scene
    }

    fn asset_scene(
        boxes: u32,
    ) -> (
        threex_core::Document,
        threex_core::asset_pages::AssetManifest,
        [Vec<u8>; 2],
    ) {
        use threex_core::asset_pages::{
            AssetManifest, DESCRIPTOR_BYTES, HEADER_BYTES, PageDescriptor, page_hash,
        };
        let encode = |vertices: &[[f32; 3]], indices: &[u32]| {
            vertices
                .iter()
                .flatten()
                .flat_map(|v| v.to_le_bytes())
                .chain(indices.iter().flat_map(|i| i.to_le_bytes()))
                .collect::<Vec<_>>()
        };
        let payload = [
            encode(
                &[[-0.9, -0.9, 0.25], [-0.7, -0.9, 0.25], [-0.9, -0.7, 0.25]],
                &[0, 1, 2],
            ),
            encode(
                &[
                    [-0.95, -0.95, 0.25],
                    [0.95, -0.95, 0.25],
                    [0.95, 0.95, 0.25],
                    [-0.95, 0.95, 0.25],
                ],
                &[0, 1, 2, 0, 2, 3],
            ),
        ];
        let mut offset = (HEADER_BYTES + 2 * DESCRIPTOR_BYTES) as u64;
        let pages = std::array::from_fn::<_, 2, _>(|i| {
            let page = PageDescriptor {
                offset,
                length: payload[i].len() as u64,
                vertices: 3 + i as u32,
                indices: 3 + 3 * i as u32,
                error: 1. - i as f32,
                hash: page_hash(&payload[i]),
            };
            offset += page.length;
            page
        });
        let (reference, metadata) = AssetManifest::encode(
            threex_core::AssetId::from_bytes([31; 16]).unwrap(),
            1,
            [-0.95, -0.95, 0.24, 0.95, 0.95, 0.26],
            offset,
            &pages,
        )
        .unwrap();
        let mut document = threex_core::Document::default();
        document
            .bind_document_id(threex_core::DocumentId::from_bytes([32; 16]).unwrap())
            .unwrap();
        let mut commands = Vec::new();
        for id in 1..=boxes + 1 {
            let mut create = [0; 64];
            create[..4].copy_from_slice(&1u32.to_le_bytes());
            create[4..8].copy_from_slice(&id.to_le_bytes());
            commands.extend(create);
            if id == 1 {
                commands.extend(update(id, 0, [0.; 3], [1.; 3], [1., 0., 0.]));
                commands.extend(threex_core::asset_command(id, Some(reference)));
            } else {
                let x = if boxes > 1 && id % 4 == 0 { 3. } else { 0. };
                commands.extend(update(id, 0, [x, 0., 0.75], [0.15; 3], [0., 1., 0.]));
            }
        }
        for (revision, chunk) in commands.chunks(128 * 1024).enumerate() {
            document.commit(revision as u64, chunk).unwrap();
        }
        (
            document,
            AssetManifest::decode(&metadata, reference).unwrap(),
            payload,
        )
    }

    fn upload(
        renderer: &mut Renderer,
        document: &threex_core::Document,
        manifest: &threex_core::asset_pages::AssetManifest,
        page: u32,
        payload: Vec<u8>,
    ) {
        let crate::PageAdmission::Load(request) = renderer
            .request_asset_page(document, 1, manifest.clone(), page)
            .unwrap()
        else {
            panic!()
        };
        renderer
            .complete_asset_page(
                document,
                request,
                Ok(manifest.decode_page(page, payload).unwrap()),
            )
            .unwrap();
    }

    fn read(device: &wgpu::Device, buffer: &wgpu::Buffer) -> wgpu::BufferView {
        let (send, recv) = std::sync::mpsc::channel();
        buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                send.send(result).unwrap()
            });
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        recv.recv().unwrap().unwrap();
        buffer.slice(..).get_mapped_range()
    }

    #[test]
    #[ignore = "requires a hardware GPU adapter"]
    fn hardware_hiz_keeps_revealed_geometry_after_camera_and_occluder_changes() {
        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            required_features: wgpu::Features::INDIRECT_FIRST_INSTANCE,
            ..Default::default()
        }))
        .unwrap();
        device.push_error_scope(wgpu::ErrorFilter::Validation);
        let mut renderer = Renderer::new(device, queue, wgpu::TextureFormat::Rgba8Unorm);
        assert!(renderer.set_gpu_culling(true));
        assert!(renderer.set_hiz_occlusion(true));
        let target = renderer.device.create_texture(&wgpu::TextureDescriptor {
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
        });
        let target_view = target.create_view(&Default::default());
        let center = |renderer: &Renderer| {
            let buffer = renderer.device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: 256,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            let mut encoder = renderer.device.create_command_encoder(&Default::default());
            encoder.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo {
                    texture: &target,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x: 32, y: 32, z: 0 },
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyBufferInfo {
                    buffer: &buffer,
                    layout: wgpu::TexelCopyBufferLayout::default(),
                },
                wgpu::Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: 1,
                },
            );
            renderer.queue.submit([encoder.finish()]);
            let pixels = read(&renderer.device, &buffer);
            <[u8; 4]>::try_from(&pixels[..4]).unwrap()
        };
        let mut scene = scene();
        let vp: [f32; 16] = bytemuck::cast(identity());
        renderer.render(&scene, &target_view, 64, 64, &vp);
        renderer.render(&scene, &target_view, 64, 64, &vp);
        assert_eq!(center(&renderer), [255, 0, 0, 255]);
        let pyramid = renderer.hiz.as_ref().unwrap().view().unwrap();
        let mut encoder = renderer.device.create_command_encoder(&Default::default());
        let dispatch = renderer
            .frustum
            .as_ref()
            .unwrap()
            .encode(
                &renderer.device,
                &mut encoder,
                &renderer.camera,
                &renderer.banks[0],
                &[[0, 1, 36, 0]],
                Some((&pyramid, [64, 64])),
            )
            .unwrap();
        let output = renderer.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 20,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_buffer_to_buffer(&dispatch[0].args, 0, &output, 0, 20);
        renderer.queue.submit([encoder.finish()]);
        assert_eq!(
            bytemuck::cast_slice::<u8, u32>(&read(&renderer.device, &output))[1],
            0
        );

        let mut moved = vp;
        moved[8] = 3.;
        moved[12] = -2.25;
        renderer.render(&scene, &target_view, 64, 64, &moved);
        assert_eq!(center(&renderer), [0, 255, 0, 255]);
        renderer.render(&scene, &target_view, 64, 64, &vp);
        scene
            .apply(&update(1, 4, [3., 0., 0.25], [1.9, 1.9, 1.], [1., 0., 0.]))
            .unwrap();
        renderer.render(&scene, &target_view, 64, 64, &vp);
        assert_eq!(center(&renderer), [0, 255, 0, 255]);
        assert_eq!(renderer.batches.transfer_count(1, false), 1);
        let (mut document, manifest, payload) = asset_scene(1);
        // Register the proxy without uploading its root.
        let crate::PageAdmission::Load(request) = renderer
            .request_asset_page(&document, 1, manifest.clone(), 0)
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(
            renderer.complete_asset_page(&document, request, Err(crate::PageFailure::ReadFailed)),
            Err(crate::PageFailure::ReadFailed)
        );
        let render =
            |renderer: &mut Renderer, document: &threex_core::Document, camera: &[f32; 16]| {
                renderer.render(document.scene(), &target_view, 64, 64, camera);
                center(renderer)
            };
        let red = [255, 0, 0, 255];
        let green = [0, 255, 0, 255];
        assert_eq!(render(&mut renderer, &document, &vp), red);
        assert_eq!(render(&mut renderer, &document, &vp), red);
        assert_eq!(render(&mut renderer, &document, &moved), green);
        assert_eq!(render(&mut renderer, &document, &vp), red);
        upload(&mut renderer, &document, &manifest, 0, payload[0].clone());
        assert_eq!(render(&mut renderer, &document, &vp), green);
        upload(&mut renderer, &document, &manifest, 1, payload[1].clone());
        assert_eq!(render(&mut renderer, &document, &vp), red);
        assert_eq!(render(&mut renderer, &document, &vp), red);
        renderer.evict_asset_detail(manifest.reference());
        assert_eq!(render(&mut renderer, &document, &vp), green);
        upload(&mut renderer, &document, &manifest, 1, payload[1].clone());
        assert_eq!(render(&mut renderer, &document, &vp), red);
        document
            .commit(1, &update(1, 0, [3., 0., 0.], [1.; 3], [1., 0., 0.]))
            .unwrap();
        assert_eq!(render(&mut renderer, &document, &vp), green);
        output.unmap();
        // Reverse the roles: a primitive covers a resident asset cluster.
        document
            .commit(
                2,
                &[
                    update(1, 0, [0., 0., 0.7], [0.15; 3], [1., 0., 0.]),
                    update(2, 0, [0., 0., 0.2], [1.9, 1.9, 0.1], [0., 1., 0.]),
                ]
                .concat(),
            )
            .unwrap();
        assert_eq!(render(&mut renderer, &document, &vp), green);
        assert_eq!(render(&mut renderer, &document, &vp), green);
        let hiz = renderer.hiz.as_ref().unwrap();
        let mut encoder = renderer.device.create_command_encoder(&Default::default());
        let args = renderer
            .encode_asset_occlusion(
                &mut encoder,
                document.scene(),
                &hiz.assets,
                &hiz.view().unwrap(),
                [64, 64],
            )
            .unwrap();
        encoder.copy_buffer_to_buffer(&args, 0, &output, 0, 20);
        renderer.queue.submit([encoder.finish()]);
        assert_eq!(
            bytemuck::cast_slice::<u8, u32>(&read(&renderer.device, &output))[1],
            0
        );
        output.unmap();
        assert_eq!(render(&mut renderer, &document, &moved), red);
        renderer.evict_asset_detail(manifest.reference());
        assert_ne!(render(&mut renderer, &document, &moved), red);
        upload(&mut renderer, &document, &manifest, 1, payload[1].clone());
        assert_eq!(render(&mut renderer, &document, &moved), red);
        assert!(pollster::block_on(renderer.device.pop_error_scope()).is_none());
    }
    #[test]
    #[ignore = "hardware timing"]
    fn hardware_hiz_100k_dynamic_comparison() {
        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            required_features: wgpu::Features::INDIRECT_FIRST_INSTANCE,
            ..Default::default()
        }))
        .unwrap();
        device.push_error_scope(wgpu::ErrorFilter::Validation);
        let mut renderer = Renderer::new(device, queue, wgpu::TextureFormat::Rgba8Unorm);
        let (document, manifest, payload) = asset_scene(100_000);
        for (page, bytes) in payload.into_iter().enumerate() {
            upload(&mut renderer, &document, &manifest, page as u32, bytes);
        }
        let target = renderer
            .device
            .create_texture(&wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d {
                    width: 512,
                    height: 512,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            })
            .create_view(&Default::default());
        let vp: [f32; 16] = bytemuck::cast(identity());
        for (label, gpu, hiz) in [
            ("direct", false, false),
            ("frustum", true, false),
            ("frustum+hiz", true, true),
        ] {
            assert_eq!(renderer.set_gpu_culling(gpu), gpu);
            assert_eq!(renderer.set_hiz_occlusion(hiz), hiz);
            let frame = |renderer: &mut Renderer, frame_index: usize| {
                let mut camera = vp;
                camera[8] = (frame_index as f32 * 0.4).sin() * 0.75;
                camera[12] = (frame_index as f32 * 0.4).cos() * 0.2;
                renderer.render(document.scene(), &target, 512, 512, &camera);
                renderer
                    .device
                    .poll(wgpu::PollType::wait_indefinitely())
                    .unwrap();
            };
            for i in 0..4 {
                frame(&mut renderer, i);
            }
            if hiz {
                let key = renderer.hiz.as_ref().unwrap();
                assert!(key.key.is_some());
                assert_eq!(key.assets.len(), 1);
            }
            let mut samples = Vec::new();
            for i in 4..19 {
                let start = std::time::Instant::now();
                frame(&mut renderer, i);
                samples.push(start.elapsed().as_secs_f64() * 1_000.);
            }
            samples.sort_by(f64::total_cmp);
            println!(
                "{} {}: median {:.3} ms (min {:.3}, max {:.3})",
                adapter.get_info().name,
                label,
                samples[7],
                samples[0],
                samples[14]
            );
        }
        assert!(pollster::block_on(renderer.device.pop_error_scope()).is_none());
    }
}
