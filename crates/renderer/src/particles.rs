//! A deterministic ballistic emitter. The vertex shader reconstructs particles from instance IDs.
use crate::Renderer;

pub const MAX_PARTICLES: u32 = 65_536;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParticleEmitter {
    pub count: u32,
    pub origin: [f32; 3],
    pub lifetime: f32,
    /// Billboard radius in output pixels.
    pub radius: f32,
    /// Linear RGB.
    pub color: [f32; 3],
}

pub(crate) struct Particles {
    emitter: ParticleEmitter,
    phase: f32,
    pipeline: wgpu::RenderPipeline,
    bind: wgpu::BindGroup,
    uniform: wgpu::Buffer,
    uploaded: Option<[[f32; 4]; 3]>,
}

impl Renderer {
    pub fn set_particle_emitter(
        &mut self,
        emitter: Option<ParticleEmitter>,
    ) -> Result<(), &'static str> {
        let Some(value) = emitter else {
            self.particles = None;
            return Ok(());
        };
        if !(1..=MAX_PARTICLES).contains(&value.count)
            || !value.origin.iter().all(|v| v.is_finite())
            || !value.color.iter().all(|v| (0.0..=1.0).contains(v))
            || !(0.001..=3600.).contains(&value.lifetime)
            || !(0.25..=128.).contains(&value.radius)
        {
            return Err("Invalid particle emitter");
        }
        if !self
            .format
            .guaranteed_format_features(self.device.features())
            .flags
            .contains(wgpu::TextureFormatFeatureFlags::BLENDABLE)
        {
            return Err("Particle rendering requires a blendable color target");
        }
        if let Some(particles) = &mut self.particles {
            particles.emitter = value;
            particles.phase = 0.;
        } else {
            self.particles = Some(Particles::new(self, value));
        }
        Ok(())
    }

    /// Absolute playback time in seconds. Repeated renders at one time are deterministic.
    pub fn set_particle_time(&mut self, seconds: f64) -> Result<(), &'static str> {
        if !seconds.is_finite() || seconds < 0. {
            return Err("Invalid particle time");
        }
        let particles = self.particles.as_mut().ok_or("No particle emitter")?;
        let lifetime = f64::from(particles.emitter.lifetime);
        particles.phase = (seconds.rem_euclid(lifetime) / lifetime) as f32;
        Ok(())
    }
}

impl Particles {
    fn new(renderer: &Renderer, emitter: ParticleEmitter) -> Self {
        let device = &renderer.device;
        let shader = device.create_shader_module(wgpu::include_wgsl!("particles.wgsl"));
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("additive particle billboards"),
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
                targets: &[Some(wgpu::ColorTargetState {
                    format: renderer.format,
                    blend: Some(wgpu::BlendState {
                        color: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::One,
                            dst_factor: wgpu::BlendFactor::One,
                            operation: wgpu::BlendOperation::Add,
                        },
                        alpha: wgpu::BlendComponent::REPLACE,
                    }),
                    write_mask: wgpu::ColorWrites::COLOR,
                })],
            }),
            primitive: Default::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: false,
                depth_compare: wgpu::CompareFunction::Less,
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("particle emitter"),
            size: 48,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("particle inputs"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: renderer.camera.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: uniform.as_entire_binding(),
                },
            ],
        });
        Self {
            emitter,
            pipeline,
            bind,
            uniform,
            phase: 0.,
            uploaded: None,
        }
    }

    pub(crate) fn draw(
        &mut self,
        queue: &wgpu::Queue,
        pass: &mut wgpu::RenderPass<'_>,
        size: (u32, u32),
    ) {
        let e = self.emitter;
        let [x, y, z] = e.origin;
        let [r, g, b] = e.color;
        let data = [
            [x, y, z, e.lifetime],
            [r, g, b, self.phase],
            [
                2. * e.radius / size.0 as f32,
                2. * e.radius / size.1 as f32,
                0.,
                0.,
            ],
        ];
        if self.uploaded != Some(data) {
            queue.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&data));
            self.uploaded = Some(data);
        }
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind, &[]);
        pass.draw(0..6, 0..e.count);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::quantized_tests::{device, draw, pixels, texture};
    use threex_core::Document;

    #[test]
    #[ignore = "requires hardware GPU adapter"]
    fn hardware_particles_seek_pause_and_clear() {
        let (device, queue) = device(false);
        let mut renderer = Renderer::new(device, queue, wgpu::TextureFormat::Rgba8Unorm);
        let target = texture(&renderer);
        let doc = Document::default();
        let frame = |renderer: &mut Renderer| {
            draw(renderer, &doc, &target);
            pixels(renderer, &target)
        };
        let empty = frame(&mut renderer);
        let emitter = ParticleEmitter {
            count: 128,
            origin: [0., -0.5, 0.],
            lifetime: 1.,
            radius: 2.,
            color: [1., 0.4, 0.],
        };
        renderer.set_particle_emitter(Some(emitter)).unwrap();
        let first = frame(&mut renderer);
        assert!(first != empty);
        renderer.set_particle_time(0.25).unwrap();
        let next = frame(&mut renderer);
        assert!(next != first);
        assert!(frame(&mut renderer) == next);
        assert!(
            renderer
                .set_particle_emitter(Some(ParticleEmitter {
                    count: MAX_PARTICLES + 1,
                    ..emitter
                }))
                .is_err()
        );
        assert!(frame(&mut renderer) == next);
        renderer.set_particle_time(1.).unwrap();
        assert!(frame(&mut renderer) == first);
        renderer.set_particle_emitter(None).unwrap();
        assert!(frame(&mut renderer) == empty);
    }
}
