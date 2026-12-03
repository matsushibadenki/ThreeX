use half::f16;
use image::{DynamicImage, ImageDecoder, Rgb32FImage, codecs::hdr::HdrDecoder};
use std::{
    f32::consts::{PI, TAU},
    io::Cursor,
};
use threex_renderer::textured_scene::PbrEnvironment;

const MAX_INPUT_BYTES: usize = 32 << 20;
const MAX_PANORAMA_PIXELS: u64 = 4096 * 2048;
const MAX_ENVIRONMENT_EDGE: u32 = 256;
const MAX_SAMPLE_WORK: u64 = 96 << 20;

#[derive(Debug)]
pub enum HdrEnvironmentError {
    Decode(image::ImageError),
    InvalidInput,
    Limit,
}

#[derive(Clone, Copy, Debug)]
pub struct HdrEnvironmentOptions {
    pub diffuse_size: u32,
    pub specular_size: u32,
    pub brdf_size: u32,
    pub samples: u32,
    pub intensity: f32,
}

impl Default for HdrEnvironmentOptions {
    fn default() -> Self {
        Self {
            diffuse_size: 32,
            specular_size: 128,
            brdf_size: 128,
            samples: 128,
            intensity: 1.,
        }
    }
}

/// Generate the split-sum lighting inputs from a linear Radiance RGBE panorama.
/// The panorama's center faces +X, its right quarter faces +Z, and its top faces +Y.
pub fn generate_hdr_environment(
    bytes: &[u8],
    options: HdrEnvironmentOptions,
) -> Result<PbrEnvironment, HdrEnvironmentError> {
    use HdrEnvironmentError::{Decode, InvalidInput, Limit};
    let HdrEnvironmentOptions {
        diffuse_size,
        specular_size,
        brdf_size,
        samples,
        intensity,
    } = options;
    let dimensions = [diffuse_size, specular_size, brdf_size];
    if dimensions.contains(&0) || samples == 0 || !intensity.is_finite() || intensity < 0. {
        return Err(InvalidInput);
    }
    if bytes.len() > MAX_INPUT_BYTES
        || dimensions.iter().any(|size| *size > MAX_ENVIRONMENT_EDGE)
        || samples > 1024
    {
        return Err(Limit);
    }
    let levels = 1 + specular_size.ilog2();
    let area = |edge: u32| u64::from(edge) * u64::from(edge);
    let specular_texels = (0..levels)
        .map(|level| area(specular_size >> level))
        .sum::<u64>()
        * 6;
    let work = (area(diffuse_size) * 6 + specular_texels + area(brdf_size)) * u64::from(samples);
    if work > MAX_SAMPLE_WORK {
        return Err(Limit);
    }

    let decoder = HdrDecoder::new(Cursor::new(bytes)).map_err(Decode)?;
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 {
        return Err(InvalidInput);
    }
    if width > 8192 || height > 4096 || u64::from(width) * u64::from(height) > MAX_PANORAMA_PIXELS {
        return Err(Limit);
    }
    let source = DynamicImage::from_decoder(decoder)
        .map_err(Decode)?
        .into_rgb32f();
    if source.as_raw().iter().any(|v| !v.is_finite() || *v < 0.) {
        return Err(InvalidInput);
    }

    let points: Vec<_> = (0..samples)
        .map(|i| {
            let u = (i as f32 + 0.5) / samples as f32;
            let v = (i.reverse_bits() as f64 / 4294967296.0) as f32;
            let (sin, cos) = (TAU * u).sin_cos();
            (v, sin, cos)
        })
        .collect();
    let diffuse_directions: Vec<_> = points
        .iter()
        .map(|&(v, sin, cos)| [v.sqrt() * cos, v.sqrt() * sin, (1. - v).sqrt()])
        .collect();
    let diffuse = cube(diffuse_size, |normal| {
        let basis = Basis::new(normal);
        let mut sum = [0.; 3];
        for direction in &diffuse_directions {
            add_weighted(&mut sum, panorama(&source, basis.transform(*direction)), 1.);
        }
        sum.map(|value| (value / f64::from(samples)) as f32)
    });
    let specular = (0..levels)
        .map(|level| {
            let edge = specular_size >> level;
            if level == 0 {
                return cube(edge, |direction| panorama(&source, direction));
            }
            let roughness = level as f32 / (levels - 1) as f32;
            let half_vectors = ggx_directions(&points, roughness);
            cube(edge, |normal| {
                let basis = Basis::new(normal);
                let mut sum = [0.; 3];
                let mut weight = 0.;
                for half in &half_vectors {
                    let incident = reflect(normal, basis.transform(*half));
                    let nl = dot(normal, incident).max(0.);
                    if nl > 0. {
                        add_weighted(&mut sum, panorama(&source, incident), nl);
                        weight += f64::from(nl);
                    }
                }
                if weight > 0. {
                    sum.map(|value| (value / weight) as f32)
                } else {
                    panorama(&source, normal)
                }
            })
        })
        .collect();

    let mut brdf = Vec::with_capacity((brdf_size * brdf_size * 8) as usize);
    for y in 0..brdf_size {
        let roughness = (y as f32 + 0.5) / brdf_size as f32;
        let alpha2 = roughness.powi(4);
        let half_vectors = ggx_directions(&points, roughness);
        for x in 0..brdf_size {
            let nv = (x as f32 + 0.5) / brdf_size as f32;
            let view = [(1. - nv * nv).sqrt(), 0., nv];
            let mut scale = 0.;
            let mut bias = 0.;
            for &half in &half_vectors {
                let vh = dot(view, half).clamp(0., 1.);
                let nl = reflect(view, half)[2];
                if vh > 0. && nl > 0. {
                    let visibility = 0.5
                        / (nl * (nv * nv * (1. - alpha2) + alpha2).sqrt()
                            + nv * (nl * nl * (1. - alpha2) + alpha2).sqrt())
                        .max(1e-6);
                    let weight = 4. * visibility * nl * vh / half[2].max(1e-6);
                    let fresnel = (1. - vh).powi(5);
                    scale += f64::from((1. - fresnel) * weight);
                    bias += f64::from(fresnel * weight);
                }
            }
            write_pixel(
                &mut brdf,
                [
                    (scale / f64::from(samples)) as f32,
                    (bias / f64::from(samples)) as f32,
                    0.,
                ],
            );
        }
    }
    Ok(PbrEnvironment {
        diffuse_size,
        diffuse,
        specular_size,
        specular,
        brdf_size: [brdf_size; 2],
        brdf,
        intensity,
    })
}

