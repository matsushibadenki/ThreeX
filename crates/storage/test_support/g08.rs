use threex_core::{
    cluster_builder::SimplifiedClusters,
    lod_hierarchy::{LodHierarchy, LodNode},
    simplify::{SimplifiedMesh, SimplifyStop},
};

pub const TILE_ROUTE: [u64; 9] = [0, 1, 7, 16, 32, 63, 32, 7, 0];

pub fn fixture(pages: usize) -> SimplifiedClusters {
    const TRIANGLES_PER_PAGE: usize = 256;
    // Every split tiles its parent exactly. Build the hierarchy first, then
    // tessellate each node independently to give each page a unique payload.
    let mut regions = vec![[[-0.95, -0.8, 0.], [0.95, -0.8, 0.], [0., 0.9, 0.]]];
    let split = |[a, b, c]: [[f32; 3]; 3]| {
        let midpoint = std::array::from_fn(|axis| (a[axis] + b[axis]) * 0.5);
        [[a, midpoint, c], [midpoint, b, c]]
    };
    let mut nodes = Vec::new();
    let mut vertices = Vec::new();
    let mut meshes = Vec::new();
    for id in 0..pages {
        let region = regions[id];
        let children = if 2 * id + 1 < pages {
            regions.extend(split(region));
            vec![2 * id + 1, 2 * id + 2]
        } else {
            vec![]
        };
        nodes.push(LodNode {
            bounds: std::array::from_fn(|lane| {
                let axis = lane % 3;
                let coordinates = region.map(|vertex| vertex[axis]);
                if lane < 3 {
                    coordinates.into_iter().reduce(f32::min).unwrap()
                } else {
                    coordinates.into_iter().reduce(f32::max).unwrap()
                }
            }),
            error: if children.is_empty() { 0. } else { 1. },
            page: id as u32,
            children,
        });
        let mut tiles = vec![region];
        while tiles.len() < TRIANGLES_PER_PAGE {
            tiles = tiles.into_iter().flat_map(split).collect();
        }
        let triangles = tiles
            .into_iter()
            .map(|tile| {
                let first = vertices.len() as u32;
                vertices.extend(tile);
                [first, first + 1, first + 2]
            })
            .collect();
        meshes.push(SimplifiedMesh {
            triangles,
            error: 0.,
            vertex_remap: Default::default(),
            attempts: 0,
            stop: SimplifyStop::Target,
        });
    }
    SimplifiedClusters {
        vertices,
        hierarchy: LodHierarchy::new(nodes, pages).unwrap(),
        meshes,
    }
}
