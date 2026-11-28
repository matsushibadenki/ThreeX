//! Conservative primitive block rejection over existing Instance banks.
use wgpu::util::DeviceExt;

pub(crate) const BLOCK: u32 = 64;
pub(crate) const MAX_JOBS: usize = 4096;
pub(crate) const ARG_BYTES: u64 = 20;

pub(crate) struct Frustum {
    pipeline: wgpu::ComputePipeline,
    hiz_pipeline: Option<wgpu::ComputePipeline>,
    asset_hiz_pipeline: Option<wgpu::ComputePipeline>,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Options<'a> {
    pub hiz: Option<(&'a wgpu::TextureView, [u32; 2])>,
    pub timing: Option<&'a crate::gpu_timing::GpuTiming>,
}

pub(crate) struct Dispatch {
    pub args: wgpu::Buffer,
    pub visible: wgpu::Buffer,
    pub counts: Vec<u32>,
}

struct Partition {
    base: u64,
    end: u64,
    jobs: Vec<[u32; 4]>,
    slots: u64,
}

fn partition(
    limits: &wgpu::Limits,
    source_slots: u64,
    jobs: &[[u32; 4]],
) -> Option<Vec<Partition>> {
    let window = crate::gather::window_slots(limits);
    let binding = u64::from(limits.max_storage_buffer_binding_size).min(limits.max_buffer_size);
    let max_jobs =
        (binding / ARG_BYTES).min(u64::from(limits.max_compute_workgroups_per_dimension) * 64);
    if window == 0 || max_jobs == 0 {
        return None;
    }
    let mut result: Vec<Partition> = Vec::new();
    let mut total_jobs = 0;
    for &[first, count, indices, _] in jobs {
        let mut first = u64::from(first);
        let end = first + u64::from(count);
        if end > source_slots || count > BLOCK {
            return None;
        }
        while first < end {
            let base = first / window * window;
            let window_end = (base + window).min(source_slots);
            let count = end.min(window_end) - first;
            if result.last().is_none_or(|p| {
                p.base != base
                    || p.jobs.len() as u64 == max_jobs
                    || (p.slots + count) * 80 > binding
            }) {
                result.push(Partition {
                    base,
                    end: first,
                    jobs: Vec::new(),
                    slots: 0,
                });
            }
            let part = result.last_mut().unwrap();
            part.jobs.push([
                (first - base) as u32,
                count as u32,
                indices,
                part.slots as u32,
            ]);
            part.end = part.end.max(first + count);
            part.slots += count;
            total_jobs += 1;
            if total_jobs > MAX_JOBS {
                return None;
            }
            first += count;
        }
    }
    (!result.is_empty()).then_some(result)
}

impl Frustum {
    pub fn new(device: &wgpu::Device) -> Option<Self> {
        if !device
            .features()
            .contains(wgpu::Features::INDIRECT_FIRST_INSTANCE)
            || !crate::gather::supported(&device.limits())
            || device.limits().max_bindings_per_bind_group < 5
            || device.limits().max_storage_buffers_per_shader_stage < 4
            || device.limits().max_uniform_buffers_per_shader_stage == 0
        {
            return None;
        }
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("frustum culling"),
            source: wgpu::ShaderSource::Wgsl(include_str!("frustum.wgsl").into()),
        });
        let pipeline = |entry_point| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("primitive frustum culling"),
                layout: None,
                module: &shader,
                entry_point: Some(entry_point),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        let limits = device.limits();
        let hiz_pipeline = (limits.max_bindings_per_bind_group >= 7
            && limits.max_sampled_textures_per_shader_stage > 0
            && limits.max_uniform_buffers_per_shader_stage >= 2)
            .then(|| pipeline("cull_hiz"));
        let asset_hiz_pipeline = (hiz_pipeline.is_some()
            && limits.max_bindings_per_bind_group >= 8)
            .then(|| pipeline("cull_asset_hiz"));
        Some(Self {
            pipeline: pipeline("cull"),
            hiz_pipeline,
            asset_hiz_pipeline,
        })
    }

    pub fn encode_asset_hiz(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        camera: &wgpu::Buffer,
        view: (&wgpu::TextureView, [u32; 2]),
        jobs: &[[u32; 12]],
        timing: Option<&crate::gpu_timing::GpuTiming>,
    ) -> Option<wgpu::Buffer> {
        let (pyramid, size) = view;
        let pipeline = self.asset_hiz_pipeline.as_ref()?;
        let limits = device.limits();
        let bytes = std::mem::size_of_val(jobs) as u64;
        let groups = jobs.len().div_ceil(64) as u32;
        if jobs.is_empty()
            || jobs.len() > MAX_JOBS
            || bytes > u64::from(limits.max_storage_buffer_binding_size).min(limits.max_buffer_size)
            || groups > limits.max_compute_workgroups_per_dimension
        {
            return None;
        }
        let uniform = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("asset Hi-Z viewport"),
            contents: bytemuck::cast_slice(&[size[0], size[1], 0, 0]),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let input = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("asset Hi-Z bounds and draws"),
            contents: bytemuck::cast_slice(jobs),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let args = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("asset Hi-Z indirect args"),
            size: jobs.len() as u64 * ARG_BYTES,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::INDIRECT
                | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: camera.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: args.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: wgpu::BindingResource::TextureView(pyramid),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 7,
                    resource: input.as_entire_binding(),
                },
            ],
        });
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: None,
            timestamp_writes: timing.and_then(|t| t.compute(0)),
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &bind, &[]);
        pass.dispatch_workgroups(groups, 1, 1);
        drop(pass);
        Some(args)
    }

    pub fn encode(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        camera: &wgpu::Buffer,
        instances: &wgpu::Buffer,
        jobs: &[[u32; 4]],
        options: Options<'_>,
    ) -> Option<Vec<Dispatch>> {
        if !instances.usage().contains(wgpu::BufferUsages::STORAGE) {
            return None;
        }
        let parts = partition(&device.limits(), instances.size() / 80, jobs)?;
        Some(
            parts
                .into_iter()
                .map(|part| {
                    self.encode_partition(device, encoder, camera, instances, part, options)
                })
                .collect(),
        )
    }

    fn encode_partition(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        camera: &wgpu::Buffer,
        instances: &wgpu::Buffer,
        part: Partition,
        options: Options<'_>,
    ) -> Dispatch {
        let count = part.jobs.len() as u64;
        let counts = part.jobs.iter().map(|job| job[1]).collect();
        let visible = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("compacted visible instances"),
            size: part.slots * 80,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::VERTEX
                | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let jobs = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("frustum jobs"),
            contents: bytemuck::cast_slice(&part.jobs),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let args = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("frustum indirect args"),
            size: count * ARG_BYTES,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::INDIRECT
                | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let hiz = options.hiz.zip(self.hiz_pipeline.as_ref());
        let viewport = hiz.map(|((_, [width, height]), _)| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("Hi-Z viewport"),
                contents: bytemuck::cast_slice(&[width, height, 0, 0]),
                usage: wgpu::BufferUsages::UNIFORM,
            })
        });
        let pipeline = hiz.map_or(&self.pipeline, |(_, pipeline)| pipeline);
        let mut entries = vec![
            wgpu::BindGroupEntry {
                binding: 0,
                resource: camera.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: instances,
                    offset: part.base * 80,
                    size: std::num::NonZeroU64::new((part.end - part.base) * 80),
                }),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: jobs.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: args.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: visible.as_entire_binding(),
            },
        ];
        if let Some(((texture, _), _)) = hiz {
            entries.push(wgpu::BindGroupEntry {
                binding: 5,
                resource: wgpu::BindingResource::TextureView(texture),
            });
            entries.push(wgpu::BindGroupEntry {
                binding: 6,
                resource: viewport.as_ref().unwrap().as_entire_binding(),
            });
        }
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &entries,
        });
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: None,
            timestamp_writes: options.timing.and_then(|t| t.compute(0)),
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &bind, &[]);
        pass.dispatch_workgroups(count.div_ceil(64) as u32, 1, 1);
        drop(pass);
        Dispatch {
            args,
            visible,
            counts,
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "requires a hardware GPU adapter"]
    fn hardware_cull_arguments_match_conservative_cpu_reference() {
        use super::*;
        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            required_features: wgpu::Features::INDIRECT_FIRST_INSTANCE,
            required_limits: wgpu::Limits {
                max_storage_buffer_binding_size: 2560,
                ..Default::default()
            },
            ..Default::default()
        }))
        .unwrap();
        let frustum = Frustum::new(&device).unwrap();
        let instances: Vec<_> = (0..70)
            .map(|i| {
                let mut model = threex_core::identity();
                model[3] = [if i % 3 == 0 { 10. } else { 0. }, 0., 0.5, 1.];
                threex_core::Instance {
                    model,
                    color: [i as f32, 1., 1., 1.],
                }
            })
            .collect();
        let vp: [f32; 16] = bytemuck::cast(threex_core::identity());
        let buffer = |bytes, usage| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: None,
                contents: bytes,
                usage,
            })
        };
        let camera = buffer(bytemuck::cast_slice(&vp), wgpu::BufferUsages::UNIFORM);
        let data = buffer(
            bytemuck::cast_slice(&instances),
            wgpu::BufferUsages::STORAGE,
        );
        let jobs = [[0, 64, 36, 0], [64, 6, 36, 0]];
        let mut encoder = device.create_command_encoder(&Default::default());
        let dispatches = frustum
            .encode(
                &device,
                &mut encoder,
                &camera,
                &data,
                &jobs,
                Options::default(),
            )
            .unwrap();
        assert!(dispatches.len() > 1);
        let readbacks: Vec<_> = dispatches
            .iter()
            .map(|dispatch| {
                let args_size = dispatch.args.size();
                let visible_size = dispatch.visible.size();
                let readback = device.create_buffer(&wgpu::BufferDescriptor {
                    label: None,
                    size: args_size + visible_size,
                    usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                    mapped_at_creation: false,
                });
                encoder.copy_buffer_to_buffer(&dispatch.args, 0, &readback, 0, args_size);
                encoder.copy_buffer_to_buffer(
                    &dispatch.visible,
                    0,
                    &readback,
                    args_size,
                    visible_size,
                );
                readback
            })
            .collect();
        queue.submit([encoder.finish()]);
        let view = threex_core::visibility::BoundsView::new(&vp, 32, 32).unwrap();
        let mut first = 0;
        for (dispatch, readback) in dispatches.iter().zip(readbacks) {
            let (send, recv) = std::sync::mpsc::channel();
            readback
                .slice(..)
                .map_async(wgpu::MapMode::Read, move |result| {
                    send.send(result).unwrap()
                });
            device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            recv.recv().unwrap().unwrap();
            let mapped = readback.slice(..).get_mapped_range();
            let (args, visible) = mapped.split_at(dispatch.args.size() as usize);
            let words: &[u32] = bytemuck::cast_slice(args);
            let mut destination = 0;
            for (&count, args) in dispatch.counts.iter().zip(words.as_chunks::<5>().0) {
                let end = first + count as usize;
                let expected: Vec<_> = instances[first..end]
                    .iter()
                    .copied()
                    .filter(|instance| {
                        view.assess([-1., -1., -1., 1., 1., 1.], &instance.model, 0.)
                            .visibility
                            != threex_core::visibility::BoundsVisibility::Outside
                    })
                    .collect();
                assert_eq!(*args, [36, expected.len() as u32, 0, 0, destination as u32]);
                let start = destination * 80;
                assert_eq!(
                    &visible[start..start + expected.len() * 80],
                    bytemuck::cast_slice::<_, u8>(&expected)
                );
                first = end;
                destination += count as usize;
            }
        }
        assert_eq!(first, instances.len());
    }

    #[test]
    fn shader_validates() {
        let module = naga::front::wgsl::parse_str(include_str!("frustum.wgsl")).unwrap();
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        )
        .validate(&module)
        .unwrap();
    }
}
