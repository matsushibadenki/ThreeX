//! Budgeted ray picking against the finest stored geometry of one asset instance.
use crate::asset_pages::AssetReader;
use threex_core::{asset_pages::ValidatedPage, lod_hierarchy::LodHierarchy};

#[derive(Clone, Copy, Debug)]
pub struct PickBudget {
    pub visits: usize,
    pub pages: usize,
    pub bytes: u64,
}
impl Default for PickBudget {
    fn default() -> Self {
        Self {
            visits: 4096,
            pages: 32,
            bytes: 16 << 20,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PickHit {
    pub page: u32,
    pub triangle: usize,
    pub distance: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PickResult {
    Exact(Option<PickHit>),
    Incomplete {
        /// Lower bound in world-space units for geometry that still needs checking.
        unresolved_distance: f64,
        verified_hit: Option<PickHit>,
        budget_exhausted: bool,
        unreadable_pages: usize,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidPick;

pub(crate) type Vec3 = [f64; 3];
pub(crate) struct Ray {
    pub origin: Vec3,
    pub direction: Vec3,
}

impl AssetReader {
    /// Pick one caller-selected instance. Budgets count attempted leaf reads, including failures.
    /// A returned exact result is relative to the stored geometry, including format quantization.
    pub fn pick(
        &mut self,
        origin: [f32; 3],
        direction: [f32; 3],
        model: &[[f32; 4]; 4],
        mut budget: PickBudget,
    ) -> Result<PickResult, InvalidPick> {
        self.pick_remaining(&Ray::new(origin, direction)?, model, &mut budget)
    }

    pub(crate) fn pick_remaining(
        &mut self,
        ray: &Ray,
        model: &[[f32; 4]; 4],
        budget: &mut PickBudget,
    ) -> Result<PickResult, InvalidPick> {
        if model.iter().flatten().any(|v| !v.is_finite())
            || model.map(|column| column[3]) != [0., 0., 0., 1.]
        {
            return Err(InvalidPick);
        }
        let Some(root_distance) = ray.bounds(self.manifest().bounds(), model) else {
            return Ok(PickResult::Exact(None));
        };
        budget.visits = budget.visits.min(65_536);
        budget.pages = budget.pages.min(128);
        budget.bytes = budget.bytes.min(128 << 20);
        let legacy = self
            .manifest()
            .hierarchy()
            .is_none()
            .then(|| LodHierarchy::from_manifest(self.manifest()));
        let mut stack = vec![(0, 0)];
        let mut hit: Option<PickHit> = None;
        let mut unresolved = f64::INFINITY;
        let mut unreadable = 0;
        let mut exhausted = false;
        while let Some((id, next_child)) = stack.last_mut() {
            let manifest = self.manifest();
            let tree = manifest.hierarchy().or(legacy.as_ref()).unwrap();
            let node = &tree.nodes()[*id];
            if *next_child == 0 {
                if budget.visits == 0 {
                    unresolved = unresolved.min(root_distance);
                    exhausted = true;
                    break;
                }
                budget.visits -= 1;
                let Some(distance) = ray
                    .bounds(node.bounds, model)
                    .filter(|&d| hit.is_none_or(|best| d <= best.distance))
                else {
                    stack.pop();
                    continue;
                };
                if node.children.is_empty() {
                    let page = node.page;
                    let length = manifest.page(page).unwrap().length;
                    stack.pop();
                    if budget.pages == 0 || length > budget.bytes {
                        unresolved = unresolved.min(distance);
                        exhausted = true;
                        continue;
                    }
                    budget.pages -= 1;
                    budget.bytes -= length;
                    match self.read_page(page) {
                        Ok(page) => ray.test_page(&page, model, &mut hit),
                        Err(_) => {
                            unresolved = unresolved.min(distance);
                            unreadable += 1;
                        }
                    }
                    continue;
                }
            }
            if let Some(&child) = node.children.get(*next_child) {
                *next_child += 1;
                stack.push((child, 0));
            } else {
                stack.pop();
            }
        }
        Ok(
            if unresolved.is_finite() && hit.is_none_or(|best| unresolved <= best.distance) {
                PickResult::Incomplete {
                    unresolved_distance: unresolved,
                    verified_hit: hit,
                    budget_exhausted: exhausted,
                    unreadable_pages: unreadable,
                }
            } else {
                PickResult::Exact(hit)
            },
        )
    }
}

impl Ray {
    pub fn new(origin: [f32; 3], direction: [f32; 3]) -> Result<Self, InvalidPick> {
        if origin.iter().chain(&direction).any(|v| !v.is_finite()) {
            return Err(InvalidPick);
        }
        let direction = direction.map(f64::from);
        let length = dot(direction, direction).sqrt();
        if length == 0. {
            return Err(InvalidPick);
        }
        Ok(Self {
            origin: origin.map(f64::from),
            direction: direction.map(|v| v / length),
        })
    }

    fn bounds(&self, bounds: [f32; 6], model: &[[f32; 4]; 4]) -> Option<f64> {
        let mut low = [f64::INFINITY; 3];
        let mut high = [f64::NEG_INFINITY; 3];
        for corner in 0..8 {
            let world = transform(
                std::array::from_fn(|axis| bounds[axis + 3 * ((corner >> axis) & 1)]),
                model,
            );
            for axis in 0..3 {
                low[axis] = low[axis].min(world[axis]);
                high[axis] = high[axis].max(world[axis]);
            }
        }
        let mut near = 0f64;
        let mut far = f64::INFINITY;
        for axis in 0..3 {
            let origin = self.origin[axis];
            let direction = self.direction[axis];
            if direction == 0. {
                if origin < low[axis] || origin > high[axis] {
                    return None;
                }
                continue;
            }
            let a = (low[axis] - origin) / direction;
            let b = (high[axis] - origin) / direction;
            near = near.max(a.min(b));
            far = far.min(a.max(b));
        }
        (near <= far).then_some(near)
    }

    fn test_page(&self, page: &ValidatedPage, model: &[[f32; 4]; 4], hit: &mut Option<PickHit>) {
        let positions: Vec<_> = page
            .vertex_bytes()
            .as_chunks::<12>()
            .0
            .iter()
            .map(|bytes| {
                transform(
                    std::array::from_fn(|axis| {
                        f32::from_le_bytes(bytes[axis * 4..][..4].try_into().unwrap())
                    }),
                    model,
                )
            })
            .collect();
        for (triangle, bytes) in page.index_bytes().as_chunks::<12>().0.iter().enumerate() {
            let [a, b, c]: [Vec3; 3] = std::array::from_fn(|axis| {
                positions[u32::from_le_bytes(bytes[axis * 4..][..4].try_into().unwrap()) as usize]
            });
            let Some(distance) = self.triangle(a, b, c) else {
                continue;
            };
            if hit.is_none_or(|old| {
                (distance, page.level(), triangle) < (old.distance, old.page, old.triangle)
            }) {
                *hit = Some(PickHit {
                    page: page.level(),
                    triangle,
                    distance,
                });
            }
        }
    }

    fn triangle(&self, a: Vec3, b: Vec3, c: Vec3) -> Option<f64> {
        let ab = subtract(b, a);
        let ac = subtract(c, a);
        let normal = cross(self.direction, ac);
        let det = dot(ab, normal);
        if det == 0. {
            return None;
        }
        let offset = subtract(self.origin, a);
        let u = dot(offset, normal) / det;
        let q = cross(offset, ab);
        let v = dot(self.direction, q) / det;
        let distance = dot(ac, q) / det;
        (u >= 0. && v >= 0. && u + v <= 1. && distance >= 0.).then_some(distance)
    }
}

fn transform(point: [f32; 3], model: &[[f32; 4]; 4]) -> Vec3 {
    std::array::from_fn(|axis| {
        f64::from(model[3][axis])
            + (0..3)
                .map(|i| f64::from(model[i][axis]) * f64::from(point[i]))
                .sum::<f64>()
    })
}
fn subtract(a: Vec3, b: Vec3) -> Vec3 {
    std::array::from_fn(|i| a[i] - b[i])
}
fn dot(a: Vec3, b: Vec3) -> f64 {
    a.into_iter().zip(b).map(|(a, b)| a * b).sum()
}
fn cross(a: Vec3, b: Vec3) -> Vec3 {
    std::array::from_fn(|i| a[(i + 1) % 3] * b[(i + 2) % 3] - a[(i + 2) % 3] * b[(i + 1) % 3])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hierarchy_asset::{
        write_compressed_hierarchy_asset, write_hierarchy_asset, write_quantized_hierarchy_asset,
    };
    use std::io::{Seek, SeekFrom, Write};
    use threex_core::{
        AssetId,
        cluster_builder::SimplifiedClusters,
        identity,
        lod_hierarchy::LodNode,
        simplify::{SimplifiedMesh, SimplifyStop},
    };

    #[test]
    fn picking_reads_only_intersected_leaves_and_distinguishes_incomplete_results() {
        let temp = crate::tests::Temp::new();
        let source = SimplifiedClusters {
            vertices: vec![
                [0., 0., 0.],
                [1., 0., 0.],
                [0., 1., 0.],
                [3., 0., 0.],
                [4., 0., 0.],
                [3., 1., 0.],
            ],
            hierarchy: LodHierarchy::new(
                vec![
                    LodNode {
                        bounds: [0., 0., 0., 4., 1., 0.],
                        error: 0.,
                        page: 0,
                        children: vec![1, 2],
                    },
                    LodNode {
                        bounds: [0., 0., 0., 1., 1., 0.],
                        error: 0.,
                        page: 1,
                        children: vec![],
                    },
                    LodNode {
                        bounds: [3., 0., 0., 4., 1., 0.],
                        error: 0.,
                        page: 2,
                        children: vec![],
                    },
                ],
                3,
            )
            .unwrap(),
            meshes: [vec![[0, 1, 2], [3, 4, 5]], vec![[0, 1, 2]], vec![[3, 4, 5]]]
                .map(|triangles| SimplifiedMesh {
                    triangles,
                    error: 0.,
                    vertex_remap: Default::default(),
                    attempts: 0,
                    stop: SimplifyStop::Target,
                })
                .into(),
        };
        let id = AssetId::from_bytes([42; 16]).unwrap();
        let paths = [temp.0.join("a2"), temp.0.join("a3"), temp.0.join("a4")];
        let refs = [
            write_hierarchy_asset(&paths[0], id, 1, &source, 1 << 20).unwrap(),
            write_compressed_hierarchy_asset(&paths[1], id, 1, &source, 1 << 20).unwrap(),
            write_quantized_hierarchy_asset(&paths[2], id, 1, &source, 1 << 20).unwrap(),
        ];
        let mut model = identity();
        model[0][0] = 2.;
        model[3] = [10., 0., 3., 1.];
        let ray = [10.3, 0.2, 7.];
        let direction = [0., 0., -2.];
        for (path, reference) in paths.iter().zip(refs) {
            let mut reader = AssetReader::open(path, reference).unwrap();
            let budget = PickBudget {
                pages: 1,
                bytes: reader.manifest().page(1).unwrap().length,
                visits: 3,
            };
            let mut file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
            let corrupt = |file: &mut std::fs::File, page| {
                file.seek(SeekFrom::Start(
                    reader.manifest().page(page).unwrap().offset,
                ))
                .unwrap();
                file.write_all(&[0xff]).unwrap();
            };
            corrupt(&mut file, 0);
            corrupt(&mut file, 2);
            assert_eq!(
                reader.pick(ray, direction, &model, budget).unwrap(),
                PickResult::Exact(Some(PickHit {
                    page: 1,
                    triangle: 0,
                    distance: 4.
                }))
            );
            assert_eq!(
                reader
                    .pick([12.5, 0.2, 7.], direction, &model, budget)
                    .unwrap(),
                PickResult::Exact(None)
            );
            for limited in [
                PickBudget {
                    bytes: budget.bytes - 1,
                    ..budget
                },
                PickBudget {
                    visits: 1,
                    ..budget
                },
            ] {
                assert_eq!(
                    reader.pick(ray, direction, &model, limited).unwrap(),
                    PickResult::Incomplete {
                        unresolved_distance: 4.,
                        verified_hit: None,
                        budget_exhausted: true,
                        unreadable_pages: 0,
                    }
                );
            }

            file.seek(SeekFrom::Start(reader.manifest().page(1).unwrap().offset))
                .unwrap();
            file.write_all(&[0xff]).unwrap();
            assert_eq!(
                reader.pick(ray, direction, &model, budget).unwrap(),
                PickResult::Incomplete {
                    unresolved_distance: 4.,
                    verified_hit: None,
                    budget_exhausted: false,
                    unreadable_pages: 1,
                }
            );
            assert_eq!(reader.pick(ray, [0.; 3], &model, budget), Err(InvalidPick));
        }
    }
}
