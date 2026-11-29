//! Immutable THREEXA2 publication and bounded seek/read. Explicit offline API.
use crate::asset_pages::PageReadError;
use std::{
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};
use threex_core::{
    AssetId, AssetRef,
    asset_pages::AssetPageError,
    cluster_builder::SimplifiedClusters,
    hierarchy_asset::{HEADER_BYTES, HierarchyManifest, HierarchyPage, encode_page},
};
pub struct HierarchyAssetReader {
    file: File,
    manifest: HierarchyManifest,
    _lease: Option<crate::asset_gc::AssetRevisionLease>,
    directory: Option<PathBuf>,
}
impl HierarchyAssetReader {
    pub fn open(path: impl AsRef<Path>, expected: AssetRef) -> Result<Self, PageReadError> {
        let path = path.as_ref();
        let directory = path.is_dir().then(|| path.to_path_buf());
        let lease = directory
            .as_deref()
            .map(crate::asset_gc::lease_revision_path)
            .transpose()?;
        let mut file = if let Some(directory) = &directory {
            File::open(directory.join(crate::asset_revision::MANIFEST))?
        } else {
            File::open(path)?
        };
        let mut header = [0; HEADER_BYTES];
        file.read_exact(&mut header)?;
        let len = HierarchyManifest::encoded_len(&header)?;
        let mut bytes = vec![0; len];
        bytes[..HEADER_BYTES].copy_from_slice(&header);
        file.read_exact(&mut bytes[HEADER_BYTES..])?;
        let manifest = HierarchyManifest::decode(&bytes, expected)?;
        let expected_length = if directory.is_some() {
            len as u64
        } else {
            manifest.file_len()
        };
        if file.metadata()?.len() != expected_length {
            return Err(AssetPageError::Length.into());
        }
        Ok(Self {
            file,
            manifest,
            directory,
            _lease: lease,
        })
    }
    pub(super) fn shares_pages_with(&self, root: &Path) -> bool {
        self.directory.as_deref().and_then(Path::parent) == Some(root)
            && !self.manifest.is_quantized()
    }

    pub fn manifest(&self) -> &HierarchyManifest {
        &self.manifest
    }
    /// Caller must admit residency and validate its Document/surface job guard.
    /// Expected reference is checked before seeking or allocating page bytes.
    pub fn read_page(
        &mut self,
        expected: AssetRef,
        node: u32,
    ) -> Result<HierarchyPage, PageReadError> {
        if expected != self.manifest.reference() {
            return Err(AssetPageError::Format.into());
        }
        let p = self.manifest.page(node).ok_or(AssetPageError::Format)?;
        if let Some(directory) = &self.directory {
            return Ok(self
                .manifest
                .decode_page(node, crate::asset_revision::read_blob(directory, p)?)?);
        }
        self.file.seek(SeekFrom::Start(p.offset))?;
        let mut bytes = vec![0; p.length as usize];
        self.file.read_exact(&mut bytes)?;
        Ok(self.manifest.decode_page(node, bytes)?)
    }
}
static SERIAL: AtomicU64 = AtomicU64::new(1);
struct Temporary(PathBuf);
impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
/// Writes one compact page at a time, fsyncs, then publishes without replacing
/// an existing destination. Parent-directory fsync confirms publication durability.
/// An error after publication can leave a complete destination; it never rolls it back.
pub fn write_hierarchy_asset(
    path: impl AsRef<Path>,
    id: AssetId,
    revision: u64,
    source: &SimplifiedClusters,
    max_file_bytes: u64,
) -> Result<AssetRef, PageReadError> {
    write_format(
        path.as_ref(),
        id,
        revision,
        source,
        max_file_bytes,
        Format::Raw,
    )
}

/// Publishes THREEXA3 with individually compressed pages where beneficial.
pub fn write_compressed_hierarchy_asset(
    path: impl AsRef<Path>,
    id: AssetId,
    revision: u64,
    source: &SimplifiedClusters,
    max_file_bytes: u64,
) -> Result<AssetRef, PageReadError> {
    write_format(
        path.as_ref(),
        id,
        revision,
        source,
        max_file_bytes,
        Format::Compressed,
    )
}

