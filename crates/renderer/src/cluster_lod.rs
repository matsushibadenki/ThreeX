//! Bounded GPU traversal using CPU hysteresis decisions and authenticated residency.
use wgpu::util::DeviceExt;

pub(crate) type Candidate = [u32; 12];
pub(crate) struct ClusterLod(wgpu::ComputePipeline);
impl ClusterLod {
    pub fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("cluster LOD selector"),
            source: wgpu::ShaderSource::Wgsl(include_str!("cluster_lod.wgsl").into()),
        });
        Self(
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("cluster LOD selector"),
                layout: None,
                module: &shader,
                entry_point: Some("select_cut"),
                compilation_options: Default::default(),
                cache: None,
            }),
        )
    }

    pub fn encode(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        candidates: &[Candidate],
        timing: Option<&crate::gpu_timing::GpuTiming>,
    ) -> Option<wgpu::Buffer> {
        let count = candidates.len() as u64;
        let limits = device.limits();
        let bytes = count * size_of::<Candidate>() as u64;
        if count == 0
            || bytes > u64::from(limits.max_storage_buffer_binding_size).min(limits.max_buffer_size)
            || count.div_ceil(64) > u64::from(limits.max_compute_workgroups_per_dimension)
        {
            return None;
        }
        let input = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("cluster candidates"),
            contents: bytemuck::cast_slice(candidates),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let args = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("cluster indirect args"),
            size: count * crate::frustum::ARG_BYTES,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::INDIRECT
                | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.0.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: input.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: args.as_entire_binding(),
                },
            ],
        });
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: None,
            timestamp_writes: timing.and_then(|t| t.compute(0)),
        });
        pass.set_pipeline(&self.0);
        pass.set_bind_group(0, &bind, &[]);
        pass.dispatch_workgroups(count.div_ceil(64) as u32, 1, 1);
        drop(pass);
        Some(args)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires accessible Metal/WebGPU"]
    fn hardware_cluster_cut_matches_cpu() {
        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            required_features: wgpu::Features::INDIRECT_FIRST_INSTANCE,
            ..Default::default()
        }))
        .unwrap();
        let selector = ClusterLod::new(&device);
        let (manifest, _) = crate::asset_pages::hierarchy_tests::fixture();
        let tree = manifest.hierarchy().unwrap();
        let nodes = tree.nodes();
        assert_eq!(nodes.len(), 7);
        let mut candidates = Vec::new();
        let mut expected = Vec::new();
        for mask in 0..128u32 {
            for (visits, draws, refine_mask) in [
                (0, 4, 127u32),
                (3, 4, 127),
                (7, 2, 127),
                (7, 4, 127),
                (7, 4, 1),
                (7, 4, 0),
            ] {
                let first = candidates.len() as u32;
                let ready = |page: u32| mask & (1 << page) != 0;
                let refine = |id: usize| refine_mask & (1 << id) != 0;
                let cut = tree.select(visits, draws, |id, _| refine(id), ready);
                let mut siblings = [0; 7];
                for node in nodes {
                    for pair in node.children.windows(2) {
                        siblings[pair[0]] = first + pair[1] as u32;
                    }
                }
                for (id, node) in nodes.iter().enumerate() {
                    let selected = cut.nodes.contains(&id) || (id == 0 && cut.nodes.is_empty());
                    let indices = manifest.page(node.page).unwrap().indices;
                    candidates.push([
                        indices,
                        7,
                        first,
                        node.children
                            .first()
                            .map_or(0, |&child| first + child as u32),
                        siblings[id],
                        node.children.len() as u32,
                        u32::from(ready(node.page)),
                        u32::from(refine(id)),
                        visits as u32,
                        draws as u32,
                        first + 7,
                        0,
                    ]);
                    expected.push([indices, u32::from(selected), 0, 0, 7]);
                }
            }
        }
        let mut encoder = device.create_command_encoder(&Default::default());
        let args = selector
            .encode(&device, &mut encoder, &candidates, None)
            .unwrap();
        let output = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: args.size(),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_buffer_to_buffer(&args, 0, &output, 0, args.size());
        queue.submit([encoder.finish()]);
        let (send, recv) = std::sync::mpsc::channel();
        output
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                send.send(result).unwrap()
            });
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        recv.recv().unwrap().unwrap();
        assert_eq!(
            &*output.slice(..).get_mapped_range(),
            bytemuck::cast_slice::<_, u8>(&expected)
        );
    }
}
