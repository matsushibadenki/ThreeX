//! Content-addressed hierarchy revisions. The manifest is the publication marker.
use crate::{
    asset_edit::AssetEdit, asset_pages::PageReadError, hierarchy_asset::HierarchyAssetReader,
};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};
use threex_core::{
    AssetRef,
    asset_pages::{AssetPageError, PageDescriptor, page_hash},
    hierarchy_asset::{HierarchyManifest, encode_page_manifest},
    lod_hierarchy::LodHierarchy,
};

static NEXT: AtomicU64 = AtomicU64::new(0);
pub(crate) const MANIFEST: &str = "manifest";
pub(crate) const TOMBSTONE: &str = ".collected";
const PAGES: &str = "pages";

pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut result = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(result, "{byte:02x}").unwrap();
    }
    result
}

pub(crate) fn page_file(revision: &Path, hash: [u8; 32]) -> PathBuf {
    revision
        .parent()
        .unwrap_or(Path::new("."))
        .join(PAGES)
        .join(hex(&hash))
}

pub(crate) fn read_blob(revision: &Path, page: PageDescriptor) -> Result<Vec<u8>, PageReadError> {
    let file = File::open(page_file(revision, page.hash))?;
    if file.metadata()?.len() != page.length {
        return Err(AssetPageError::Length.into());
    }
    let mut bytes = vec![0; page.length as usize];
    file.take(page.length).read_exact(&mut bytes)?;
    Ok(bytes)
}

pub(crate) struct Staged(pub(crate) PathBuf);
impl Drop for Staged {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub(crate) fn stage(directory: &Path, bytes: &[u8]) -> io::Result<Staged> {
    for _ in 0..32 {
        let path = directory.join(format!(
            ".stage-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                let staged = Staged(path);
                file.write_all(bytes)?;
                file.sync_all()?;
                return Ok(staged);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "asset staging names exhausted",
    ))
}

pub struct AssetRevisionStore {
    pub(crate) root: PathBuf,
}

impl AssetRevisionStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn for_document(root: &Path) -> Self {
        Self::new(root.join("assets"))
    }

    /// Authenticate the final marker, confirm root geometry is readable, and sync the
    /// publication directory before the Document journal can reference this revision.
    pub(crate) fn verify_published(&self, reference: AssetRef) -> Result<(), PageReadError> {
        let path = self.path(reference);
        if !path.is_dir() {
            return Err(AssetPageError::Format.into());
        }
        let mut reader = HierarchyAssetReader::open(&path, reference)?;
        reader.read_page(reference, 0)?;
        File::open(path)?.sync_all()?;
        Ok(())
    }

    pub fn path(&self, reference: AssetRef) -> PathBuf {
        self.root.join(format!(
            "{}-{}",
            hex(&reference.id().bytes()),
            reference.revision()
        ))
    }

    /// Publish a newer immutable revision. Existing revision markers are never replaced.
    pub fn publish(
        &self,
        reader: &mut HierarchyAssetReader,
        draft: AssetEdit,
        revision: u64,
        max_bytes: u64,
    ) -> Result<AssetRef, PageReadError> {
        self.publish_with(reader, draft, revision, max_bytes, |_| Ok(()))
    }

    /// Keep the new revision pinned from the start of publication through Document activation.
    pub fn publish_pinned(
        &self,
        reader: &mut HierarchyAssetReader,
        draft: AssetEdit,
        revision: u64,
        max_bytes: u64,
    ) -> Result<(AssetRef, crate::asset_gc::AssetRevisionLease), PageReadError> {
        let key =
            AssetRef::new(draft.source.id(), revision, [0; 32]).ok_or(AssetPageError::Format)?;
        let lease = self.lease(key)?;
        Ok((self.publish(reader, draft, revision, max_bytes)?, lease))
    }