/// Publishes a quantized THREEXA4 hierarchy. Callers opt in to position loss.
pub fn write_quantized_hierarchy_asset(
    path: impl AsRef<Path>,
    id: AssetId,
    revision: u64,
    source: &SimplifiedClusters,
    max_file_bytes: u64,
) -> Result<AssetRef, PageReadError> {
    write_format(
        path.as_ref(),
        id,
        revision,
        source,
        max_file_bytes,
        Format::Quantized,
    )
}

#[derive(Clone, Copy)]
enum Format {
    Raw,
    Compressed,
    Quantized,
}

fn write_format(
    path: &Path,
    id: AssetId,
    revision: u64,
    source: &SimplifiedClusters,
    max_file_bytes: u64,
    format: Format,
) -> Result<AssetRef, PageReadError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let (manifest, metadata) = match format {
        Format::Raw => HierarchyManifest::prepare(id, revision, source),
        Format::Compressed => HierarchyManifest::prepare_compressed(id, revision, source),
        Format::Quantized => HierarchyManifest::prepare_quantized(id, revision, source),
    }?;
    if manifest.file_len() > max_file_bytes {
        return Err(AssetPageError::Limit.into());
    }
    let (temporary, mut file) = (0..32)
        .find_map(|_| {
            let name = parent.join(format!(
                ".threex-asset-{}-{}.tmp",
                std::process::id(),
                SERIAL.fetch_add(1, Ordering::Relaxed)
            ));
            match OpenOptions::new().write(true).create_new(true).open(&name) {
                Ok(f) => Some(Ok((Temporary(name), f))),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => None,
                Err(e) => Some(Err(e)),
            }
        })
        .unwrap_or_else(|| {
            Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "asset temporary names occupied",
            ))
        })?;
    file.write_all(&metadata)?;
    for node in 0..manifest.hierarchy().nodes().len() as u32 {
        match format {
            Format::Raw => {
                let (_, bytes) = encode_page(source, node)?;
                let page = manifest.decode_page(node, bytes)?;
                file.write_all(page.vertex_bytes())?;
                file.write_all(page.index_bytes())?;
            }
            Format::Compressed | Format::Quantized => {
                let bytes = match format {
                    Format::Quantized => {
                        threex_core::hierarchy_asset::encode_quantized_page(source, node)?.1
                    }
                    _ => threex_core::hierarchy_asset::compress_page(encode_page(source, node)?.1)?,
                };
                manifest.decode_page(node, bytes.clone())?;
                file.write_all(&bytes)?;
            }
        }
    }
    file.sync_all()?;
    drop(file);
    std::fs::hard_link(&temporary.0, path)?;
    drop(temporary);
    File::open(parent)?.sync_all()?;
    Ok(manifest.reference())
}

