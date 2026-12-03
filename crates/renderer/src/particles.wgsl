struct Emitter {
    origin_lifetime: vec4<f32>,
    color_phase: vec4<f32>,
    radius_ndc: vec4<f32>,
}
@group(0) @binding(0) var<uniform> vp: mat4x4<f32>;
@group(0) @binding(1) var<uniform> emitter: Emitter;

struct Vertex {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) radiance: vec3<f32>,
}

fn random(seed: u32) -> f32 {
    let bits = seed * 747796405u + 2891336453u;
    let mixed = ((bits >> ((bits >> 28u) + 4u)) ^ bits) * 277803737u;
    return f32(((mixed >> 22u) ^ mixed) >> 8u) / 16777216.0;
}

@vertex fn vs(@builtin(vertex_index) corner: u32, @builtin(instance_index) id: u32) -> Vertex {
    let seed = id * 4u;
    let age = fract(emitter.color_phase.w + random(seed));
    let t = age * emitter.origin_lifetime.w;
    let angle = random(seed + 1u) * 6.2831853;
    let spread = sqrt(random(seed + 2u));
    let velocity = vec3(cos(angle) * spread, 1.0 + random(seed + 3u), sin(angle) * spread);
    let world = emitter.origin_lifetime.xyz + t * velocity + vec3(0.0, -0.75 * t * t, 0.0);
    let center = vp * vec4(world, 1.0);
    let uv = array(vec2(-1., -1.), vec2(1., -1.), vec2(-1., 1.),
                   vec2(-1., 1.), vec2(1., -1.), vec2(1., 1.))[corner];
    let position = vec4(center.xy + uv * emitter.radius_ndc.xy * center.w, center.zw);
    return Vertex(position, uv, emitter.color_phase.rgb * (1. - age) * smoothstep(0., 0.05, age));
}

@fragment fn fs(vertex: Vertex) -> @location(0) vec4<f32> {
    let falloff = max(0.0, 1.0 - dot(vertex.uv, vertex.uv));
    return vec4(vertex.radiance * falloff * falloff, 0.0);
}
