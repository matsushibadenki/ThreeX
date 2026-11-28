struct Instance {
    model: mat4x4<f32>,
    color: vec4<f32>,
}
struct Job {
    first: u32,
    count: u32,
    indices: u32,
    destination: u32,
}
struct Indirect {
    indices: u32,
    instances: u32,
    first_index: u32,
    base_vertex: i32,
    first_instance: u32,
}
@group(0) @binding(0) var<uniform> vp: mat4x4<f32>;
@group(0) @binding(1) var<storage, read> instances: array<Instance>;
@group(0) @binding(2) var<storage, read> jobs: array<Job>;
@group(0) @binding(3) var<storage, read_write> args: array<Indirect>;
@group(0) @binding(4) var<storage, read_write> visible: array<Instance>;

fn outside(model: mat4x4<f32>) -> bool {
    // Every built-in primitive fits this unit box, including custom subdivisions.
    var mask = 63u;
    for (var i = 0u; i < 8u; i++) {
        let p = vec4<f32>(
            select(-1.0, 1.0, (i & 1u) != 0u),
            select(-1.0, 1.0, (i & 2u) != 0u),
            select(-1.0, 1.0, (i & 4u) != 0u), 1.0);
        let c = vp * (model * p);
        let magnitude = dot(abs(vp[0]) + abs(vp[1]) + abs(vp[2]) + abs(vp[3]), vec4<f32>(1.0))
            * dot(abs(model[0]) + abs(model[1]) + abs(model[2]) + abs(model[3]), vec4<f32>(1.0));
        let margin = max(1.0, magnitude) * 0.00001;
        if !(all(abs(c) <= vec4<f32>(3.402823e38)) && margin <= 3.402823e38) {
            return false;
        }
        var planes = 0u;
        if c.x < -c.w - margin { planes |= 1u; }
        if c.x >  c.w + margin { planes |= 2u; }
        if c.y < -c.w - margin { planes |= 4u; }
        if c.y >  c.w + margin { planes |= 8u; }
        if c.z < -margin       { planes |= 16u; }
        if c.z > c.w + margin  { planes |= 32u; }
        mask &= planes;
    }
    return mask != 0u;
}

@compute @workgroup_size(64)
fn cull(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= arrayLength(&jobs) { return; }
    let job = jobs[id.x];
    var count = 0u;
    for (var i = 0u; i < job.count; i++) {
        let instance = instances[job.first + i];
        if !outside(instance.model) {
            visible[job.destination + count] = instance;
            count += 1u;
        }
    }
    args[id.x] = Indirect(job.indices, count, 0u, 0, job.destination);
}

@group(0) @binding(5) var depth_pyramid: texture_2d<f32>;
@group(0) @binding(6) var<uniform> viewport: vec4<u32>;

fn occluded(model: mat4x4<f32>, low_bound: vec3<f32>, high_bound: vec3<f32>) -> bool {
    let magnitude = dot(abs(vp[0]) + abs(vp[1]) + abs(vp[2]) + abs(vp[3]), vec4<f32>(1.0))
        * dot(abs(model[0]) + abs(model[1]) + abs(model[2]) + abs(model[3]), vec4<f32>(1.0));
    let extent = max(abs(low_bound), abs(high_bound));
    let margin = max(1.0, magnitude * max(1.0, max(extent.x, max(extent.y, extent.z)))) * 0.00001;
    var low = vec2<f32>(1.0);
    var high = vec2<f32>(0.0);
    var nearest = 1.0;
    for (var i = 0u; i < 8u; i++) {
        let p = vec4<f32>(
            select(low_bound.x, high_bound.x, (i & 1u) != 0u),
            select(low_bound.y, high_bound.y, (i & 2u) != 0u),
            select(low_bound.z, high_bound.z, (i & 4u) != 0u), 1.0);
        let c = vp * (model * p);
        if !(all(abs(c) <= vec4<f32>(3.402823e38)) && c.w > margin && c.z > margin) {
            return false;
        }
        let ndc = c.xyz / c.w;
        let guard = margin * (1.0 + abs(ndc)) / (c.w - margin);
        let uv = ndc.xy * vec2<f32>(0.5, -0.5) + 0.5;
        low = min(low, uv - guard.xy * 0.5);
        high = max(high, uv + guard.xy * 0.5);
        nearest = min(nearest, ndc.z - guard.z);
    }
    if !(all(low >= vec2<f32>(0.0)) && all(high <= vec2<f32>(1.0)) && nearest > 0.0) {
        return false;
    }
    let size = vec2<f32>(viewport.xy);
    let first = vec2<u32>(max(vec2<f32>(0.0), floor(low * size) - 1.0));
    let last = vec2<u32>(min(size - 1.0, ceil(high * size) + 1.0));
    let span = max(last.x - first.x, last.y - first.y) + 1u;
    let level = min(32u - countLeadingZeros(span - 1u), textureNumLevels(depth_pyramid) - 1u);
    let a = vec2<i32>(first >> vec2<u32>(level));
    let b = vec2<i32>(last >> vec2<u32>(level));
    let mip = i32(level);
    let farthest = max(
        max(textureLoad(depth_pyramid, a, mip).x, textureLoad(depth_pyramid, b, mip).x),
        max(textureLoad(depth_pyramid, vec2<i32>(a.x, b.y), mip).x,
            textureLoad(depth_pyramid, vec2<i32>(b.x, a.y), mip).x));
    return nearest > farthest + 0.00001;
}

@compute @workgroup_size(64)
fn cull_hiz(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= arrayLength(&jobs) { return; }
    let job = jobs[id.x];
    var count = 0u;
    for (var i = 0u; i < job.count; i++) {
        let instance = instances[job.first + i];
        if !outside(instance.model) && !occluded(instance.model, vec3<f32>(-1.0), vec3<f32>(1.0)) {
            visible[job.destination + count] = instance;
            count += 1u;
        }
    }
    args[id.x] = Indirect(job.indices, count, 0u, 0, job.destination);
}

struct AssetJob {
    low: vec4<f32>,
    high: vec4<f32>,
    draw: vec4<u32>,
}
@group(0) @binding(7) var<storage, read> asset_jobs: array<AssetJob>;

@compute @workgroup_size(64)
fn cull_asset_hiz(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= arrayLength(&asset_jobs) { return; }
    let job = asset_jobs[id.x];
    let identity = mat4x4<f32>(vec4<f32>(1,0,0,0), vec4<f32>(0,1,0,0),
        vec4<f32>(0,0,1,0), vec4<f32>(0,0,0,1));
    var count = job.draw.y;
    if job.draw.w != 0u && occluded(identity, job.low.xyz, job.high.xyz) {
        count = 0u;
    }
    args[id.x] = Indirect(job.draw.x, count, 0u, 0, job.draw.z);
}