#[cfg(test)]
mod tests {
    use super::*;
    use threex_core::{
        cluster_builder::{ClusterBudget, ParentGeometryBudget},
        simplify::SimplifyBudget,
    };
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "threex-a2-{}-{}",
                std::process::id(),
                SERIAL.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn source() -> SimplifiedClusters {
        let v = [
            [0., 0., 1.],
            [0., 0., -1.],
            [1., 0., 0.],
            [0., 1., 0.],
            [-1., 0., 0.],
            [0., -1., 0.],
        ];
        let t = [
            [0, 2, 3],
            [0, 3, 4],
            [0, 4, 5],
            [0, 5, 2],
            [1, 3, 2],
            [1, 4, 3],
            [1, 5, 4],
            [1, 2, 5],
        ];
        SimplifiedClusters::build(
            &v,
            &t,
            &[],
            ClusterBudget {
                leaf_triangles: 2,
                max_triangles: 8,
                max_nodes: 7,
            },
            ParentGeometryBudget {
                simplify: SimplifyBudget {
                    target_triangles: 4,
                    max_error: 2.,
                    max_attempts: 64,
                    max_input_triangles: 8,
                },
                max_source_vertices: 6,
                max_stored_triangles: 24,
                max_total_attempts: 64,
            },
        )
        .unwrap()
    }
    #[test]
    fn sparse_edit_regenerates_only_leaf_and_ancestors() {
        use crate::asset_edit::{AssetEditError, EditBudget, decode};
        let temp = Temp::new();
        let path = temp.0.join("edit.a4");
        let source = source();
        let reference = write_quantized_hierarchy_asset(
            &path,
            AssetId::from_bytes([52; 16]).unwrap(),
            1,
            &source,
            1 << 20,
        )
        .unwrap();
        let mut reader = HierarchyAssetReader::open(&path, reference).unwrap();
        let leaf = reader
            .manifest()
            .hierarchy()
            .nodes()
            .iter()
            .position(|n| n.children.is_empty())
            .unwrap();
        let mesh = decode(&reader.read_page(reference, leaf as u32).unwrap());
        let mut edited = mesh.clone();
        let [a, b, _] = edited.triangles[0].map(|index| edited.vertices[index as usize]);
        edited.vertices[edited.triangles[0][0] as usize] =
            std::array::from_fn(|i| (a[i] + b[i]) * 0.5);
        let leaves = std::collections::BTreeMap::from([(leaf as u32, edited.clone())]);
        let budget = EditBudget {
            max_pages: 8,
            max_source_reads: 8,
            max_total_triangles: 64,
            simplify: SimplifyBudget {
                target_triangles: 2,
                max_error: 2.,
                max_attempts: 16,
                max_input_triangles: 32,
            },
        };

        let nodes = reader.manifest().hierarchy().nodes();
        let mut path_nodes = vec![leaf as u32];
        let mut child = leaf;
        while let Some(parent) = nodes.iter().position(|node| node.children.contains(&child)) {
            path_nodes.push(parent as u32);
            child = parent;
        }
        path_nodes.sort_unstable();
        let unrelated = nodes
            .iter()
            .enumerate()
            .find(|(id, node)| {
                node.children.is_empty()
                    && !path_nodes.contains(&(*id as u32))
                    && !path_nodes
                        .iter()
                        .any(|&parent| nodes[parent as usize].children.contains(id))
            })
            .unwrap()
            .0 as u32;
        let page = reader.manifest().page(unrelated).unwrap();
        let mut file = OpenOptions::new().write(true).open(&path).unwrap();
        file.seek(SeekFrom::Start(page.offset)).unwrap();
        file.write_all(&[0xff]).unwrap();
        let draft = reader.prepare_edit(leaves.clone(), budget).unwrap();
        assert_eq!(draft.source, reference);
        assert_eq!(
            draft.replacements.keys().copied().collect::<Vec<_>>(),
            path_nodes
        );
        assert_eq!(draft.replacements[&(leaf as u32)].mesh, edited);
        assert!(!draft.replacements.contains_key(&unrelated));
        assert!(matches!(
            reader.prepare_edit(
                leaves,
                EditBudget {
                    max_source_reads: 0,
                    ..budget
                }
            ),
            Err(AssetEditError::Budget)
        ));
        assert_eq!(
            decode(&reader.read_page(reference, leaf as u32).unwrap()),
            mesh
        );
    }

