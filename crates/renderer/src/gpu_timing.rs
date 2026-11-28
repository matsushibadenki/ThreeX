//! Opt-in, single-flight GPU timestamp readback.
use std::sync::mpsc::{self, Receiver};

pub const FEATURES: wgpu::Features =
    wgpu::Features::TIMESTAMP_QUERY.union(wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GpuFrameTiming {
    pub culling_ns: f64,
    pub drawing_ns: f64,
    pub hiz_build_ns: f64,
}

pub(crate) struct GpuTiming {
    queries: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    readback: wgpu::Buffer,
    pending: Option<Receiver<Result<(), wgpu::BufferAsyncError>>>,
    stages: std::cell::RefCell<Vec<usize>>,
    overflow: std::cell::Cell<bool>,
    work_done: Option<Receiver<()>>,
}

impl GpuTiming {
    const COUNT: u32 = 512;
    const BYTES: u64 = 8 * Self::COUNT as u64;

    pub fn new(device: &wgpu::Device) -> Option<Self> {
        if !device.features().contains(FEATURES)
            || device.limits().max_storage_buffers_per_shader_stage == 0
            || device.limits().max_sampled_textures_per_shader_stage == 0
            || device.limits().max_bindings_per_bind_group < 2
        {
            return None;
        }
        let buffer = |label, usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: Self::BYTES,
                usage,
                mapped_at_creation: false,
            })
        };
        Some(Self {
            queries: device.create_query_set(&wgpu::QuerySetDescriptor {
                label: Some("frame stage timestamps"),
                ty: wgpu::QueryType::Timestamp,
                count: Self::COUNT,
            }),
            resolve: buffer(
                "timestamp resolve",
                wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
            ),
            readback: buffer(
                "timestamp readback",
                wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            ),
            pending: None,
            stages: Default::default(),
            overflow: Default::default(),
            work_done: None,
        })
    }

    fn indices(&self, stage: usize) -> Option<(u32, u32)> {
        if self.pending.is_some() || self.work_done.is_some() {
            return None;
        }
        let mut stages = self.stages.borrow_mut();
        let start = stages.len() as u32 * 2;
        if start == Self::COUNT {
            self.overflow.set(true);
            return None;
        }
        stages.push(stage);
        Some((start, start + 1))
    }

    pub fn compute(&self, stage: usize) -> Option<wgpu::ComputePassTimestampWrites<'_>> {
        let (start, end) = self.indices(stage)?;
        Some(wgpu::ComputePassTimestampWrites {
            query_set: &self.queries,
            beginning_of_pass_write_index: Some(start),
            end_of_pass_write_index: Some(end),
        })
    }

    pub fn render(&self) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        let (start, end) = self.indices(1)?;
        Some(wgpu::RenderPassTimestampWrites {
            query_set: &self.queries,
            beginning_of_pass_write_index: Some(start),
            end_of_pass_write_index: Some(end),
        })
    }

    pub fn submitted(&mut self, queue: &wgpu::Queue) -> bool {
        if self.pending.is_some() || self.work_done.is_some() {
            return false;
        }
        if self.overflow.replace(false) {
            self.stages.get_mut().clear();
            return false;
        }
        if !self.stages.get_mut().is_empty() {
            let (send, receive) = mpsc::channel();
            queue.on_submitted_work_done(move || {
                let _ = send.send(());
            });
            self.work_done = Some(receive);
            return true;
        }
        false
    }

    fn resolve(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        let count = self.stages.get_mut().len() as u32 * 2;
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.resolve_query_set(&self.queries, 0..count, &self.resolve, 0);
        encoder.copy_buffer_to_buffer(&self.resolve, 0, &self.readback, 0, u64::from(count) * 8);
        queue.submit([encoder.finish()]);
        let (send, receive) = mpsc::channel();
        self.readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = send.send(result);
            });
        self.pending = Some(receive);
    }

    pub fn take(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) -> Option<GpuFrameTiming> {
        if let Some(done) = &self.work_done {
            let _ = device.poll(wgpu::PollType::Poll);
            match done.try_recv() {
                Ok(()) => {
                    self.work_done = None;
                    self.resolve(device, queue);
                }
                Err(mpsc::TryRecvError::Empty) => return None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.work_done = None;
                    self.stages.get_mut().clear();
                    return None;
                }
            }
        }
        let pending = self.pending.as_ref()?;
        let _ = device.poll(wgpu::PollType::Poll);
        let result = match pending.try_recv() {
            Err(mpsc::TryRecvError::Empty) => return None,
            result => result.ok().and_then(Result::ok),
        };
        self.pending = None;
        if result.is_none() {
            self.stages.get_mut().clear();
            return None;
        }
        let mapped = self.readback.slice(..).get_mapped_range();
        let ticks: &[u64] = bytemuck::cast_slice(&mapped);
        let period = f64::from(queue.get_timestamp_period());
        let mut durations = [0.; 3];
        let mut valid = period.is_finite() && period > 0.;
        for (i, stage) in self.stages.get_mut().drain(..).enumerate() {
            let start = ticks[i * 2];
            let end = ticks[i * 2 + 1];
            if start == 0 || end == u64::MAX || end < start {
                valid = false;
            } else {
                durations[stage] += (end - start) as f64 * period;
            }
        }
        let [culling_ns, drawing_ns, hiz_build_ns] = durations;
        let timing = GpuFrameTiming {
            culling_ns,
            drawing_ns,
            hiz_build_ns,
        };
        drop(mapped);
        self.readback.unmap();
        valid.then_some(timing)
    }
}
