//! Separate allocations let the coarse mip become resident before finer pages.
use threex_core::texture_mips::{MipError, MipLayout};

pub struct TextureMips {
    layout: MipLayout,
    budget: u64,
    resident: u64,
    textures: Vec<Option<wgpu::TextureView>>,
}

impl TextureMips {
    pub fn new(layout: MipLayout, budget: u64) -> Self {
        let textures = vec![None; layout.count()];
        Self {
            layout,
            budget,
            resident: 0,
            textures,
        }
    }

    pub fn resident_bytes(&self) -> u64 {
        self.resident
    }

    pub fn upload(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        level: usize,
        bytes: &[u8],
    ) -> Result<(), MipError> {
        let [width, height] = self.layout.size(level).ok_or(MipError::Layout)?;
        let base = self.textures.len() - 1;
        if level != base && self.textures[base].is_none() {
            return Err(MipError::MissingBase);
        }
        let length = self.layout.bytes(level).unwrap();
        // Immutable pages are reused. A corrupt retry never removes the existing texture.
        if self.textures[level].is_some() {
            return self.layout.validate(level, bytes);
        }
        if length > self.budget.saturating_sub(self.resident)
            || width.max(height) > device.limits().max_texture_dimension_2d
        {
            return Err(MipError::Budget);
        }
        self.layout.validate(level, bytes)?;
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("streamed RGBA8 mip"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            texture.as_image_copy(),
            bytes,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
            size,
        );
        self.textures[level] = Some(texture.create_view(&Default::default()));
        self.resident += length;
        Ok(())
    }

    /// Select the requested level or the closest resident coarser level.
    pub fn select(&self, requested: usize) -> Option<(usize, &wgpu::TextureView)> {
        self.textures
            .iter()
            .enumerate()
            .skip(requested.min(self.textures.len() - 1))
            .find_map(|(level, view)| view.as_ref().map(|view| (level, view)))
    }

    /// Returns a fine page's logical budget. The coarse fallback remains pinned.
    pub fn evict_detail(&mut self, level: usize) -> bool {
        if level >= self.textures.len() - 1 || self.textures[level].take().is_none() {
            return false;
        }
        self.resident -= self.layout.bytes(level).unwrap();
        true
    }
}