    #[test]
    #[ignore = "warm filesystem cache benchmark"]
    fn compressed_grid_read_comparison() {
        use threex_core::{
            lod_hierarchy::{LodHierarchy, LodNode},
            simplify::{SimplifiedMesh, SimplifyStop},
        };
        let temp = Temp::new();
        const SIDE: u32 = 128;
        let vertices = (0..SIDE * SIDE)
            .map(|i| [(i % SIDE) as f32, (i / SIDE) as f32, 0.])
            .collect();
        let mut triangles = Vec::new();
        for y in 0..SIDE - 1 {
            for x in 0..SIDE - 1 {
                let a = y * SIDE + x;
                triangles.extend([[a, a + 1, a + SIDE], [a + 1, a + SIDE + 1, a + SIDE]]);
            }
        }
        let source = SimplifiedClusters {
            vertices,
            hierarchy: LodHierarchy::new(
                vec![LodNode {
                    bounds: [0., 0., 0., 127., 127., 0.],
                    error: 0.,
                    page: 0,
                    children: vec![],
                }],
                1,
            )
            .unwrap(),
            meshes: vec![SimplifiedMesh {
                triangles,
                error: 0.,
                vertex_remap: Default::default(),
                attempts: 0,
                stop: SimplifyStop::Target,
            }],
        };
        let id = AssetId::from_bytes([73; 16]).unwrap();
        let paths = [
            temp.0.join("grid.a2"),
            temp.0.join("grid.a3"),
            temp.0.join("grid.a4"),
        ];
        let references = [
            write_hierarchy_asset(&paths[0], id, 1, &source, 1024 * 1024).unwrap(),
            write_compressed_hierarchy_asset(&paths[1], id, 1, &source, 1024 * 1024).unwrap(),
            write_quantized_hierarchy_asset(&paths[2], id, 1, &source, 1024 * 1024).unwrap(),
        ];
        let mut readers = std::array::from_fn::<_, 3, _>(|i| {
            crate::asset_pages::AssetReader::open(&paths[i], references[i]).unwrap()
        });
        let expected = readers[0].read_page(0).unwrap();
        let lossless = readers[1].read_page(0).unwrap();
        let quantized = readers[2].read_page(0).unwrap();
        assert_eq!(expected.vertex_bytes(), lossless.vertex_bytes());
        assert_eq!(expected.index_bytes(), lossless.index_bytes());
        assert_eq!(expected.index_bytes(), quantized.index_bytes());
        let max_error = expected
            .vertex_bytes()
            .as_chunks::<12>()
            .0
            .iter()
            .zip(quantized.vertex_bytes().as_chunks::<12>().0)
            .map(|(a, b)| {
                a.as_chunks::<4>()
                    .0
                    .iter()
                    .zip(b.as_chunks::<4>().0)
                    .map(|(a, b)| {
                        f64::from(f32::from_le_bytes(*a)) - f64::from(f32::from_le_bytes(*b))
                    })
                    .fold(0., f64::hypot)
            })
            .fold(0., f64::max);
        let bound = readers[2].manifest().page(0).unwrap().error;
        assert!(max_error > 0. && max_error <= f64::from(bound));
        println!(
            "A4 max vertex error: {max_error:.8}, bound {bound:.8}; expanded bytes A3 {} A4 {}",
            lossless.byte_len(),
            quantized.byte_len()
        );
        let mut samples: [Vec<f64>; 4] = Default::default();
        for i in 0..120 {
            for offset in 0..4 {
                let index = (i + offset) % 4;
                let start = std::time::Instant::now();
                let page = if index == 3 {
                    readers[2].read_gpu_page(0)
                } else {
                    readers[index].read_page(0)
                }
                .unwrap();
                std::hint::black_box(page);
                let elapsed = start.elapsed().as_secs_f64() * 1_000.;
                if i >= 20 {
                    samples[index].push(elapsed);
                }
            }
        }
        for ((label, path), values) in ["THREEXA2", "THREEXA3", "THREEXA4 expanded", "THREEXA4 GPU"]
            .into_iter()
            .zip([&paths[0], &paths[1], &paths[2], &paths[2]])
            .zip(&mut samples)
        {
            values.sort_by(f64::total_cmp);
            println!(
                "{label}: {} bytes, median {:.3} ms, p95 {:.3} ms",
                std::fs::metadata(path).unwrap().len(),
                (values[49] + values[50]) / 2.,
                values[94]
            );
        }
    }

