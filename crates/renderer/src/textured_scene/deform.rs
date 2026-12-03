use threex_core::texture_mips::MipError;
use wgpu::util::DeviceExt;

pub(super) struct Deformation {
    pub bind: wgpu::BindGroup,
    pub pose: wgpu::Buffer,
    pub previous: Vec<[u32; 4]>,
}

pub(super) fn pipeline(device: &wgpu::Device) -> wgpu::ComputePipeline {
    let shader = device.create_shader_module(wgpu::include_wgsl!("deform.wgsl"));
    device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("glTF vertex deformation"),
        layout: None,
        module: &shader,
        entry_point: Some("deform"),
        compilation_options: Default::default(),
        cache: None,
    })
}

impl Deformation {
    pub fn new(
        device: &wgpu::Device,
        pipeline: &wgpu::ComputePipeline,
        vertices: &wgpu::Buffer,
        geometry: &[[u32; 4]],
        pose: &[[u32; 4]],
    ) -> Result<Self, MipError> {
        let limits = device.limits();
        let limit = u64::from(limits.max_storage_buffer_binding_size).min(limits.max_buffer_size);
        if geometry.is_empty()
            || pose.is_empty()
            || [
                std::mem::size_of_val(geometry) as u64,
                std::mem::size_of_val(pose) as u64,
                vertices.size(),
            ]
            .into_iter()
            .any(|size| size > limit)
        {
            return Err(MipError::Budget);
        }
        let buffer = |label, bytes, usage| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents: bytes,
                usage: wgpu::BufferUsages::STORAGE | usage,
            })
        };
        let geometry = buffer(
            "glTF deformation inputs",
            bytemuck::cast_slice(geometry),
            wgpu::BufferUsages::empty(),
        );
        let pose = buffer(
            "glTF deformation pose",
            bytemuck::cast_slice(pose),
            wgpu::BufferUsages::COPY_DST,
        );
        let entries = [&geometry, &pose, vertices].map(wgpu::Buffer::as_entire_binding);
        let bindings = std::array::from_fn::<_, 3, _>(|i| wgpu::BindGroupEntry {
            binding: i as u32,
            resource: entries[i].clone(),
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("glTF deformation bindings"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &bindings,
        });
        Ok(Self {
            bind,
            pose,
            previous: Vec::new(),
        })
    }
}
