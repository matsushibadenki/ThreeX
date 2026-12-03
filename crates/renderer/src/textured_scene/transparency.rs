use wgpu::{
    BlendComponent, BlendFactor, BlendOperation, BlendState, Color, ColorTargetState, ColorWrites,
    TextureFormat,
};

const FORMATS: [TextureFormat; 2] = [TextureFormat::Rgba16Float, TextureFormat::R16Float];

pub(super) fn targets() -> [Option<ColorTargetState>; 2] {
    let additive = BlendComponent {
        src_factor: BlendFactor::One,
        dst_factor: BlendFactor::One,
        operation: BlendOperation::Add,
    };
    [
        Some(ColorTargetState {
            format: FORMATS[0],
            blend: Some(BlendState {
                color: additive,
                alpha: additive,
            }),
            write_mask: ColorWrites::ALL,
        }),
        Some(ColorTargetState {
            format: FORMATS[1],
            blend: Some(BlendState {
                color: BlendComponent {
                    src_factor: BlendFactor::Zero,
                    dst_factor: BlendFactor::OneMinusSrc,
                    operation: BlendOperation::Add,
                },
                alpha: BlendComponent::REPLACE,
            }),
            write_mask: ColorWrites::RED,
        }),
    ]
}

struct Images {
    size: [u32; 2],
    views: [wgpu::TextureView; 2],
    bind: wgpu::BindGroup,
}

pub(crate) struct Transparency {
    pipeline: wgpu::RenderPipeline,
    images: Option<Images>,
}

impl Transparency {
    pub(super) fn new(device: &wgpu::Device, format: TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::include_wgsl!("transparency.wgsl"));
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("weighted transparency composite"),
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
                targets: &[Some(ColorTargetState {
                    format,
                    blend: Some(BlendState::ALPHA_BLENDING),
                    write_mask: ColorWrites::ALL,
                })],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        Self {
            pipeline,
            images: None,
        }
    }

    pub(crate) fn prepare(&mut self, device: &wgpu::Device, size: [u32; 2], active: bool) {
        if !active {
            self.images = None;
        } else if self
            .images
            .as_ref()
            .is_none_or(|images| images.size != size)
        {
            let views = FORMATS.map(|format| {
                device
                    .create_texture(&wgpu::TextureDescriptor {
                        label: Some("weighted transparency attachment"),
                        size: wgpu::Extent3d {
                            width: size[0],
                            height: size[1],
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format,
                        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                            | wgpu::TextureUsages::TEXTURE_BINDING,
                        view_formats: &[],
                    })
                    .create_view(&Default::default())
            });
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("weighted transparency inputs"),
                layout: &self.pipeline.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&views[0]),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&views[1]),
                    },
                ],
            });
            self.images = Some(Images { size, views, bind });
        }
    }

    pub(crate) fn accumulate<'a>(
        &self,
        encoder: &'a mut wgpu::CommandEncoder,
        depth: &wgpu::TextureView,
    ) -> wgpu::RenderPass<'a> {
        let images = self.images.as_ref().unwrap();
        encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("weighted transparency accumulation"),
            color_attachments: &[
                attachment(&images.views[0], wgpu::LoadOp::Clear(Color::TRANSPARENT)),
                attachment(&images.views[1], wgpu::LoadOp::Clear(Color::WHITE)),
            ],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: depth,
                depth_ops: None,
                stencil_ops: None,
            }),
            ..Default::default()
        })
    }

    pub(crate) fn composite(&self, encoder: &mut wgpu::CommandEncoder, color: &wgpu::TextureView) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("weighted transparency composite"),
            color_attachments: &[attachment(color, wgpu::LoadOp::Load)],
            ..Default::default()
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.images.as_ref().unwrap().bind, &[]);
        pass.draw(0..3, 0..1);
    }
}

fn attachment(
    view: &wgpu::TextureView,
    load: wgpu::LoadOp<Color>,
) -> Option<wgpu::RenderPassColorAttachment<'_>> {
    Some(wgpu::RenderPassColorAttachment {
        view,
        resolve_target: None,
        depth_slice: None,
        ops: wgpu::Operations {
            load,
            store: wgpu::StoreOp::Store,
        },
    })
}