    #[test]
    fn publish_reopen_and_overwrite_failure_keep_the_original_asset() {
        let temp = Temp::new();
        let path = temp.0.join("asset.a2");
        let source = source();
        let id = AssetId::from_bytes([71; 16]).unwrap();
        let reference = write_hierarchy_asset(&path, id, 1, &source, 1024 * 1024).unwrap();
        let original = std::fs::read(&path).unwrap();
        let mut reader = HierarchyAssetReader::open(&path, reference).unwrap();
        for node in 0..7 {
            let p = reader.read_page(reference, node).unwrap();
            assert_eq!(p.node(), node);
            assert!(p.byte_len() <= 1024 * 1024);
        }
        assert!(write_hierarchy_asset(&path, id, 2, &source, 1024 * 1024).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert_eq!(std::fs::read_dir(&temp.0).unwrap().count(), 1);
        let mut unified = crate::asset_pages::AssetReader::open(&path, reference).unwrap();
        assert_eq!(unified.read_page(6).unwrap().level(), 6);
        let wrong = AssetRef::new(id, 2, reference.hash()).unwrap();
        assert!(reader.read_page(wrong, 0).is_err());
        assert!(HierarchyAssetReader::open(&path, wrong).is_err());
        assert!(reader.read_page(reference, u32::MAX).is_err());
    }
    #[test]
    fn corrupt_child_and_truncated_tail_leave_verified_root_usable() {
        let temp = Temp::new();
        let path = temp.0.join("asset.a2");
        let source = source();
        let reference = write_hierarchy_asset(
            &path,
            AssetId::from_bytes([72; 16]).unwrap(),
            1,
            &source,
            1024 * 1024,
        )
        .unwrap();
        let mut reader = HierarchyAssetReader::open(&path, reference).unwrap();
        let offset = reader.manifest().page(1).unwrap().offset;
        let mut file = OpenOptions::new().write(true).open(&path).unwrap();
        file.seek(SeekFrom::Start(offset)).unwrap();
        file.write_all(&[0xff; 4]).unwrap();
        file.sync_all().unwrap();
        // Metadata opens without reading every page; damaged child is isolated.
        let mut reopened = HierarchyAssetReader::open(&path, reference).unwrap();
        assert!(reopened.read_page(reference, 1).is_err());
        assert!(reopened.read_page(reference, 0).is_ok());
        let cut = reopened
            .manifest()
            .hierarchy()
            .select(20, 20, |_, _| true, |p| p != 1);
        assert_eq!(cut.nodes, vec![0]);
        file.set_len(reader.manifest().file_len() - 1).unwrap();
        assert!(HierarchyAssetReader::open(&path, reference).is_err());
        assert!(reader.read_page(reference, 6).is_err());
        assert!(reader.read_page(reference, 0).is_ok());
    }
    #[test]
    fn budget_failure_and_interrupted_temporary_do_not_publish() {
        let temp = Temp::new();
        let path = temp.0.join("asset.a2");
        let source = source();
        let id = AssetId::from_bytes([73; 16]).unwrap();
        assert!(matches!(
            write_hierarchy_asset(&path, id, 1, &source, 1),
            Err(PageReadError::Format(AssetPageError::Limit))
        ));
        assert!(!path.exists());
        assert_eq!(std::fs::read_dir(&temp.0).unwrap().count(), 0);
        let (m, bytes) = HierarchyManifest::prepare(id, 1, &source).unwrap();
        std::fs::write(temp.0.join(".interrupted.tmp"), &bytes[..30]).unwrap();
        assert!(HierarchyAssetReader::open(&path, m.reference()).is_err());
        let reference = write_hierarchy_asset(&path, id, 1, &source, 1024 * 1024).unwrap();
        assert_eq!(reference, m.reference());
        assert!(HierarchyAssetReader::open(&path, reference).is_ok());
        std::fs::write(&path, &bytes[..30]).unwrap();
        assert!(HierarchyAssetReader::open(&path, reference).is_err());
    }
}
