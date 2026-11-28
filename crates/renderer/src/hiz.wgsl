@group(0) @binding(0) var depth: texture_depth_2d;
@group(0) @binding(1) var previous: texture_2d<f32>;
@group(0) @binding(2) var output: texture_storage_2d<r32float, write>;

@compute @workgroup_size(8, 8)
fn seed(@builtin(global_invocation_id) id: vec3<u32>) {
    if any(id.xy >= textureDimensions(output)) { return; }
    var value = 1.0;
    if all(id.xy < textureDimensions(depth)) {
        value = textureLoad(depth, vec2<i32>(id.xy), 0);
    }
    textureStore(output, vec2<i32>(id.xy), vec4<f32>(value));
}

@compute @workgroup_size(8, 8)
fn reduce(@builtin(global_invocation_id) id: vec3<u32>) {
    if any(id.xy >= textureDimensions(output)) { return; }
    let edge = vec2<i32>(textureDimensions(previous)) - 1;
    let start = vec2<i32>(id.xy * 2u);
    var farthest = 0.0;
    for (var y = 0; y < 2; y++) {
        for (var x = 0; x < 2; x++) {
            farthest = max(farthest, textureLoad(previous, min(start + vec2<i32>(x,y), edge), 0).x);
        }
    }
    textureStore(output, vec2<i32>(id.xy), vec4<f32>(farthest));
}
