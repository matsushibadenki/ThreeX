//! Prepare a sparse hierarchy revision. Publication is a separate operation.
use crate::{asset_pages::PageReadError, hierarchy_asset::HierarchyAssetReader};
use std::collections::{BTreeMap, BTreeSet};
use threex_core::{
    AssetRef,
    hierarchy_asset::HierarchyPage,
    simplify::{SimplifyBudget, SimplifyError, simplify},
};

#[derive(Clone, Debug, PartialEq)]
pub struct PageMesh {
    pub vertices: Vec<[f32; 3]>,
    pub triangles: Vec<[u32; 3]>,
}

pub struct PageReplacement {
    pub mesh: PageMesh,
    pub error: f32,
}

pub struct AssetEdit {
    /// Nodes absent from replacements refer to the corresponding immutable source pages.
    pub source: AssetRef,
    pub replacements: BTreeMap<u32, PageReplacement>,
}

#[derive(Clone, Copy)]
pub struct EditBudget {
    pub max_pages: usize,
    pub max_source_reads: usize,
    pub max_total_triangles: usize,
    pub simplify: SimplifyBudget,
}

#[derive(Debug)]
pub enum AssetEditError {
    Invalid,
    Budget,
    Read(PageReadError),
    Simplify(SimplifyError),
}

impl HierarchyAssetReader {
    pub fn prepare_edit(
        &mut self,
        leaves: BTreeMap<u32, PageMesh>,
        budget: EditBudget,
    ) -> Result<AssetEdit, AssetEditError> {
        let manifest = self.manifest().clone();
        let reference = manifest.reference();
        prepare(manifest, leaves, budget, |id| self.read_page(reference, id))
    }
}

fn prepare(
    manifest: threex_core::hierarchy_asset::HierarchyManifest,
    leaves: BTreeMap<u32, PageMesh>,
    budget: EditBudget,
    mut read: impl FnMut(u32) -> Result<HierarchyPage, PageReadError>,
) -> Result<AssetEdit, AssetEditError> {
    use AssetEditError::*;
    if leaves.is_empty() {
        return Err(Invalid);
    }
    if leaves.len() > budget.max_pages {
        return Err(Budget);
    }
    let nodes = manifest.hierarchy().nodes();
    let mut parents = vec![None; nodes.len()];
    for (id, node) in nodes.iter().enumerate() {
        for &child in &node.children {
            parents[child] = Some(id);
        }
    }
    let mut changed = BTreeSet::new();
    for (&id, mesh) in &leaves {
        let node = nodes
            .get(id as usize)
            .filter(|node| node.children.is_empty())
            .ok_or(Invalid)?;
        validate_mesh(mesh, node.bounds)?;
        if mesh.vertices.len().saturating_add(mesh.triangles.len()) > MAX_PAGE_ELEMENTS {
            return Err(Budget);
        }
        let mut current = Some(id as usize);
        while let Some(id) = current {
            if !changed.insert(id) {
                break;
            }
            if changed.len() > budget.max_pages {
                return Err(Budget);
            }
            current = parents[id];
        }
    }
    let mut result = BTreeMap::<u32, PageReplacement>::new();
    let mut leaves = leaves;
    let mut remaining_reads = budget.max_source_reads;
    let mut remaining_triangles = budget.max_total_triangles;
    let mut remaining_attempts = budget.simplify.max_attempts;
    for id in changed.into_iter().rev() {
        let node = &nodes[id];
        let mut replacement = if let Some(mesh) = leaves.remove(&(id as u32)) {
            PageReplacement { mesh, error: 0. }
        } else {
            let mut mesh = PageMesh {
                vertices: Vec::new(),
                triangles: Vec::new(),
            };
            let mut error = 0f32;
            for &child in &node.children {
                if let Some(page) = result.get(&(child as u32)) {
                    append(&mut mesh, &page.mesh, budget.simplify.max_input_triangles)?;
                    error = error.max(page.error);
                } else {
                    remaining_reads = remaining_reads.checked_sub(1).ok_or(Budget)?;
                    let page = read(child as u32).map_err(Read)?;
                    append(
                        &mut mesh,
                        &decode(&page),
                        budget.simplify.max_input_triangles,
                    )?;
                    error = error.max(nodes[child].error);
                }
            }
            let simplified = simplify(
                &mesh.vertices,
                &mesh.triangles,
                &[],
                SimplifyBudget {
                    max_attempts: remaining_attempts,
                    ..budget.simplify
                },
            )
            .map_err(Simplify)?;
            remaining_attempts -= simplified.attempts;
            mesh.triangles = simplified.triangles;
            let sum = f64::from(error) + f64::from(simplified.error);
            let rounded = sum as f32;
            let error = if f64::from(rounded) < sum {
                rounded.next_up()
            } else {
                rounded
            };
            if !error.is_finite() {
                return Err(Budget);
            }
            PageReplacement { mesh, error }
        };
        compact(&mut replacement.mesh);
        if replacement.mesh.vertices.len() + replacement.mesh.triangles.len() > MAX_PAGE_ELEMENTS {
            return Err(Budget);
        }
        remaining_triangles = remaining_triangles
            .checked_sub(replacement.mesh.triangles.len())
            .ok_or(Budget)?;
        result.insert(id as u32, replacement);
    }
    Ok(AssetEdit {
        source: manifest.reference(),
        replacements: result,
    })
}

