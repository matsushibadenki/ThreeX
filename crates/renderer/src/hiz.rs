//! Maximum-depth pyramid for standard WebGPU depth (near 0, far 1).
pub(crate) struct HiZ {
    seed: wgpu::ComputePipeline,
    reduce: wgpu::ComputePipeline,
    texture: Option<wgpu::Texture>,
    dimensions: [u32; 2],
    key: Option<(threex_core::SceneStamp, [u32; 16], [u32; 2])>,
}

impl HiZ {
    pub fn new(device: &wgpu::Device) -> Option<Self> {
        let limits = device.limits();
        if limits.max_storage_textures_per_shader_stage == 0
            || limits.max_sampled_textures_per_shader_stage == 0
            || limits.max_compute_workgroup_size_y < 8
            || limits.max_bindings_per_bind_group < 7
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
        })
    }

    pub fn invalidate(&mut self) {
        self.key = None;
    }

    pub fn matches(&self, stamp: &threex_core::SceneStamp, vp: &[f32; 16], size: [u32; 2]) -> bool {
        self.key.as_ref().is_some_and(|(old, camera, viewport)| {
            old == stamp && *camera == vp.map(f32::to_bits) && *viewport == size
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
        if width.max(height) > limits.max_texture_dimension_2d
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

    pub fn remember(&mut self, stamp: threex_core::SceneStamp, vp: &[f32; 16], size: [u32; 2]) {
        self.key = Some((stamp, vp.map(f32::to_bits), size));
    }
}