fn cube(size: u32, mut filter: impl FnMut([f32; 3]) -> [f32; 3]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity((size * size * 6 * 8) as usize);
    for face in 0..6 {
        for y in 0..size {
            let t = (2. * (y as f32 + 0.5) / size as f32) - 1.;
            for x in 0..size {
                let s = (2. * (x as f32 + 0.5) / size as f32) - 1.;
                let direction = match face {
                    0 => [1., -t, -s],
                    1 => [-1., -t, s],
                    2 => [s, 1., t],
                    3 => [s, -1., -t],
                    4 => [s, -t, 1.],
                    _ => [-s, -t, -1.],
                };
                write_pixel(&mut bytes, filter(normalize(direction)));
            }
        }
    }
    bytes
}

fn panorama(image: &Rgb32FImage, [x, y, z]: [f32; 3]) -> [f32; 3] {
    let (width, height) = image.dimensions();
    let u = (z.atan2(x) / TAU + 0.5) * width as f32 - 0.5;
    let v = (y.clamp(-1., 1.).acos() / PI * height as f32 - 0.5).clamp(0., (height - 1) as f32);
    let x0 = (u.floor() as i32).rem_euclid(width as i32) as u32;
    let x1 = (x0 + 1) % width;
    let y0 = v.floor() as u32;
    let y1 = (y0 + 1).min(height - 1);
    let tx = u - u.floor();
    let ty = v - v.floor();
    let a = image.get_pixel(x0, y0).0;
    let b = image.get_pixel(x1, y0).0;
    let c = image.get_pixel(x0, y1).0;
    let d = image.get_pixel(x1, y1).0;
    std::array::from_fn(|i| {
        let top = a[i] * (1. - tx) + b[i] * tx;
        let bottom = c[i] * (1. - tx) + d[i] * tx;
        top * (1. - ty) + bottom * ty
    })
}

fn write_pixel(bytes: &mut Vec<u8>, [r, g, b]: [f32; 3]) {
    for channel in [r, g, b, 1.] {
        bytes.extend_from_slice(&f16::from_f32(channel.min(65504.)).to_bits().to_le_bytes());
    }
}

fn add_weighted(sum: &mut [f64; 3], rgb: [f32; 3], weight: f32) {
    for (sum, value) in sum.iter_mut().zip(rgb) {
        *sum += f64::from(value) * f64::from(weight);
    }
}

fn ggx_directions(points: &[(f32, f32, f32)], roughness: f32) -> Vec<[f32; 3]> {
    let alpha2 = roughness.powi(4);
    points
        .iter()
        .map(|&(v, sin, cos)| {
            let z = ((1. - v) / (1. + (alpha2 - 1.) * v)).sqrt();
            let radial = (1. - z * z).max(0.).sqrt();
            [radial * cos, radial * sin, z]
        })
        .collect()
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a.into_iter().zip(b).map(|(a, b)| a * b).sum()
}

fn normalize(v: [f32; 3]) -> [f32; 3] {
    let length = dot(v, v).sqrt();
    v.map(|component| component / length)
}

fn cross([ax, ay, az]: [f32; 3], [bx, by, bz]: [f32; 3]) -> [f32; 3] {
    [ay * bz - az * by, az * bx - ax * bz, ax * by - ay * bx]
}

fn reflect(view: [f32; 3], half: [f32; 3]) -> [f32; 3] {
    let scale = 2. * dot(view, half);
    std::array::from_fn(|i| scale * half[i] - view[i])
}

struct Basis {
    tangent: [f32; 3],
    bitangent: [f32; 3],
    normal: [f32; 3],
}

impl Basis {
    fn new(normal: [f32; 3]) -> Self {
        let up = if normal[2].abs() < 0.999 {
            [0., 0., 1.]
        } else {
            [0., 1., 0.]
        };
        let tangent = normalize(cross(up, normal));
        Self {
            tangent,
            bitangent: cross(normal, tangent),
            normal,
        }
    }

    fn transform(&self, [x, y, z]: [f32; 3]) -> [f32; 3] {
        std::array::from_fn(|i| x * self.tangent[i] + y * self.bitangent[i] + z * self.normal[i])
    }
}
