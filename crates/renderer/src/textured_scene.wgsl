@group(0) @binding(0) var<uniform> vp: mat4x4<f32>;
@group(1) @binding(0) var color_map: texture_2d<f32>;
@group(1) @binding(1) var color_sampler: sampler;

struct Vertex {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex fn vs(@location(0) p: vec3<f32>, @location(1) uv: vec2<f32>) -> Vertex {
    return Vertex(vp * vec4<f32>(p, 1.0), uv);
}

@fragment fn fs(vertex: Vertex) -> @location(0) vec4<f32> {
    return vec4<f32>(textureSample(color_map, color_sampler, vertex.uv).rgb, 1.0);
}

@group(2) @binding(0) var metallic_roughness_map: texture_2d<f32>;
struct MaterialParameters {
    pbr: vec4<f32>,
    alpha: vec4<f32>,
}
@group(3) @binding(0) var<uniform> material: MaterialParameters;
struct ViewLighting {
    eye: vec4<f32>,
    environment: vec4<f32>,
}
@group(3) @binding(1) var<uniform> lighting: ViewLighting;
@group(3) @binding(2) var normal_map: texture_2d<f32>;
@group(3) @binding(3) var diffuse_environment: texture_cube<f32>;
@group(3) @binding(4) var specular_environment: texture_cube<f32>;
@group(3) @binding(5) var brdf_integration: texture_2d<f32>;
@group(3) @binding(6) var environment_sampler: sampler;

struct PbrVertex {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) world: vec3<f32>,
    @location(2) material_uv: vec4<f32>,
}

@vertex fn vs_pbr(
    @location(0) p: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) material_uv: vec4<f32>,
    @location(3) x: vec4<f32>,
    @location(4) y: vec4<f32>,
    @location(5) z: vec4<f32>,
    @location(6) translation: vec4<f32>,
) -> PbrVertex {
    let world = mat4x4<f32>(x, y, z, translation) * vec4<f32>(p, 1.0);
    return PbrVertex(vp * world, uv, world.xyz, material_uv);
}

fn unit_or_zero(v: vec3<f32>) -> vec3<f32> {
    return v * inverseSqrt(max(dot(v, v), 1e-12));
}

fn shade_pbr(vertex: PbrVertex) -> vec4<f32> {
    let color = textureSample(color_map, color_sampler, vertex.uv);
    let base = color.rgb;
    let pbr = material.pbr;
    let channels = textureSample(metallic_roughness_map, color_sampler, vertex.material_uv.xy);
    let flags = u32(pbr.z);
    let has_mr = f32(flags & 1u);
    let metallic = pbr.x * mix(1.0, channels.b, has_mr);
    let roughness = clamp(pbr.y * mix(1.0, channels.g, has_mr), 0.045, 1.0);
    let v = unit_or_zero(lighting.eye.xyz - vertex.world * lighting.eye.w);
    let dx = dpdx(vertex.world);
    let dy = dpdy(vertex.world);
    let face = unit_or_zero(cross(dx, dy));
    let geometric_normal = select(-face, face, dot(face, v) >= 0.0);
    let uv_dx = dpdx(vertex.material_uv.zw);
    let uv_dy = dpdy(vertex.material_uv.zw);
    let determinant = uv_dx.x * uv_dy.y - uv_dx.y * uv_dy.x;
    let sampled = textureSample(normal_map, color_sampler, vertex.material_uv.zw).xyz * 2.0 - 1.0;
    var n = geometric_normal;
    let uv_product = length(uv_dx) * length(uv_dy);
    if (flags & 2u) != 0u && uv_product > 0.0 && abs(determinant) > uv_product * 1e-5 {
        let t = unit_or_zero((dx * uv_dy.y - dy * uv_dx.y) / determinant);
        let raw_b = (dy * uv_dx.x - dx * uv_dy.x) / determinant;
        let cross_b = cross(geometric_normal, t);
        let b = cross_b * select(-1.0, 1.0, dot(cross_b, raw_b) >= 0.0);
        let mapped = t * (sampled.x * pbr.w) + b * (sampled.y * pbr.w) + geometric_normal * sampled.z;
        if dot(mapped, mapped) > 1e-12 {
            n = unit_or_zero(mapped);
        }
    }
    let l = normalize(vec3<f32>(0.45, 0.8, 0.55));
    let h = unit_or_zero(l + v);
    let nv = max(dot(n, v), 0.0);
    let nl = max(dot(n, l), 0.0);
    let nh = max(dot(n, h), 0.0);
    let vh = clamp(dot(v, h), 0.0, 1.0);
    let a2 = pow(roughness, 4.0);
    let denom = nh * nh * (a2 - 1.0) + 1.0;
    let distribution = a2 / max(3.14159265 * denom * denom, 1e-8);
    let visibility = 0.5 / max(
        nl * sqrt(nv * nv * (1.0 - a2) + a2) +
        nv * sqrt(nl * nl * (1.0 - a2) + a2), 1e-6);
    let f0 = mix(vec3<f32>(0.04), base, metallic);
    let fresnel = f0 + (vec3<f32>(1.0) - f0) * pow(1.0 - vh, 5.0);
    let diffuse = (vec3<f32>(1.0) - fresnel) * (1.0 - metallic) * base / 3.14159265;
    var indirect = base * 0.15;
    if lighting.environment.z > 0.0 {
        let direction = reflect(-v, n);
        let irradiance = textureSampleLevel(diffuse_environment, environment_sampler, n, 0.0).rgb;
        let radiance = textureSampleLevel(
            specular_environment, environment_sampler, direction, roughness * lighting.environment.y
        ).rgb;
        let brdf = textureSampleLevel(
            brdf_integration, environment_sampler, vec2<f32>(nv, roughness), 0.0
        ).rg;
        let specular_weight = clamp(f0 * brdf.x + vec3<f32>(brdf.y), vec3<f32>(0.0), vec3<f32>(1.0));
        let diffuse_weight = (vec3<f32>(1.0) - specular_weight) * (1.0 - metallic);
        indirect = (irradiance * diffuse_weight * base + radiance * specular_weight) * lighting.environment.x;
    }
    let opacity = color.a * material.alpha.y;
    if material.alpha.x == 1.0 && opacity < material.alpha.z {
        discard;
    }
    return vec4<f32>(
        (diffuse + distribution * visibility * fresnel) * nl * 2.0 + indirect,
        select(1.0, opacity, material.alpha.x == 2.0),
    );
}

@fragment fn fs_pbr(vertex: PbrVertex) -> @location(0) vec4<f32> {
    return shade_pbr(vertex);
}

struct Transparency {
    @location(0) accumulated: vec4<f32>,
    @location(1) coverage: f32,
}

@fragment fn fs_transparent(vertex: PbrVertex) -> Transparency {
    let color = shade_pbr(vertex);
    let opacity = clamp(color.a, 0.0, 1.0);
    let proximity = 1.0 - 0.9 * clamp(vertex.position.z, 0.0, 1.0);
    let weight = 0.01 + proximity * proximity * proximity;
    return Transparency(vec4(color.rgb, 1.0) * (opacity * weight), opacity);
}