    fn publish_with(
        &self,
        reader: &mut HierarchyAssetReader,
        draft: AssetEdit,
        revision: u64,
        max_bytes: u64,
        before_publish: impl FnOnce(AssetRef) -> io::Result<()>,
    ) -> Result<AssetRef, PageReadError> {
        let _gate = crate::asset_gc::publication_lock(&self.root)?;
        let source = reader.manifest().clone();
        if draft.source != source.reference()
            || revision <= draft.source.revision()
            || draft.replacements.is_empty()
        {
            return Err(AssetPageError::Format.into());
        }
        let mut nodes = source.hierarchy().nodes().to_vec();
        let mut parents = vec![None; nodes.len()];
        for (id, node) in nodes.iter().enumerate() {
            for &child in &node.children {
                parents[child] = Some(id as u32);
            }
        }
        for (&id, replacement) in &draft.replacements {
            let node = nodes.get_mut(id as usize).ok_or(AssetPageError::Format)?;
            if parents[id as usize].is_some_and(|parent| !draft.replacements.contains_key(&parent))
                || (!node.children.is_empty()
                    && !node
                        .children
                        .iter()
                        .any(|child| draft.replacements.contains_key(&(*child as u32))))
            {
                return Err(AssetPageError::Geometry.into());
            }
            node.error = replacement.error;
        }
        let tree = LodHierarchy::new(nodes, threex_core::hierarchy_asset::MAX_NODES)
            .map_err(|_| AssetPageError::Geometry)?;
        let pages = self.root.join(PAGES);
        fs::create_dir_all(&pages)?;
        let mut descriptors = Vec::new();
        let mut total = (threex_core::hierarchy_asset::HEADER_BYTES
            + tree.nodes().len() * threex_core::hierarchy_asset::NODE_BYTES)
            as u64;
        // At most one payload is materialized at once. Store the chunks before the marker.
        for (index, node) in tree.nodes().iter().enumerate() {
            let id = index as u32;
            if reader.shares_pages_with(&self.root) && !draft.replacements.contains_key(&id) {
                let descriptor = source.page(id).unwrap();
                total = total
                    .checked_add(descriptor.length)
                    .filter(|&n| n <= max_bytes)
                    .ok_or(AssetPageError::Limit)?;
                descriptors.push(descriptor);
                continue;
            }
            let (vertices, indices, bytes) = if let Some(replacement) = draft.replacements.get(&id)
            {
                let mesh = &replacement.mesh;
                let count = mesh.vertices.len().saturating_add(mesh.triangles.len());
                if count > (threex_core::asset_pages::MAX_PAGE_BYTES / 12) as usize {
                    return Err(AssetPageError::Limit.into());
                }
                let bytes = mesh
                    .vertices
                    .iter()
                    .flatten()
                    .flat_map(|x| x.to_le_bytes())
                    .chain(
                        mesh.triangles
                            .iter()
                            .flatten()
                            .flat_map(|i| i.to_le_bytes()),
                    )
                    .collect::<Vec<_>>();
                (
                    mesh.vertices.len() as u32,
                    mesh.triangles.len() as u32 * 3,
                    bytes,
                )
            } else {
                let page = reader.read_page(draft.source, id)?;
                let vertices = (page.vertex_bytes().len() / 12) as u32;
                let indices = (page.index_bytes().len() / 4) as u32;
                (
                    vertices,
                    indices,
                    [page.vertex_bytes(), page.index_bytes()].concat(),
                )
            };
            let length = bytes.len() as u64;
            total = total
                .checked_add(length)
                .filter(|&n| n <= max_bytes)
                .ok_or(AssetPageError::Limit)?;
            let hash = page_hash(&bytes);
            let descriptor = PageDescriptor {
                offset: 0,
                length,
                vertices,
                indices,
                error: node.error,
                hash,
            };
            let destination = pages.join(hex(&hash));
            if !destination.exists() {
                let staged = stage(&pages, &bytes)?;
                match fs::hard_link(&staged.0, &destination) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error.into()),
                }
            }
            descriptors.push(descriptor);
        }
        let (reference, bytes) =
            encode_page_manifest(draft.source.id(), revision, &tree, &descriptors)?;
        let manifest = HierarchyManifest::decode(&bytes, reference)?;
        let path = self.path(reference);
        for id in 0..descriptors.len() as u32 {
            let descriptor = manifest.page(id).unwrap();
            manifest.decode_page(id, read_blob(&path, descriptor)?)?;
        }
        File::open(&pages)?.sync_all()?;
        match fs::create_dir(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
        File::open(&self.root)?.sync_all()?;
        if path.join(TOMBSTONE).try_exists()? {
            return Err(io::Error::from(io::ErrorKind::AlreadyExists).into());
        }
        let staged = stage(&path, &bytes)?;
        before_publish(reference)?;
        fs::hard_link(&staged.0, path.join(MANIFEST))?;
        File::open(&path)?.sync_all()?;
        Ok(reference)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        asset_edit::{AssetEdit, PageMesh, PageReplacement},
        asset_pages::AssetReader,
        hierarchy_asset::write_hierarchy_asset,
    };
    use std::collections::BTreeMap;
    use threex_core::{
        AssetId,
        cluster_builder::SimplifiedClusters,
        lod_hierarchy::LodNode,
        simplify::{SimplifiedMesh, SimplifyStop},
    };

