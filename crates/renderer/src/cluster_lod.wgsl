struct Candidate {
    index_count: u32,
    first_instance: u32,
    root: u32,
    first_child: u32,
    sibling: u32,
    child_count: u32,
    resident: u32,
    refine: u32,
    visits: u32,
    draws: u32,
    end: u32,
    _padding: u32,
}
struct Indirect {
    indices: u32,
    instances: u32,
    first_index: u32,
    base_vertex: i32,
    first_instance: u32,
}
@group(0) @binding(0) var<storage, read> candidates: array<Candidate>;
@group(0) @binding(1) var<storage, read_write> args: array<Indirect>;

@compute @workgroup_size(64)
fn select_cut(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= arrayLength(&candidates) { return; }
    let root = candidates[id.x];
    if root.root != id.x { return; }
    for (var i = id.x; i < root.end; i++) {
        let page = candidates[i];
        args[i] = Indirect(page.index_count, 0u, 0u, 0, page.first_instance);
    }
    args[id.x].instances = 1u;
    if root.resident == 0u || root.visits == 0u { return; }
    // Linked siblings preserve manifest order. Pending nodes are the current cut suffix.
    var pending: array<u32, 64>;
    pending[0] = id.x;
    var length = 1u;
    var cut_size = 1u;
    var visited = 0u;
    while length > 0u && visited < root.visits {
        let current = pending[0];
        let page = candidates[current];
        visited += 1u;
        var split = page.refine != 0u && page.child_count > 0u
            && cut_size - 1u + page.child_count <= root.draws
            && visited + page.child_count <= root.visits;
        var child = page.first_child;
        for (var i = 0u; i < page.child_count && split; i++) {
            split = candidates[child].resident != 0u;
            child = candidates[child].sibling;
        }
        if split {
            for (var i = length; i > 1u; i--) {
                pending[i + page.child_count - 2u] = pending[i - 1u];
            }
            child = page.first_child;
            for (var i = 0u; i < page.child_count; i++) {
                pending[i] = child;
                args[child].instances = 1u;
                child = candidates[child].sibling;
            }
            args[current].instances = 0u;
            length += page.child_count - 1u;
            cut_size += page.child_count - 1u;
        } else {
            for (var i = 1u; i < length; i++) { pending[i - 1u] = pending[i]; }
            length -= 1u;
        }
    }
}
