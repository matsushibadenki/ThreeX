use threex_core::texture_mips::MipError;

const MAX_EDGE: u32 = 256;
const TEXEL_BYTES: u32 = 8;

/// Precomputed linear RGBA16Float environment maps, in little-endian byte order.
/// Cube faces are packed +X, -X, +Y, -Y, +Z, -Z in each level.
pub struct PbrEnvironment {
    /// Cosine-convolved diffuse cube, with the Lambertian normalization baked in.
    pub diffuse_size: u32,
    pub diffuse: Vec<u8>,
    /// GGX-prefiltered specular cube. Levels are ordered smooth to rough.
    pub specular_size: u32,
    pub specular: Vec<Vec<u8>>,
    /// Split-sum BRDF integration, with scale and bias in R and G.
    /// X addresses N dot V and Y addresses perceptual roughness.
    pub brdf_size: [u32; 2],
    pub brdf: Vec<u8>,
    pub intensity: f32,
}

pub(super) struct Environment {
    pub diffuse: wgpu::TextureView,
    pub specular: wgpu::TextureView,
    pub brdf: wgpu::TextureView,
    pub parameters: [f32; 4],
}

impl Environment {
    pub fn fallback(device: &wgpu::Device) -> Self {
        let cube = texture(device, [1, 1], 6, 1);
        Self {
            diffuse: cube_view(&cube),
            specular: cube_view(&cube),
            brdf: texture(device, [1, 1], 1, 1).create_view(&Default::default()),
            parameters: [0.; 4],
        }
    }

    pub fn upload(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        input: &PbrEnvironment,
    ) -> Result<Self, MipError> {
        let limit = MAX_EDGE.min(device.limits().max_texture_dimension_2d);
        let dimensions = [
            input.diffuse_size,
            input.specular_size,
            input.brdf_size[0],
            input.brdf_size[1],
        ];
        if dimensions.iter().any(|size| *size == 0 || *size > limit)
            || device.limits().max_texture_array_layers < 6
        {
            return Err(MipError::Budget);
        }
        if input.specular.is_empty()
            || input.specular.len() > (1 + input.specular_size.ilog2()) as usize
            || !input.intensity.is_finite()
            || input.intensity < 0.
        {
            return Err(MipError::Layout);
        }
        let diffuse_size = [input.diffuse_size; 2];
        let specular_size = [input.specular_size; 2];
        validate(&input.diffuse, diffuse_size, 6)?;
        validate(&input.brdf, input.brdf_size, 1)?;
        for (level, bytes) in input.specular.iter().enumerate() {
            validate(bytes, specular_size.map(|size| (size >> level).max(1)), 6)?;
        }

        let diffuse = texture(device, diffuse_size, 6, 1);
        upload(queue, &diffuse, 0, diffuse_size, 6, &input.diffuse);
        let levels = input.specular.len() as u32;
        let specular = texture(device, specular_size, 6, levels);
        for (level, bytes) in input.specular.iter().enumerate() {
            upload(
                queue,
                &specular,
                level as u32,
                specular_size.map(|size| (size >> level).max(1)),
                6,
                bytes,
            );
        }
        let brdf = texture(device, input.brdf_size, 1, 1);
        upload(queue, &brdf, 0, input.brdf_size, 1, &input.brdf);
        Ok(Self {
            diffuse: cube_view(&diffuse),
            specular: cube_view(&specular),
            brdf: brdf.create_view(&Default::default()),
            parameters: [input.intensity, (levels - 1) as f32, 1., 0.],
        })
    }
}

fn validate(bytes: &[u8], [width, height]: [u32; 2], layers: u32) -> Result<(), MipError> {
    if bytes.len() != (width * height * layers * TEXEL_BYTES) as usize
        || bytes
            .chunks_exact(2)
            .any(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]) & 0x7c00 == 0x7c00)
    {
        return Err(MipError::Layout);
    }
    Ok(())
}

fn texture(
    device: &wgpu::Device,
    [width, height]: [u32; 2],
    layers: u32,
    levels: u32,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("PBR environment"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: layers,
        },
        mip_level_count: levels,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba16Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

fn cube_view(texture: &wgpu::Texture) -> wgpu::TextureView {
    texture.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::Cube),
        ..Default::default()
    })
}

fn upload(
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    mip_level: u32,
    [width, height]: [u32; 2],
    layers: u32,
    data: &[u8],
) {
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            mip_level,
            ..texture.as_image_copy()
        },
        data,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width * TEXEL_BYTES),
            rows_per_image: Some(height),
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: layers,
        },
    );
}
