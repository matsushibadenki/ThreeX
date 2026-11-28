@group(0) @binding(0) var image: texture_2d<f32>;

struct Output {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex fn vs(@builtin(vertex_index) index: u32) -> Output {
    let xy = array(vec2(-1., -1.), vec2(3., -1.), vec2(-1., 3.))[index];
    return Output(vec4(xy, 0., 1.), xy * vec2(0.5, -0.5) + vec2(0.5));
}

@fragment fn fs(input: Output) -> @location(0) vec4<f32> {
    let size = textureDimensions(image);
    let last = vec2<i32>(size) - vec2(1);
    let p = input.uv * vec2<f32>(size) - vec2(0.5);
    let lo = vec2<i32>(floor(p));
    let a = textureLoad(image, clamp(lo, vec2(0), last), 0);
    let b = textureLoad(image, clamp(lo + vec2(1, 0), vec2(0), last), 0);
    let c = textureLoad(image, clamp(lo + vec2(0, 1), vec2(0), last), 0);
    let d = textureLoad(image, clamp(lo + vec2(1, 1), vec2(0), last), 0);
    let t = fract(p);
    return mix(mix(a, b, t.x), mix(c, d, t.x), t.y);
}

@group(0) @binding(1) var linear_filter: sampler;

@fragment fn fs_filtered(input: Output) -> @location(0) vec4<f32> {
    return textureSample(image, linear_filter, input.uv);
}
