//! Fixed-capacity v1/v2 page residency and atomic LOD cuts, independent of GPU availability.
use crate::resource_handles::{ResourceHandle, ResourcePool};
use std::collections::BTreeMap;
use threex_core::{
    AssetJobGuard, AssetRef, Document,
    asset_pages::{AssetManifest, ValidatedPage},
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageFailure {
    Capacity,
    RootMissing,
    MissingReference,
    ReadFailed,
    InvalidPage,
    Stale,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageRequest {
    handle: ResourceHandle,
    reference: AssetRef,
    level: u32,
}
impl PageRequest {
    pub fn reference(self) -> AssetRef {
        self.reference
    }
    pub fn level(self) -> u32 {
        self.level
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageAdmission {
    Resident(ResourceHandle),
    Load(PageRequest),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lod {
    Detail,
    Root,
    BoundsProxy,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PageSelection {
    pub lod: Lod,
    pub handle: Option<ResourceHandle>,
    pub bounds: [f32; 6],
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PagePoolStatus {
    /// Total bytes charged to the pool, including resident and pending pages.
    pub reserved_bytes: u64,
    pub resident_bytes: u64,
    pub pending_pages: usize,
    pub resident_pages: usize,
}
struct Pending {
    guard: AssetJobGuard,
    request: PageRequest,
    bytes: u64,
}
struct Resident {
    handle: ResourceHandle,
    bytes: u64,
}
/// Per-instance CPU cut budget; zero is treated as root-only coverage.
#[derive(Clone, Copy, Debug)]
pub struct HierarchyCutBudget {
    pub max_visits: usize,
    pub max_draws: usize,
}
impl Default for HierarchyCutBudget {
    fn default() -> Self {
        Self {
            max_visits: 64,
            max_draws: 32,
        }
    }
}
/// Payload bytes (ready + pending) and slot count are bounded for this pool's lifetime.
/// Factory output must not exceed the validated page byte size (e.g. raw GPU vertex/u32 index buffers).
pub struct PagePool<T> {
    resources: ResourcePool<T>,
    pending: BTreeMap<ResourceHandle, Pending>,
    ready: BTreeMap<(AssetRef, u32), Resident>,
    document: Option<threex_core::DocumentId>,
    max_bytes: u64,
    used: u64,
    residency: u64,
}
impl<T> PagePool<T> {
    pub fn new(max_bytes: u64, max_pages: u32) -> Self {
        Self {
            resources: ResourcePool::new(max_pages),
            pending: BTreeMap::new(),
            ready: BTreeMap::new(),
            document: None,
            max_bytes,
            used: 0,
            residency: 0,
        }
    }
    pub(crate) fn resident_handle(&self, reference: AssetRef, page: u32) -> Option<ResourceHandle> {
        self.ready.get(&(reference, page)).map(|entry| entry.handle)
    }
    pub fn is_resident(&self, reference: AssetRef, page: u32) -> bool {
        self.ready.contains_key(&(reference, page))
    }
    pub fn residency_revision(&self) -> u64 {
        self.residency
    }
    fn changed(&mut self) {
        self.residency = self
            .residency
            .checked_add(1)
            .expect("residency revision exhausted");
    }
    pub fn get(&self, handle: ResourceHandle) -> Option<&T> {
        self.resources.get(handle)
    }
    pub fn status(&self) -> PagePoolStatus {
        PagePoolStatus {
            reserved_bytes: self.used,
            resident_bytes: self.ready.values().map(|r| r.bytes).sum(),
            pending_pages: self.pending.len(),
            resident_pages: self.ready.len(),
        }
    }
    fn discard(&mut self, handle: ResourceHandle) {
        if let Some(p) = self.pending.remove(&handle) {
            self.used -= p.bytes;
            self.resources.release(handle);
        }
    }
    pub fn begin(
        &mut self,
        document: &Document,
        entity: u32,
        manifest: &AssetManifest,
        level: u32,
    ) -> Result<PageAdmission, PageFailure> {
        self.begin_format(document, entity, manifest, level, false)
    }

    pub fn begin_format(
        &mut self,
        document: &Document,
        entity: u32,
        manifest: &AssetManifest,
        level: u32,
        compact: bool,
    ) -> Result<PageAdmission, PageFailure> {
        let id = document
            .document_id()
            .ok_or(PageFailure::MissingReference)?;
        if self.document.is_some_and(|old| old != id) {
            return Err(PageFailure::Stale);
        }
        // A changed Document never leaves old reservations consuming capacity indefinitely.
        let stale: Vec<_> = self
            .pending
            .iter()
            .filter_map(|(&h, p)| {
                (!document.accepts_asset_result(&p.guard, p.request.reference)).then_some(h)
            })
            .collect();
        for h in stale {
            self.discard(h);
        }
        let guard = document
            .asset_job_guard(entity)
            .ok_or(PageFailure::MissingReference)?;
        if guard.reference() != manifest.reference() {
            return Err(PageFailure::Stale);
        }
        let decoded_bytes = manifest
            .gpu_page_bytes(level, compact)
            .map_err(|_| PageFailure::InvalidPage)?;
        self.document = Some(id);
        let key = (manifest.reference(), level);
        if let Some(r) = self.ready.get(&key) {
            return Ok(PageAdmission::Resident(r.handle));
        }
        if level != 0 && !self.ready.contains_key(&(key.0, 0)) {
            return Err(PageFailure::RootMissing);
        }
        if let Some(p) = self
            .pending
            .values()
            .find(|p| (p.request.reference, p.request.level) == key)
        {
            return Ok(PageAdmission::Load(p.request));
        }
        if decoded_bytes > self.max_bytes.saturating_sub(self.used) {
            return Err(PageFailure::Capacity);
        }
        let handle = self.resources.reserve().ok_or(PageFailure::Capacity)?;
        let request = PageRequest {
            handle,
            reference: key.0,
            level,
        };
        self.used += decoded_bytes;
        self.pending.insert(
            handle,
            Pending {
                guard,
                request,
                bytes: decoded_bytes,
            },
        );
        Ok(PageAdmission::Load(request))
    }
    /// Completion is single-use. Failed/stale results release reservations before any factory call.
    pub fn complete(
        &mut self,
        document: &Document,
        request: PageRequest,
        result: Result<ValidatedPage, PageFailure>,
        create: impl FnOnce(ValidatedPage) -> T,
    ) -> Result<ResourceHandle, PageFailure> {
        if document.document_id() != self.document {
            return Err(PageFailure::Stale);
        }
        let Some(p) = self.pending.remove(&request.handle) else {
            return Err(PageFailure::Stale);
        };
        let valid =
            p.request == request && document.accepts_asset_result(&p.guard, request.reference);
        let page = result.and_then(|page| {
            if !valid {
                return Err(PageFailure::Stale);
            }
            if page.reference() != request.reference
                || page.level() != request.level
                || page.gpu_bytes() != p.bytes
            {
                return Err(PageFailure::InvalidPage);
            }
            Ok(page)
        });
        match page {
            Ok(page) => {
                let value = create(page);
                self.resources
                    .publish(request.handle, value)
                    .unwrap_or_else(|_| unreachable!("private pending reservation"));
                self.ready.insert(
                    (request.reference, request.level),
                    Resident {
                        handle: request.handle,
                        bytes: p.bytes,
                    },
                );
                self.changed();
                Ok(request.handle)
            }
            Err(error) => {
                self.used -= p.bytes;
                self.resources.release(request.handle);
                Err(if valid { error } else { PageFailure::Stale })
            }
        }
    }
    pub fn cancel(&mut self, request: PageRequest) -> bool {
        if !self
            .pending
            .get(&request.handle)
            .is_some_and(|p| p.request == request)
        {
            return false;
        }
        self.discard(request.handle);
        true
    }
    /// Detail is a whole-asset replacement. Root stays pinned until the asset is explicitly released.
    pub(crate) fn select_hierarchy(
        &self,
        manifest: &AssetManifest,
        hierarchy: &threex_core::lod_hierarchy::LodHierarchy,
        want_detail: bool,
    ) -> PageSelection {
        let node = hierarchy.select_one(
            3,
            |_, _| want_detail,
            |page| self.ready.contains_key(&(manifest.reference(), page)),
        );
        let level = node.map(|n| hierarchy.nodes()[n].page);
        PageSelection {
            lod: match level {
                Some(0) => Lod::Root,
                Some(_) => Lod::Detail,
                None => Lod::BoundsProxy,
            },
            handle: level.and_then(|level| {
                self.ready
                    .get(&(manifest.reference(), level))
                    .map(|r| r.handle)
            }),
            bounds: manifest.bounds(),
        }
    }
    pub fn select(&self, manifest: &AssetManifest, want_detail: bool) -> PageSelection {
        if let Some(h) = manifest.hierarchy() {
            return self.select_hierarchy(manifest, h, want_detail);
        }
        for (level, lod) in [(1, Lod::Detail), (0, Lod::Root)] {
            if level == 1 && !want_detail {
                continue;
            }
            if let Some(r) = self.ready.get(&(manifest.reference(), level)) {
                return PageSelection {
                    lod,
                    handle: Some(r.handle),
                    bounds: manifest.bounds(),
                };
            }
        }
        PageSelection {
            lod: Lod::BoundsProxy,
            handle: None,
            bounds: manifest.bounds(),
        }
    }
    /// Retain the root; remove all finer hierarchy pages and reservations.
    pub fn evict_detail(&mut self, reference: AssetRef) {
        let pending: Vec<_> = self
            .pending
            .iter()
            .filter_map(|(&h, p)| {
                (p.request.reference == reference && p.request.level != 0).then_some(h)
            })
            .collect();
        for h in pending {
            self.discard(h);
        }
        let keys: Vec<_> = self
            .ready
            .keys()
            .filter(|&&(r, n)| r == reference && n != 0)
            .copied()
            .collect();
        for key in keys {
            self.changed();
            let page = self.ready.remove(&key).unwrap();
            self.used -= page.bytes;
            self.resources.release(page.handle);
        }
    }
    /// Resident-only atomic coverage cut. Root/proxy remains available when
    /// children are missing or the per-instance visit/draw budget is exhausted.
    pub fn select_cut(
        &self,
        manifest: &AssetManifest,
        budget: HierarchyCutBudget,
        refine: impl FnMut(usize, &threex_core::lod_hierarchy::LodNode) -> bool,
    ) -> Vec<PageSelection> {
        self.select_cut_counted(manifest, budget, refine).0
    }
    /// Returns actual hierarchy visits so a caller can share work across a view.
    /// Zero visits uses the constant-time resident root/proxy fallback.
    pub fn select_cut_counted(
        &self,
        manifest: &AssetManifest,
        budget: HierarchyCutBudget,
        refine: impl FnMut(usize, &threex_core::lod_hierarchy::LodNode) -> bool,
    ) -> (Vec<PageSelection>, usize) {
        let Some(h) = manifest.hierarchy() else {
            return (vec![self.select(manifest, false)], 0);
        };
        if budget.max_visits == 0 {
            return (vec![self.select(manifest, false)], 0);
        }
        let cut = h.select(budget.max_visits, budget.max_draws.max(1), refine, |page| {
            self.ready.contains_key(&(manifest.reference(), page))
        });
        if cut.nodes.is_empty() {
            return (
                vec![PageSelection {
                    lod: Lod::BoundsProxy,
                    handle: None,
                    bounds: manifest.bounds(),
                }],
                cut.visited,
            );
        }
        let selected = cut
            .nodes
            .into_iter()
            .map(|i| {
                let n = &h.nodes()[i];
                PageSelection {
                    lod: if i == 0 { Lod::Root } else { Lod::Detail },
                    handle: Some(self.ready[&(manifest.reference(), n.page)].handle),
                    bounds: n.bounds,
                }
            })
            .collect();
        (selected, cut.visited)
    }
    pub fn release_asset(&mut self, reference: AssetRef) {
        self.evict_detail(reference);
        let handles: Vec<_> = self
            .pending
            .iter()
            .filter_map(|(&h, p)| (p.request.reference == reference).then_some(h))
            .collect();
        for h in handles {
            self.discard(h);
        }
        if let Some(r) = self.ready.remove(&(reference, 0)) {
            self.changed();
            self.used -= r.bytes;
            self.resources.release(r.handle);
        }
    }
    pub fn clear(&mut self) {
        self.changed();
        self.resources.clear();
        self.pending.clear();
        self.ready.clear();
        self.used = 0;
        self.document = None;
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use threex_core::{
        AssetId, DocumentId, asset_command,
        asset_pages::{DESCRIPTOR_BYTES, HEADER_BYTES, PageDescriptor, page_hash},
    };
    pub(crate) fn fixture() -> (AssetManifest, [Vec<u8>; 2]) {
        let vertices = [
            [[0f32, 0., 0.], [1., 0., 0.], [0., 1., 0.]].to_vec(),
            vec![
                [0., 0., 0.],
                [1., 0., 0.],
                [0., 1., 0.],
                [0.5, 0., 0.],
                [0.5, 0.5, 0.],
                [0., 0.5, 0.],
            ],
        ];
        let indices = [vec![0u32, 1, 2], vec![0, 3, 5, 3, 1, 4, 5, 4, 2, 3, 4, 5]];
        let payload: [Vec<u8>; 2] = std::array::from_fn(|i| {
            let mut b = Vec::new();
            for v in &vertices[i] {
                for x in v {
                    b.extend(x.to_le_bytes());
                }
            }
            for x in &indices[i] {
                b.extend(x.to_le_bytes());
            }
            b
        });
        let mut offset = (HEADER_BYTES + 2 * DESCRIPTOR_BYTES) as u64;
        let pages: Vec<_> = (0..2)
            .map(|i| {
                let p = PageDescriptor {
                    offset,
                    length: payload[i].len() as u64,
                    vertices: vertices[i].len() as u32,
                    indices: indices[i].len() as u32,
                    error: if i == 0 { 1. } else { 0. },
                    hash: page_hash(&payload[i]),
                };
                offset += p.length;
                p
            })
            .collect();
        let (reference, bytes) = AssetManifest::encode(
            AssetId::from_bytes([1; 16]).unwrap(),
            1,
            [0., 0., 0., 1., 1., 0.],
            offset,
            &pages,
        )
        .unwrap();
        (AssetManifest::decode(&bytes, reference).unwrap(), payload)
    }
    pub(crate) fn document(reference: AssetRef) -> Document {
        let mut d = Document::default();
        d.bind_document_id(DocumentId::from_bytes([2; 16]).unwrap())
            .unwrap();
        let mut create = [0u8; 64];
        create[..4].copy_from_slice(&1u32.to_le_bytes());
        create[4..8].copy_from_slice(&1u32.to_le_bytes());
        let mut update = create;
        update[..4].copy_from_slice(&2u32.to_le_bytes());
        for at in [32, 36, 40, 44, 48, 52] {
            update[at..at + 4].copy_from_slice(&1f32.to_le_bytes());
        }
        update[56..60].copy_from_slice(&7u32.to_le_bytes());
        d.commit(
            0,
            &[create, update, asset_command(1, Some(reference))].concat(),
        )
        .unwrap();
        d
    }
    fn load<T>(pool: &mut PagePool<T>, d: &Document, m: &AssetManifest, level: u32) -> PageRequest {
        let PageAdmission::Load(r) = pool.begin(d, 1, m, level).unwrap() else {
            panic!()
        };
        r
    }
    #[test]
    fn reservations_count_root_capacity_failures_and_proxy_fallback() {
        let (m, payload) = fixture();
        let d = document(m.reference());
        for (bytes, pages) in [(0, 2), (1000, 0), (47, 2)] {
            let mut pool = PagePool::<ValidatedPage>::new(bytes, pages);
            assert_eq!(pool.begin(&d, 1, &m, 0), Err(PageFailure::Capacity));
            assert_eq!(pool.select(&m, true).lod, Lod::BoundsProxy);
            assert_eq!(pool.select(&m, true).bounds, m.bounds());
            assert_eq!(pool.status().reserved_bytes, 0);
        }
        let mut pool = PagePool::new(48, 2);
        assert_eq!(pool.begin(&d, 1, &m, 1), Err(PageFailure::RootMissing));
        let request = load(&mut pool, &d, &m, 0);
        assert_eq!(pool.begin(&d, 1, &m, 0), Ok(PageAdmission::Load(request)));
        assert_eq!(pool.status().pending_pages, 1);
        assert_eq!(pool.status().reserved_bytes, 48);
        assert_eq!(
            pool.complete(&d, request, Err(PageFailure::ReadFailed), |p| p),
            Err(PageFailure::ReadFailed)
        );
        assert_eq!(pool.status().reserved_bytes, 0);
        let retry = load(&mut pool, &d, &m, 0);
        let handle = pool
            .complete(
                &d,
                retry,
                Ok(m.decode_page(0, payload[0].clone()).unwrap()),
                |p| p,
            )
            .unwrap();
        assert_eq!(pool.select(&m, true).handle, Some(handle));
        assert_eq!(pool.select(&m, true).lod, Lod::Root);
        assert_eq!(pool.begin(&d, 1, &m, 1), Err(PageFailure::Capacity));
        assert_eq!(pool.status().resident_bytes, 48);
        let mut count_pool = PagePool::new(1000, 1);
        let r = load(&mut count_pool, &d, &m, 0);
        count_pool
            .complete(
                &d,
                r,
                Ok(m.decode_page(0, payload[0].clone()).unwrap()),
                |p| p,
            )
            .unwrap();
        assert_eq!(count_pool.begin(&d, 1, &m, 1), Err(PageFailure::Capacity));
    }
    #[test]
    fn root_detail_release_reuse_and_stale_async_results() {
        let (m, payload) = fixture();
        let mut d = document(m.reference());
        let mut pool = PagePool::new(168, 2);
        let cancelled = load(&mut pool, &d, &m, 0);
        assert!(pool.cancel(cancelled));
        let root_request = load(&mut pool, &d, &m, 0);
        assert_eq!(
            pool.complete(
                &d,
                cancelled,
                Ok(m.decode_page(0, payload[0].clone()).unwrap()),
                |_| panic!("stale factory")
            ),
            Err(PageFailure::Stale)
        );
        let root = pool
            .complete(
                &d,
                root_request,
                Ok(m.decode_page(0, payload[0].clone()).unwrap()),
                |p| p,
            )
            .unwrap();
        assert_eq!(pool.begin(&d, 1, &m, 0), Ok(PageAdmission::Resident(root)));
        let request = load(&mut pool, &d, &m, 1);
        assert_eq!(pool.select(&m, true).lod, Lod::Root);
        assert_eq!(pool.status().reserved_bytes, 168);
        assert_eq!(
            pool.complete(&d, request, Err(PageFailure::ReadFailed), |_| panic!(
                "failure factory"
            )),
            Err(PageFailure::ReadFailed)
        );
        assert_eq!(pool.select(&m, true).lod, Lod::Root);
        let request = load(&mut pool, &d, &m, 1);
        let detail = pool
            .complete(
                &d,
                request,
                Ok(m.decode_page(1, payload[1].clone()).unwrap()),
                |p| p,
            )
            .unwrap();
        assert_eq!(pool.select(&m, true).handle, Some(detail));
        assert_eq!(pool.select(&m, false).handle, Some(root));
        assert_eq!(
            pool.complete(
                &d,
                request,
                Ok(m.decode_page(1, payload[1].clone()).unwrap()),
                |_| panic!("duplicate factory")
            ),
            Err(PageFailure::Stale)
        );
        pool.evict_detail(m.reference());
        assert!(pool.get(detail).is_none());
        assert!(pool.get(root).is_some());
        let stale = load(&mut pool, &d, &m, 1);
        d.commit(1, &asset_command(1, None)).unwrap();
        d.undo(2).unwrap();
        assert_eq!(
            pool.complete(
                &d,
                stale,
                Ok(m.decode_page(1, payload[1].clone()).unwrap()),
                |_| panic!("ABA factory")
            ),
            Err(PageFailure::Stale)
        );
        let fresh = load(&mut pool, &d, &m, 1);
        let restored = Document::from_checkpoint(&d.checkpoint().unwrap()).unwrap();
        assert_eq!(
            pool.complete(
                &restored,
                fresh,
                Ok(m.decode_page(1, payload[1].clone()).unwrap()),
                |_| panic!("restart factory")
            ),
            Err(PageFailure::Stale)
        );
        let pending = load(&mut pool, &restored, &m, 1);
        pool.clear();
        assert!(pool.get(root).is_none());
        assert_eq!(
            pool.complete(
                &restored,
                pending,
                Err(PageFailure::ReadFailed),
                |_| panic!()
            ),
            Err(PageFailure::Stale)
        );
        let next = load(&mut pool, &restored, &m, 0);
        let root2 = pool
            .complete(
                &restored,
                next,
                Ok(m.decode_page(0, payload[0].clone()).unwrap()),
                |p| p,
            )
            .unwrap();
        assert_ne!(root, root2);
        pool.release_asset(m.reference());
        assert!(pool.get(root2).is_none());
        assert_eq!(pool.status().reserved_bytes, 0);
    }
    #[test]
    fn page_lifecycle_preserves_sparse_instances_and_cached_gather_indices() {
        use crate::{
            batching::GeometryBatches,
            gather::{PlanCache, Prepared},
        };
        let (m, payload) = fixture();
        let mut d = document(m.reference());
        let mut commands = Vec::new();
        for id in 2..=1200u32 {
            let mut create = [0; 64];
            create[..4].copy_from_slice(&1u32.to_le_bytes());
            create[4..8].copy_from_slice(&id.to_le_bytes());
            commands.extend(create);
        }
        d.commit(1, &commands).unwrap();
        commands.clear();
        for id in 1..=1200u32 {
            let mut update = [0; 64];
            update[..4].copy_from_slice(&2u32.to_le_bytes());
            update[4..8].copy_from_slice(&id.to_le_bytes());
            for at in [32, 36, 40, 44, 48, 52] {
                update[at..at + 4].copy_from_slice(&1f32.to_le_bytes());
            }
            update[56..60].copy_from_slice(&(3 | ((id % 3) << 2)).to_le_bytes());
            commands.extend(update);
        }
        d.commit(2, &commands).unwrap();
        let stamp = d.scene().stamp();
        let mut batches = GeometryBatches::default();
        batches.sync(d.scene().instances(), std::iter::once(0..1200));
        let revision = batches.revision(1);
        let mut views = AssetDrawLayout::default();
        assert!(views.sync(d.scene(), &batches, true, false, |r| r == m.reference()));
        assert_eq!(
            views.draws[&m.reference()]
                .iter()
                .flat_map(|r| r.clone())
                .collect::<Vec<_>>(),
            vec![0]
        );
        let (kind, offset) = batches.bank_slot(0);
        assert!(views.excluded[kind].contains(&offset));
        let mut plans = PlanCache::default();
        let limits = wgpu::Limits {
            max_storage_buffer_binding_size: 2560,
            ..Default::default()
        };
        assert!(matches!(
            plans.prepare(&limits, [100000, 100000], &batches, 1, true),
            Prepared::Gather { upload: true, .. }
        ));
        let mut pool = PagePool::new(168, 2);
        let root = load(&mut pool, &d, &m, 0);
        pool.complete(
            &d,
            root,
            Ok(m.decode_page(0, payload[0].clone()).unwrap()),
            |p| p,
        )
        .unwrap();
        let detail = load(&mut pool, &d, &m, 1);
        pool.complete(&d, detail, Err(PageFailure::ReadFailed), |p| p)
            .unwrap_err();
        batches.sync(
            d.scene().instances(),
            d.scene().instance_updates_since(Some(&stamp), false).ranges,
        );
        assert_eq!(batches.revision(1), revision);
        assert_eq!(batches.transfer_count(1, false), 0);
        assert!(!views.sync(d.scene(), &batches, true, false, |_| true));
        assert!(matches!(
            plans.prepare(&limits, [100000, 100000], &batches, 1, true),
            Prepared::Gather { upload: false, .. }
        ));
        let mut rgb = commands[..64].to_vec();
        rgb[44..48].copy_from_slice(&0.5f32.to_le_bytes());
        d.commit(3, &rgb).unwrap();
        let ranges = d.scene().instance_updates_since(Some(&stamp), false).ranges;
        assert_eq!(ranges.len(), 1);
        batches.sync(d.scene().instances(), ranges);
        assert_eq!(batches.transfer_count(1, false), 1);
        assert!(!views.sync(d.scene(), &batches, true, false, |_| true));
        assert_eq!(batches.revision(1), revision);
        assert!(matches!(
            plans.prepare(&limits, [100000, 100000], &batches, 1, false),
            Prepared::Copies(_)
        ));
        assert!(matches!(
            plans.prepare(&limits, [100000, 100000], &batches, 1, true),
            Prepared::Gather { upload: false, .. }
        ));
        rgb[56..60].copy_from_slice(&11u32.to_le_bytes());
        let prior = d.scene().stamp();
        d.commit(4, &rgb).unwrap();
        batches.sync(
            d.scene().instances(),
            d.scene().instance_updates_since(Some(&prior), false).ranges,
        );
        assert!(views.sync(d.scene(), &batches, true, false, |_| true));
        let (kind, offset) = batches.bank_slot(0);
        assert_eq!(kind, 2);
        assert!(views.excluded[2].contains(&offset));
        rgb[56..60].copy_from_slice(&10u32.to_le_bytes());
        let prior = d.scene().stamp();
        d.commit(5, &rgb).unwrap();
        batches.sync(
            d.scene().instances(),
            d.scene().instance_updates_since(Some(&prior), false).ranges,
        );
        assert!(views.sync(d.scene(), &batches, true, false, |_| true));
        assert!(views.draws.is_empty());
        rgb[56..60].copy_from_slice(&11u32.to_le_bytes());
        let prior = d.scene().stamp();
        d.commit(6, &rgb).unwrap();
        batches.sync(
            d.scene().instances(),
            d.scene().instance_updates_since(Some(&prior), false).ranges,
        );
        assert!(views.sync(d.scene(), &batches, true, false, |_| true));
        let source = d.scene().instance_index(1).unwrap();
        assert_eq!(
            views.draws[&m.reference()]
                .iter()
                .flat_map(|r| r.clone())
                .collect::<Vec<_>>(),
            vec![source as u32]
        );
    }
    #[test]
    fn exclusion_ranges_and_foreign_document_do_not_duplicate_or_steal_slots() {
        use std::collections::BTreeSet;
        for excluded in [
            BTreeSet::new(),
            BTreeSet::from([0, 2, 4, 9]),
            (0..10).collect(),
        ] {
            for range in [0..10, 1..4, 4..4, 9..10] {
                let expected: Vec<_> = range.clone().filter(|i| !excluded.contains(i)).collect();
                let actual: Vec<_> = primitive_ranges(range, &excluded).flatten().collect();
                assert_eq!(actual, expected);
            }
        }
        let (m, payload) = fixture();
        let d = document(m.reference());
        let mut other = Document::default();
        other
            .bind_document_id(DocumentId::from_bytes([7; 16]).unwrap())
            .unwrap();
        let mut pool = PagePool::new(48, 1);
        let request = load(&mut pool, &d, &m, 0);
        assert_eq!(pool.begin(&other, 1, &m, 0), Err(PageFailure::Stale));
        assert_eq!(pool.status().pending_pages, 1);
        assert_eq!(
            pool.complete(
                &other,
                request,
                Err(PageFailure::ReadFailed),
                |_| -> ValidatedPage { panic!() }
            ),
            Err(PageFailure::Stale)
        );
        assert_eq!(pool.status().pending_pages, 1);
        assert_eq!(
            pool.complete(
                &d,
                request,
                Ok(m.decode_page(1, payload[1].clone()).unwrap()),
                |_| -> ValidatedPage { panic!("wrong level factory") }
            ),
            Err(PageFailure::InvalidPage)
        );
        assert_eq!(pool.status().reserved_bytes, 0);
        let request = load(&mut pool, &d, &m, 0);
        pool.complete(
            &d,
            request,
            Ok(m.decode_page(0, payload[0].clone()).unwrap()),
            |p| p,
        )
        .unwrap();
    }
}

/// Split primitive draw ranges around asset overrides, without scanning Instance payloads.
pub(crate) fn primitive_ranges(
    range: std::ops::Range<u32>,
    excluded: &std::collections::BTreeSet<u32>,
) -> impl Iterator<Item = std::ops::Range<u32>> + '_ {
    let mut at = range.start;
    let mut skip = excluded.range(range.clone());
    std::iter::from_fn(move || {
        for &offset in skip.by_ref() {
            let start = at;
            at = offset + 1;
            if start < offset {
                return Some(start..offset);
            }
        }
        let start = at;
        at = range.end;
        (start < range.end).then_some(start..range.end)
    })
}

#[derive(Default)]
pub(crate) struct AssetDrawLayout {
    pub draws: BTreeMap<AssetRef, Vec<std::ops::Range<u32>>>,
    pub excluded: [std::collections::BTreeSet<u32>; 3],
    key: Option<(threex_core::SceneStamp, [u64; 3], bool)>,
}
impl AssetDrawLayout {
    pub fn sync(
        &mut self,
        scene: &threex_core::Scene,
        batches: &crate::batching::GeometryBatches,
        banked: bool,
        dirty: bool,
        registered: impl Fn(AssetRef) -> bool,
    ) -> bool {
        let key = (
            scene.asset_layout_stamp(),
            std::array::from_fn(|k| batches.revision(k)),
            banked,
        );
        if !dirty && self.key.as_ref() == Some(&key) {
            return false;
        }
        self.draws.clear();
        self.excluded
            .iter_mut()
            .for_each(std::collections::BTreeSet::clear);
        let mut groups = BTreeMap::<AssetRef, std::collections::BTreeSet<u32>>::new();
        for (reference, index) in scene.asset_instances() {
            if !registered(reference) {
                continue;
            }
            let (kind, offset) = batches.bank_slot(index);
            self.excluded[kind].insert(if banked { offset } else { index as u32 });
            groups.entry(reference).or_default().insert(index as u32);
        }
        for (reference, indices) in groups {
            let mut ranges: Vec<std::ops::Range<u32>> = Vec::new();
            for index in indices {
                if let Some(last) = ranges.last_mut()
                    && last.end == index
                {
                    last.end += 1;
                } else {
                    ranges.push(index..index + 1);
                }
            }
            self.draws.insert(reference, ranges);
        }
        self.key = Some(key);
        true
    }
}

#[cfg(test)]
mod generated_parent_tests {
    use super::*;
    use crate::{
        batching::GeometryBatches,
        gather::{PlanCache, Prepared},
    };
    use threex_core::{
        AssetId,
        asset_pages::{DESCRIPTOR_BYTES, HEADER_BYTES, PageDescriptor, page_hash},
        cluster_builder::{ClusterBudget, ParentGeometryBudget, SimplifiedClusters},
        lod_hierarchy::LodHierarchy,
        simplify::SimplifyBudget,
    };
    #[test]
    fn generated_parent_roundtrip_keeps_fallback_sparse_uploads_and_resident_gather_indices() {
        let vertices = [
            [-0.5, -0.5, 0.],
            [0.5, -0.5, 0.],
            [0.5, 0.5, 0.],
            [-0.5, 0.5, 0.],
            [0., 0., 0.1],
        ];
        let triangles = [[0, 1, 4], [1, 2, 4], [2, 3, 4], [3, 0, 4]];
        let parents = SimplifiedClusters::build(
            &vertices,
            &triangles,
            &[],
            ClusterBudget {
                leaf_triangles: 2,
                max_triangles: 4,
                max_nodes: 3,
            },
            ParentGeometryBudget {
                simplify: SimplifyBudget {
                    target_triangles: 2,
                    max_error: 1.,
                    max_attempts: 32,
                    max_input_triangles: 4,
                },
                max_source_vertices: 5,
                max_stored_triangles: 8,
                max_total_attempts: 32,
            },
        )
        .unwrap();
        assert_eq!(parents.meshes[0].triangles.len(), 2);
        let payload: Vec<Vec<u8>> = [parents.meshes[0].triangles.as_slice(), triangles.as_slice()]
            .into_iter()
            .map(|triangles| {
                let mut bytes = Vec::new();
                for v in &vertices {
                    for x in v {
                        bytes.extend(x.to_le_bytes());
                    }
                }
                for t in triangles {
                    for i in t {
                        bytes.extend(i.to_le_bytes());
                    }
                }
                bytes
            })
            .collect();
        let mut offset = (HEADER_BYTES + 2 * DESCRIPTOR_BYTES) as u64;
        let pages: Vec<_> = (0..2)
            .map(|i| {
                let p = PageDescriptor {
                    offset,
                    length: payload[i].len() as u64,
                    vertices: 5,
                    indices: if i == 0 { 6 } else { 12 },
                    error: if i == 0 {
                        parents.hierarchy.nodes()[0].error
                    } else {
                        0.
                    },
                    hash: page_hash(&payload[i]),
                };
                offset += p.length;
                p
            })
            .collect();
        let (reference, encoded) = AssetManifest::encode(
            AssetId::from_bytes([25; 16]).unwrap(),
            1,
            parents.hierarchy.nodes()[0].bounds,
            offset,
            &pages,
        )
        .unwrap();
        let manifest = AssetManifest::decode(&encoded, reference).unwrap();
        let hierarchy = LodHierarchy::from_manifest(&manifest);
        let document = tests::document(reference);
        let mut data = vec![document.scene().instances()[0]; 1200];
        for (i, item) in data.iter_mut().enumerate() {
            item.color[3] = (1 + i % 3) as f32;
        }
        let mut batches = GeometryBatches::default();
        batches.sync(&data, std::iter::once(0..data.len()));
        let revision = batches.revision(0);
        let mut cache = PlanCache::default();
        let limits = wgpu::Limits {
            max_storage_buffer_binding_size: 2560,
            ..Default::default()
        };
        assert!(matches!(
            cache.prepare(&limits, [100000, 100000], &batches, 0, true),
            Prepared::Gather { upload: true, .. }
        ));
        let mut pool = PagePool::new(offset, 2);
        assert_eq!(
            pool.select_hierarchy(&manifest, &hierarchy, true).lod,
            Lod::BoundsProxy
        );
        let PageAdmission::Load(root) = pool.begin(&document, 1, &manifest, 0).unwrap() else {
            panic!()
        };
        pool.complete(
            &document,
            root,
            Ok(manifest.decode_page(0, payload[0].clone()).unwrap()),
            |p| p,
        )
        .unwrap();
        assert_eq!(
            pool.select_hierarchy(&manifest, &hierarchy, true).lod,
            Lod::Root
        );
        let PageAdmission::Load(detail) = pool.begin(&document, 1, &manifest, 1).unwrap() else {
            panic!()
        };
        pool.complete(&document, detail, Err(PageFailure::ReadFailed), |p| p)
            .unwrap_err();
        assert_eq!(
            pool.select_hierarchy(&manifest, &hierarchy, true).lod,
            Lod::Root
        );
        let PageAdmission::Load(detail) = pool.begin(&document, 1, &manifest, 1).unwrap() else {
            panic!()
        };
        pool.complete(
            &document,
            detail,
            Ok(manifest.decode_page(1, payload[1].clone()).unwrap()),
            |p| p,
        )
        .unwrap();
        assert_eq!(
            pool.select_hierarchy(&manifest, &hierarchy, true).lod,
            Lod::Detail
        );
        assert_eq!(
            pool.select_hierarchy(&manifest, &hierarchy, false).lod,
            Lod::Root
        );
        pool.evict_detail(reference);
        assert_eq!(
            pool.select_hierarchy(&manifest, &hierarchy, true).lod,
            Lod::Root
        );
        batches.sync(&data, std::iter::empty());
        assert_eq!(batches.transfer_count(0, false), 0);
        assert!(matches!(
            cache.prepare(&limits, [100000, 100000], &batches, 0, true),
            Prepared::Gather { upload: false, .. }
        ));
        data[0].color[0] = 0.25;
        batches.sync(&data, std::iter::once(0..1));
        assert_eq!(batches.revision(0), revision);
        assert_eq!(batches.transfer_count(0, false), 1);
        assert!(matches!(
            cache.prepare(&limits, [100000, 100000], &batches, 0, true),
            Prepared::Gather { upload: false, .. }
        ));
        pool.release_asset(reference);
        assert_eq!(
            pool.select_hierarchy(&manifest, &hierarchy, true).lod,
            Lod::BoundsProxy
        );
        let mut empty = PagePool::<ValidatedPage>::new(0, 0);
        assert_eq!(
            empty.begin(&document, 1, &manifest, 0),
            Err(PageFailure::Capacity)
        );
    }
}

#[cfg(test)]
pub(crate) mod hierarchy_tests {
    use super::*;
    use threex_core::{
        AssetId,
        cluster_builder::{ClusterBudget, ParentGeometryBudget, SimplifiedClusters},
        hierarchy_asset::{HierarchyManifest, encode_page},
        simplify::SimplifyBudget,
    };
    pub(crate) fn fixture() -> (AssetManifest, Vec<Vec<u8>>) {
        fixture_format(2, false)
    }
    pub(crate) fn fixture_with_leaf_size(leaf_triangles: usize) -> (AssetManifest, Vec<Vec<u8>>) {
        fixture_format(leaf_triangles, false)
    }
    pub(crate) fn fixture_format(
        leaf_triangles: usize,
        quantized: bool,
    ) -> (AssetManifest, Vec<Vec<u8>>) {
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
        let source = SimplifiedClusters::build(
            &v,
            &t,
            &[],
            ClusterBudget {
                leaf_triangles,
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
        .unwrap();
        let id = AssetId::from_bytes([81; 16]).unwrap();
        let (m, bytes) = if quantized {
            HierarchyManifest::prepare_quantized(id, 1, &source)
        } else {
            HierarchyManifest::prepare(id, 1, &source)
        }
        .unwrap();
        let payload = (0..source.hierarchy.nodes().len() as u32)
            .map(|n| {
                if quantized {
                    threex_core::hierarchy_asset::encode_quantized_page(&source, n)
                        .unwrap()
                        .1
                } else {
                    encode_page(&source, n).unwrap().1
                }
            })
            .collect();
        (
            AssetManifest::decode(&bytes, m.reference()).unwrap(),
            payload,
        )
    }
    #[test]
    fn partial_residency_budget_eviction_and_sparse_gather_keep_atomic_coverage() {
        use crate::{
            batching::GeometryBatches,
            gather::{PlanCache, Prepared},
        };
        let (m, bytes) = fixture();
        let mut d = tests::document(m.reference());
        let mut pool = PagePool::new(1024 * 1024, 16);
        let mut data = vec![d.scene().instances()[0]; 1200];
        for (i, v) in data.iter_mut().enumerate() {
            v.color[3] = (1 + i % 3) as f32;
        }
        let mut batches = GeometryBatches::default();
        batches.sync(&data, std::iter::once(0..1200));
        let revision = batches.revision(0);
        let limits = wgpu::Limits {
            max_storage_buffer_binding_size: 2560,
            ..Default::default()
        };
        let mut cache = PlanCache::default();
        assert!(matches!(
            cache.prepare(&limits, [100000, 100000], &batches, 0, true),
            Prepared::Gather { upload: true, .. }
        ));
        assert_eq!(
            pool.select_cut(&m, HierarchyCutBudget::default(), |_, _| true)[0].lod,
            Lod::BoundsProxy
        );
        for (at, n) in [0u32, 1, 4, 2, 3, 5, 6].into_iter().enumerate() {
            let PageAdmission::Load(r) = pool.begin(&d, 1, &m, n).unwrap() else {
                panic!()
            };
            pool.complete(
                &d,
                r,
                Ok(m.decode_page(n, bytes[n as usize].clone()).unwrap()),
                |p| p,
            )
            .unwrap();
            let cut = pool.select_cut(&m, HierarchyCutBudget::default(), |_, _| true);
            assert_eq!(cut.len(), [1, 1, 2, 2, 3, 3, 4][at]);
        }
        assert_eq!(
            pool.select_cut(
                &m,
                HierarchyCutBudget {
                    max_visits: 1,
                    max_draws: 1
                },
                |_, _| true
            )[0]
            .lod,
            Lod::Root
        );
        // Share one visit allowance across many instances, including exhausted views.
        // Every instance still has a complete resident cut or its root fallback.
        for total in 0..24 {
            let mut remaining = total;
            let mut used = 0;
            for _ in 0..100 {
                let before = remaining;
                let (cut, visited) = pool.select_cut_counted(
                    &m,
                    HierarchyCutBudget {
                        max_visits: remaining.min(8),
                        max_draws: 4,
                    },
                    |_, _| {
                        assert!(before > 0);
                        true
                    },
                );
                assert!(visited <= remaining.min(8));
                assert!(!cut.is_empty());
                assert!(cut.iter().all(|p| p.handle.is_some()));
                if remaining == 0 {
                    assert_eq!(cut.len(), 1);
                    assert_eq!(cut[0].lod, Lod::Root);
                }
                remaining -= visited;
                used += visited;
            }
            assert!(used <= total);
        }
        assert_eq!(
            pool.select(&m, true).lod,
            Lod::Root,
            "legacy single-page API must not expose half a branch"
        );
        batches.sync(&data, std::iter::empty());
        assert_eq!(batches.transfer_count(0, false), 0);
        assert_eq!(batches.revision(0), revision);
        assert!(matches!(
            cache.prepare(&limits, [100000, 100000], &batches, 0, true),
            Prepared::Gather { upload: false, .. }
        ));
        pool.evict_detail(m.reference());
        assert_eq!(pool.status().resident_pages, 1);
        assert_eq!(
            pool.select_cut(&m, HierarchyCutBudget::default(), |_, _| true)[0].lod,
            Lod::Root
        );
        let PageAdmission::Load(pending) = pool.begin(&d, 1, &m, 1).unwrap() else {
            panic!()
        };
        d.commit(1, &threex_core::asset_command(1, None)).unwrap();
        assert_eq!(
            pool.complete(
                &d,
                pending,
                Ok(m.decode_page(1, bytes[1].clone()).unwrap()),
                |p| p
            ),
            Err(PageFailure::Stale)
        );
        pool.release_asset(m.reference());
        assert_eq!(pool.status().reserved_bytes, 0);
        assert_eq!(pool.status().resident_pages, 0);
    }
}