const MAX_PAGE_ELEMENTS: usize = threex_core::asset_pages::MAX_PAGE_BYTES as usize / 12;

fn validate_mesh(mesh: &PageMesh, bounds: [f32; 6]) -> Result<(), AssetEditError> {
    if mesh.triangles.is_empty()
        || mesh.vertices.len() > u32::MAX as usize
        || mesh
            .triangles
            .iter()
            .flatten()
            .any(|&i| i as usize >= mesh.vertices.len())
        || mesh
            .vertices
            .iter()
            .any(|v| (0..3).any(|i| !v[i].is_finite() || v[i] < bounds[i] || v[i] > bounds[i + 3]))
    {
        return Err(AssetEditError::Invalid);
    }
    Ok(())
}

fn append(
    target: &mut PageMesh,
    source: &PageMesh,
    max_triangles: usize,
) -> Result<(), AssetEditError> {
    if source.triangles.len() > max_triangles.saturating_sub(target.triangles.len())
        || source.vertices.len() > (u32::MAX as usize).saturating_sub(target.vertices.len())
    {
        return Err(AssetEditError::Budget);
    }
    let offset = target.vertices.len() as u32;
    target.vertices.extend_from_slice(&source.vertices);
    target.triangles.extend(
        source
            .triangles
            .iter()
            .map(|t| t.map(|index| index + offset)),
    );
    Ok(())
}

fn compact(mesh: &mut PageMesh) {
    let mut ids = BTreeMap::new();
    let mut vertices = Vec::new();
    for index in mesh.triangles.iter_mut().flatten() {
        *index = *ids.entry(*index).or_insert_with(|| {
            let id = vertices.len() as u32;
            vertices.push(mesh.vertices[*index as usize]);
            id
        });
    }
    mesh.vertices = vertices;
}

pub(super) fn decode(page: &HierarchyPage) -> PageMesh {
    let vertices = page
        .vertex_bytes()
        .as_chunks::<12>()
        .0
        .iter()
        .map(|bytes| {
            let (values, _) = bytes.as_chunks::<4>();
            [0, 1, 2].map(|i| f32::from_le_bytes(values[i]))
        })
        .collect();
    let triangles = page
        .index_bytes()
        .as_chunks::<12>()
        .0
        .iter()
        .map(|bytes| {
            let (values, _) = bytes.as_chunks::<4>();
            [0, 1, 2].map(|i| u32::from_le_bytes(values[i]))
        })
        .collect();
    let mut mesh = PageMesh {
        vertices,
        triangles,
    };
    compact(&mut mesh);
    mesh
}
