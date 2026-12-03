@group(0) @binding(0) var<storage, read> geometry: array<vec4<u32>>;
@group(0) @binding(1) var<storage, read> pose: array<vec4<u32>>;
@group(0) @binding(2) var<storage, read_write> vertices: array<f32>;

fn transform(base: u32, p: vec3<f32>) -> vec3<f32> {
    let matrix = mat4x4(
        bitcast<vec4<f32>>(pose[base]), bitcast<vec4<f32>>(pose[base + 1u]),
        bitcast<vec4<f32>>(pose[base + 2u]), bitcast<vec4<f32>>(pose[base + 3u]),
    );
    return (matrix * vec4(p, 1.0)).xyz;
}

@compute @workgroup_size(64)
fn deform(@builtin(global_invocation_id) invocation: vec3<u32>) {
    let vertex = invocation.x;
    let count = pose[0].x;
    let targets = pose[0].y;
    if vertex >= count {
        return;
    }
    let base = geometry[vertex];
    var position = bitcast<vec3<f32>>(base.xyz);
    for (var morph = 0u; morph < targets; morph++) {
        let delta = geometry[(morph + 1u) * count + vertex];
        position = fma(bitcast<vec3<f32>>(delta.xyz), vec3(bitcast<f32>(pose[morph + 1u].x)), position);
    }
    let matrix_base = targets + 1u;
    if pose[0].z == 0u {
        position = transform(matrix_base, position);
    } else {
        var end = arrayLength(&geometry);
        if vertex + 1u < count {
            end = geometry[vertex + 1u].w;
        }
        var blend = vec3(0.0);
        var total = 0.0;
        for (var i = base.w; i < end; i++) {
            let influence = geometry[i];
            let weight = bitcast<f32>(influence.y);
            blend += transform(matrix_base + 4u * influence.x, position) * weight;
            total += weight;
        }
        position = blend / total;
    }
    let offset = vertex * 5u;
    vertices[offset] = position.x;
    vertices[offset + 1u] = position.y;
    vertices[offset + 2u] = position.z;
}
