@group(0) @binding(0) var accumulation: texture_2d<f32>;
@group(0) @binding(1) var revealage: texture_2d<f32>;

@vertex fn vs(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let xy = array(vec2(-1., -1.), vec2(3., -1.), vec2(-1., 3.))[index];
    return vec4(xy, 0., 1.);
}

@fragment fn fs(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(position.xy);
    let accumulated = textureLoad(accumulation, pixel, 0);
    let opacity = 1.0 - textureLoad(revealage, pixel, 0).r;
    return vec4(accumulated.rgb / max(accumulated.a, 1e-7), opacity);
}
