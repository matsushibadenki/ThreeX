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