    #[test]
    fn revision_marker_is_atomic_and_unchanged_pages_share_storage() {
        let temp = crate::tests::Temp::new();
        let packed = temp.0.join("packed");
        let bounds = [0., 0., 0., 4., 1., 0.];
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
                        bounds,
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
        let id = AssetId::from_bytes([51; 16]).unwrap();
        let base = write_hierarchy_asset(&packed, id, 1, &source, 1 << 20).unwrap();
        let store = AssetRevisionStore::for_document(&temp.0);
        let draft = |reference, x: f32| {
            let left = vec![[x, 0., 0.], [1., 0., 0.], [0., 1., 0.]];
            let mut both = left.clone();
            both.extend_from_slice(&source.vertices[3..]);
            AssetEdit {
                source: reference,
                replacements: BTreeMap::from([
                    (
                        0,
                        PageReplacement {
                            mesh: PageMesh {
                                vertices: both,
                                triangles: vec![[0, 1, 2], [3, 4, 5]],
                            },
                            error: 0.,
                        },
                    ),
                    (
                        1,
                        PageReplacement {
                            mesh: PageMesh {
                                vertices: left,
                                triangles: vec![[0, 1, 2]],
                            },
                            error: 0.,
                        },
                    ),
                ]),
            }
        };
        let mut reader = HierarchyAssetReader::open(&packed, base).unwrap();
        let first = store
            .publish(&mut reader, draft(base, 0.125), 2, 1 << 20)
            .unwrap();
        let mut old = AssetReader::open(store.path(first), first).unwrap();
        let unchanged = old.manifest().page(2).unwrap();
        let old_payload = old.read_page(1).unwrap().vertex_bytes().to_vec();

        let mut document = threex_core::Document::new(192, 256 * 1024);
        let mut create = [0; 64];
        create[..4].copy_from_slice(&1u32.to_le_bytes());
        create[4..8].copy_from_slice(&1u32.to_le_bytes());
        document
            .commit(
                0,
                &[create, threex_core::asset_command(1, Some(first))].concat(),
            )
            .unwrap();
        crate::DocumentStore::new(&temp.0).save(&document).unwrap();
        let mut owner = crate::AutosaveDocument::open(crate::DocumentStore::new(&temp.0)).unwrap();
        let doc_revision = owner.document().revision();
        let document_id = owner.document().document_id().unwrap();
        let session_id = threex_core::SessionId::from_bytes([52; 16]).unwrap();
        let activate = |revision| crate::AssetRevisionRequest {
            protocol_version: 1,
            document_id,
            session_id,
            sequence: 1,
            expected_revision: doc_revision,
            entity: 1,
            revision,
        };
        let mut reader = HierarchyAssetReader::open(store.path(first), first).unwrap();
        let interrupted =
            store.publish_with(&mut reader, draft(first, 0.25), 3, 1 << 20, |candidate| {
                assert!(AssetReader::open(store.path(candidate), candidate).is_err());
                assert!(matches!(
                    owner.request_asset_revision(&activate(candidate)),
                    Err(crate::StorageError::AssetRevisionUnavailable)
                ));
                assert_eq!(owner.document().revision(), doc_revision);
                assert_eq!(owner.document().session_sequence(session_id), None);

                assert!(
                    AssetReader::open(store.path(first), first)
                        .unwrap()
                        .read_gpu_page(1)
                        .is_ok()
                );
                Err(io::Error::other("interrupted before publication"))
            });
        assert!(interrupted.is_err());

        let invalid = store.publish(&mut reader, draft(first, 9.), 3, 1 << 20);
        assert!(matches!(invalid, Err(PageReadError::Format(_))));
        let pending = store.root.join(format!("{}-3", hex(&id.bytes())));
        assert!(!pending.join(MANIFEST).exists());
        assert_eq!(old.read_page(1).unwrap().vertex_bytes(), old_payload);

        let next = store
            .publish(&mut reader, draft(first, 0.25), 3, 1 << 20)
            .unwrap();
        let mut new = AssetReader::open(store.path(next), next).unwrap();
        assert_eq!(new.manifest().page(2).unwrap().hash, unchanged.hash);
        assert_eq!(
            page_file(&store.path(next), unchanged.hash),
            page_file(&store.path(first), unchanged.hash)
        );
        assert_eq!(
            new.read_gpu_page(2).unwrap().vertex_bytes(),
            old.read_gpu_page(2).unwrap().vertex_bytes()
        );
        assert_ne!(new.read_page(1).unwrap().vertex_bytes(), old_payload);
        assert!(
            store
                .publish(&mut reader, draft(first, 0.5), 3, 1 << 20)
                .is_err()
        );
        assert!(AssetReader::open(store.path(next), next).is_ok());
        assert!(AssetReader::open(packed, base).is_ok());
        drop(old);
        drop(new);
        drop(reader);
        let request = activate(next);
        let receipt = owner.request_asset_revision(&request).unwrap();
        assert!(!receipt.replayed);
        assert_eq!(receipt.revision, doc_revision + 1);
        assert_eq!(
            owner.document().scene().object(1).unwrap().asset,
            Some(next)
        );
        drop(owner);
        OpenOptions::new()
            .append(true)
            .open(temp.0.join("autosave.txj"))
            .unwrap()
            .write_all(&[1, 0, 0])
            .unwrap();
        let mut reopened =
            crate::AutosaveDocument::open(crate::DocumentStore::new(&temp.0)).unwrap();
        assert_eq!(
            reopened.document().scene().object(1).unwrap().asset,
            Some(next)
        );
        assert_eq!(reopened.document().revision(), receipt.revision);
        assert!(reopened.request_asset_revision(&request).unwrap().replayed);
        assert_eq!(reopened.collect_asset_revisions([]).unwrap().revisions, 0);

        let history = |sequence, action| crate::ProtocolRequest {
            protocol_version: 1,
            document_id,
            session_id,
            sequence,
            action,
        };
        reopened
            .request(&history(
                2,
                crate::ProtocolAction::Undo {
                    expected_revision: receipt.revision,
                },
            ))
            .unwrap();
        assert_eq!(
            reopened.document().scene().object(1).unwrap().asset,
            Some(first)
        );
        assert!(reopened.request_asset_revision(&request).unwrap().replayed);
        assert_eq!(
            reopened.document().scene().object(1).unwrap().asset,
            Some(first)
        );
        assert_eq!(reopened.collect_asset_revisions([]).unwrap().revisions, 0);
        assert!(store.path(next).join(MANIFEST).exists());
        reopened
            .request(&history(
                3,
                crate::ProtocolAction::Redo {
                    expected_revision: receipt.revision + 1,
                },
            ))
            .unwrap();
        assert_eq!(
            reopened.document().scene().object(1).unwrap().asset,
            Some(next)
        );
        drop(reopened);

        let worker =
            crate::JournalWorker::start(crate::DocumentStore::new(&temp.0), Default::default())
                .unwrap();
        let reply = worker
            .client()
            .try_submit(crate::WorkerRequest {
                id: 1,
                action: crate::WorkerAction::ActivateAssetRevision(Box::new(request)),
            })
            .unwrap()
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
        assert!(matches!(
            reply.result,
            Ok(crate::WorkerOutcome::Protocol { replayed: true, .. })
        ));
        worker.shutdown().unwrap();

        // Evict the first revision from live history. Both the old checkpoint and
        // the journal anchor still refer to it.
        let mut packed_reader = HierarchyAssetReader::open(temp.0.join("packed"), base).unwrap();
        let live = store
            .publish(&mut packed_reader, draft(base, 0.375), 4, 1 << 20)
            .unwrap();
        let (job, lease) = store
            .publish_pinned(&mut packed_reader, draft(base, 0.5), 5, 1 << 20)
            .unwrap();
        let rendered = store
            .publish(&mut packed_reader, draft(base, 0.625), 6, 1 << 20)
            .unwrap();
        let dead = store
            .publish(&mut packed_reader, draft(base, 0.75), 7, 1 << 20)
            .unwrap();
        let dead_hash = AssetReader::open(store.path(dead), dead)
            .unwrap()
            .manifest()
            .page(1)
            .unwrap()
            .hash;

        let mut owner = crate::AutosaveDocument::open(crate::DocumentStore::new(&temp.0)).unwrap();
        let current = owner.document().revision();
        owner
            .commit(current, &threex_core::asset_command(1, Some(live)))
            .unwrap();
        assert!(!owner.document().retained_asset_revisions().contains(&first));
        drop(owner);

        use std::sync::Arc;
        use threex_renderer::native::{
            AcquireFailure, NativeSurfaces, SurfaceBackend, SurfaceFailure,
        };
        struct Rendering(AssetRef, Arc<std::sync::atomic::AtomicBool>);
        impl SurfaceBackend for Rendering {
            fn configure(&mut self, _: u32, _: u32) -> Result<(), SurfaceFailure> {
                Ok(())
            }
            fn draw(
                &mut self,
                _: &threex_core::Scene,
                _: &[f32; 16],
            ) -> Result<(), AcquireFailure> {
                Ok(())
            }
            fn asset_references(&self) -> Vec<AssetRef> {
                vec![self.0]
            }
            fn asset_page_bytes(&self) -> u64 {
                1
            }
            fn asset_retirement(&self) -> Option<Box<dyn Fn() -> bool + Send>> {
                let done = self.1.clone();
                Some(Box::new(move || done.load(Ordering::Acquire)))
            }
        }
        let surfaces = NativeSurfaces::default();
        let retired = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let handle = surfaces
            .attach(1, Box::new(Rendering(rendered, retired.clone())), 8, 8)
            .unwrap();
        surfaces.detach(handle).unwrap();
        let worker = crate::JournalWorker::start_with_surfaces(
            crate::DocumentStore::new(&temp.0),
            Default::default(),
            surfaces,
        )
        .unwrap();
        let collect = |id| {
            let reply = worker
                .client()
                .try_submit(crate::WorkerRequest {
                    id,
                    action: crate::WorkerAction::CollectAssetRevisions,
                })
                .unwrap()
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap();
            let crate::WorkerOutcome::CollectedAssets { report, .. } = reply.result.unwrap() else {
                panic!()
            };
            report
        };
        let report = collect(1);
        assert_eq!(report.revisions, 1);
        assert!(report.pages >= 2);
        assert!(!page_file(&store.path(dead), dead_hash).exists());
        for reference in [first, next, live, job, rendered] {
            assert!(
                AssetReader::open(store.path(reference), reference)
                    .unwrap()
                    .read_page(2)
                    .is_ok()
            );
        }
        assert!(AssetReader::open(store.path(dead), dead).is_err());
        assert!(
            store
                .publish(&mut packed_reader, draft(base, 0.75), 7, 1 << 20)
                .is_err()
        );

        drop(lease);
        retired.store(true, Ordering::Release);
        assert_eq!(collect(2).revisions, 2);
        assert_eq!(collect(3).revisions, 0);
        for reference in [first, next, live] {
            assert!(
                AssetReader::open(store.path(reference), reference)
                    .unwrap()
                    .read_gpu_page(2)
                    .is_ok()
            );
        }
        worker.shutdown().unwrap();
    }
}
