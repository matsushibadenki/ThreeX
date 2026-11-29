//! Bounded asynchronous picking for visible asset instances in a Scene.
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
};
use threex_core::{AssetRef, Scene, SceneStamp, asset_pages::AssetManifest};
use threex_renderer::spatial::{SpatialIndex, world_bounds};

use crate::{
    asset_pages::AssetReader,
    picking::{InvalidPick, PickBudget, PickHit, PickResult, Ray},
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScenePickResult {
    Exact(Option<(u32, PickHit)>),
    Incomplete {
        unresolved_distance: f64,
        verified_hit: Option<(u32, PickHit)>,
        budget_exhausted: bool,
        unreadable_pages: usize,
        unavailable_assets: usize,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum PickPoll {
    Pending,
    Stale,
    Stopped,
    Ready(ScenePickResult),
}

#[derive(Debug, PartialEq, Eq)]
pub enum SubmitPickError {
    InvalidRay(InvalidPick),
    Busy,
    Stopped,
}

pub struct PickTicket {
    owner: Arc<AtomicU64>,
    generation: u64,
    stamp: SceneStamp,
    result: mpsc::Receiver<ScenePickResult>,
}

#[derive(Clone)]
struct RegisteredAsset {
    path: Arc<PathBuf>,
    manifest: Arc<AssetManifest>,
}

struct Candidate {
    entity: u32,
    reference: AssetRef,
    model: [[f32; 4]; 4],
    distance: f64,
    asset: Option<RegisteredAsset>,
    _lease: Option<crate::asset_gc::AssetRevisionLease>,
}

struct Task {
    generation: u64,
    ray: Ray,
    budget: PickBudget,
    candidates: Vec<Candidate>,
    deferred: Option<f64>,
    result: mpsc::Sender<ScenePickResult>,
}

/// One worker lane and one queued operation. Use one session per independent view.
pub struct ScenePicker {
    sender: mpsc::SyncSender<Task>,
    generation: Arc<AtomicU64>,
    stamp: Option<SceneStamp>,
    bounds: SpatialIndex,
    instances: BTreeMap<u32, (AssetRef, [[f32; 4]; 4])>,
    assets: BTreeMap<AssetRef, RegisteredAsset>,
}

impl ScenePicker {
    pub fn new() -> std::io::Result<Self> {
        let (sender, receiver) = mpsc::sync_channel::<Task>(1);
        let generation = Arc::new(AtomicU64::new(0));
        let current = generation.clone();
        std::thread::Builder::new()
            .name("threex-picking".into())
            .spawn(move || {
                while let Ok(task) = receiver.recv() {
                    if let Some(result) = execute(&task, &current) {
                        let _ = task.result.send(result);
                    }
                }
            })?;
        Ok(Self {
            sender,
            generation,
            stamp: None,
            bounds: SpatialIndex::default(),
            instances: BTreeMap::new(),
            assets: BTreeMap::new(),
        })
    }

    /// Register an authenticated manifest received from the asset source.
    /// Payloads are opened only for intersecting candidates.
    pub fn register(&mut self, manifest: &AssetManifest, path: PathBuf) {
        self.register_shared(Arc::new(manifest.clone()), path);
    }

    pub(crate) fn register_shared(&mut self, manifest: Arc<AssetManifest>, path: PathBuf) {
        if self
            .assets
            .get(&manifest.reference())
            .is_some_and(|asset| *asset.path == path)
        {
            return;
        }
        if self.assets.len() >= 32 && !self.assets.contains_key(&manifest.reference()) {
            self.assets.pop_first();
        }
        self.assets.insert(
            manifest.reference(),
            RegisteredAsset {
                path: Arc::new(path),
                manifest,
            },
        );
        self.stamp = None;
        self.invalidate();
    }

    /// Invalidate a result on camera, pointer, or selection changes even without a new pick.
    pub fn invalidate(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    pub fn submit(
        &mut self,
        scene: &Scene,
        origin: [f32; 3],
        direction: [f32; 3],
        instance_visits: usize,
        budget: PickBudget,
    ) -> Result<PickTicket, SubmitPickError> {
        let ray = Ray::new(origin, direction).map_err(SubmitPickError::InvalidRay)?;
        self.invalidate();
        let generation = self.generation.load(Ordering::Acquire);
        if !scene.is_current(self.stamp.as_ref()) {
            self.instances.clear();
            let items = scene
                .asset_instances_with_ids()
                .map(|(id, reference, instance)| {
                    self.instances.insert(id, (reference, instance.model));
                    let bounds = self
                        .assets
                        .get(&reference)
                        .and_then(|asset| world_bounds(asset.manifest.bounds(), instance));
                    (id, bounds)
                })
                .collect();
            self.bounds.rebuild(items);
            self.stamp = Some(scene.stamp());
        }
        let (hits, mut deferred) =
            self.bounds
                .ray_candidates(ray.origin, ray.direction, instance_visits.min(65_536));
        // Bound queued models and manifest opens independently of the caller's ray.
        if let Some((_, near)) = hits.get(256) {
            deferred = Some(deferred.map_or(*near, |old| old.min(*near)));
        }
        let candidates = hits
            .into_iter()
            .take(256)
            .map(|(entity, distance)| {
                let (reference, model) = self.instances[&entity];
                let mut asset = self.assets.get(&reference).cloned();
                let lease = if let Some(source) = &asset
                    && source.path.is_dir()
                {
                    match crate::asset_gc::lease_revision_path(&source.path) {
                        Ok(lease) => Some(lease),
                        Err(_) => {
                            asset = None;
                            None
                        }
                    }
                } else {
                    None
                };
                Candidate {
                    entity,
                    reference,
                    model,
                    distance,
                    asset,
                    _lease: lease,
                }
            })
            .collect();
        let (result, receiver) = mpsc::channel();
        self.sender
            .try_send(Task {
                generation,
                ray,
                budget,
                candidates,
                deferred,
                result,
            })
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => SubmitPickError::Busy,
                mpsc::TrySendError::Disconnected(_) => SubmitPickError::Stopped,
            })?;
        Ok(PickTicket {
            owner: self.generation.clone(),
            generation,
            stamp: scene.stamp(),
            result: receiver,
        })
    }

    /// Validate both logical input generation and Scene identity/revision before delivery.
    pub fn poll(&self, scene: &Scene, ticket: &PickTicket) -> PickPoll {
        if !Arc::ptr_eq(&ticket.owner, &self.generation)
            || ticket.generation != self.generation.load(Ordering::Acquire)
            || !scene.is_current(Some(&ticket.stamp))
        {
            return PickPoll::Stale;
        }
        match ticket.result.try_recv() {
            Ok(result) => PickPoll::Ready(result),
            Err(mpsc::TryRecvError::Empty) => PickPoll::Pending,
            Err(mpsc::TryRecvError::Disconnected) => PickPoll::Stopped,
        }
    }
}

impl Drop for ScenePicker {
    fn drop(&mut self) {
        self.invalidate();
    }
}

fn execute(task: &Task, current: &AtomicU64) -> Option<ScenePickResult> {
    let mut budget = task.budget;
    let mut hit: Option<(u32, PickHit)> = None;
    let mut unresolved = task.deferred.unwrap_or(f64::INFINITY);
    let mut budget_exhausted = task.deferred.is_some();
    let mut unreadable_pages = 0;
    let mut unavailable_assets = 0;
    for candidate in &task.candidates {
        if current.load(Ordering::Acquire) != task.generation {
            return None;
        }
        if hit.is_some_and(|(_, best)| candidate.distance > best.distance) {
            break;
        }
        if budget.pages == 0 || budget.bytes == 0 || budget.visits == 0 {
            budget_exhausted = true;
            unresolved = unresolved.min(candidate.distance);
            break;
        }
        let result = candidate
            .asset
            .as_ref()
            .and_then(|asset| {
                AssetReader::open_registered(
                    &asset.path,
                    candidate.reference,
                    asset.manifest.clone(),
                )
                .ok()
            })
            .and_then(|mut reader| {
                reader
                    .pick_remaining(&task.ray, &candidate.model, &mut budget)
                    .ok()
            });
        let found = match result {
            Some(PickResult::Exact(found)) => found,
            Some(PickResult::Incomplete {
                unresolved_distance,
                verified_hit,
                budget_exhausted: exhausted,
                unreadable_pages: unreadable,
            }) => {
                unresolved = unresolved.min(unresolved_distance);
                budget_exhausted |= exhausted;
                unreadable_pages += unreadable;
                verified_hit
            }
            None => {
                unresolved = unresolved.min(candidate.distance);
                unavailable_assets += 1;
                None
            }
        };
        if let Some(found) = found
            && hit.is_none_or(|(entity, best)| {
                (found.distance, candidate.entity) < (best.distance, entity)
            })
        {
            hit = Some((candidate.entity, found));
        }
    }
    Some(
        if unresolved.is_finite() && hit.is_none_or(|(_, best)| unresolved <= best.distance) {
            ScenePickResult::Incomplete {
                unresolved_distance: unresolved,
                verified_hit: hit,
                budget_exhausted,
                unreadable_pages,
                unavailable_assets,
            }
        } else {
            ScenePickResult::Exact(hit)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Seek, SeekFrom, Write},
        time::Duration,
    };
    use threex_core::{
        AssetId, Document, asset_command,
        asset_pages::{DESCRIPTOR_BYTES, HEADER_BYTES, PageDescriptor, page_hash},
    };

    #[test]
    fn asynchronous_scene_pick_filters_instances_and_rejects_stale_results() {
        let temp = crate::tests::Temp::new();
        let payload: Vec<_> = [0f32, 0., 0., 1., 0., 0., 0., 1., 0.]
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .chain([0u32, 1, 2].into_iter().flat_map(u32::to_le_bytes))
            .collect();
        let offset = (HEADER_BYTES + DESCRIPTOR_BYTES) as u64;
        let asset = |id| {
            let descriptor = PageDescriptor {
                offset,
                length: payload.len() as u64,
                vertices: 3,
                indices: 3,
                error: 0.,
                hash: page_hash(&payload),
            };
            let (reference, header) = AssetManifest::encode(
                AssetId::from_bytes([id; 16]).unwrap(),
                1,
                [0., 0., 0., 1., 1., 0.],
                offset + descriptor.length,
                &[descriptor],
            )
            .unwrap();
            let manifest = AssetManifest::decode(&header, reference).unwrap();
            (manifest, header)
        };
        let (nearest, header) = asset(1);
        let (off_ray, _) = asset(2);
        let path = temp.0.join("candidate");
        std::fs::write(&path, [header, payload.clone()].concat()).unwrap();
        let update = |id: u32, x: f32| {
            let mut b = [0; 64];
            b[..4].copy_from_slice(&2u32.to_le_bytes());
            b[4..8].copy_from_slice(&id.to_le_bytes());
            b[8..12].copy_from_slice(&x.to_le_bytes());
            for at in [32, 36, 40, 44, 48, 52] {
                b[at..at + 4].copy_from_slice(&1f32.to_le_bytes());
            }
            b[56..60].copy_from_slice(&7u32.to_le_bytes());
            b
        };
        let mut document = Document::default();
        let mut commands = Vec::new();
        for (id, x, reference) in [(10, 0., nearest.reference()), (20, 5., off_ray.reference())] {
            let mut create = update(id, x);
            create[..4].copy_from_slice(&1u32.to_le_bytes());
            commands.extend(create);
            commands.extend(update(id, x));
            commands.extend(asset_command(id, Some(reference)));
        }
        document.commit(0, &commands).unwrap();
        let mut picker = ScenePicker::new().unwrap();
        picker.register(&nearest, path.clone());
        // The missing file must stay irrelevant because its registered bounds miss the ray.
        picker.register(&off_ray, temp.0.join("missing"));
        let origin = [0.25, 0.25, 2.];
        let direction = [0., 0., -1.];
        let budget = PickBudget {
            visits: 4,
            pages: 1,
            bytes: payload.len() as u64,
        };
        let receive = |picker: &ScenePicker, scene: &Scene, mut ticket: PickTicket| {
            // Block only in the test. Poll remains the delivery gate even after the worker completes.
            let result = ticket.result.recv_timeout(Duration::from_secs(2)).unwrap();
            let (sender, result_rx) = mpsc::channel();
            sender.send(result).unwrap();
            ticket.result = result_rx;
            picker.poll(scene, &ticket)
        };
        let submit = |picker: &mut ScenePicker, scene: &Scene, budget| {
            picker.submit(scene, origin, direction, 8, budget).unwrap()
        };
        let ticket = submit(&mut picker, document.scene(), budget);
        assert!(matches!(
            receive(&picker, document.scene(), ticket),
            PickPoll::Ready(ScenePickResult::Exact(Some((
                10,
                PickHit { distance: 2., .. }
            ))))
        ));
        let ticket = picker
            .submit(document.scene(), origin, direction, 0, budget)
            .unwrap();
        assert!(matches!(
            receive(&picker, document.scene(), ticket),
            PickPoll::Ready(ScenePickResult::Incomplete {
                budget_exhausted: true,
                ..
            })
        ));
        let ticket = submit(
            &mut picker,
            document.scene(),
            PickBudget {
                bytes: budget.bytes - 1,
                ..budget
            },
        );
        assert!(matches!(
            receive(&picker, document.scene(), ticket),
            PickPoll::Ready(ScenePickResult::Incomplete {
                budget_exhausted: true,
                unreadable_pages: 0,
                ..
            })
        ));

        let mut file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        file.seek(SeekFrom::Start(offset)).unwrap();
        file.write_all(&[0xff]).unwrap();
        let ticket = submit(&mut picker, document.scene(), budget);
        assert!(matches!(
            receive(&picker, document.scene(), ticket),
            PickPoll::Ready(ScenePickResult::Incomplete {
                budget_exhausted: false,
                unreadable_pages: 1,
                ..
            })
        ));

        let ticket = submit(&mut picker, document.scene(), budget);
        let _ = ticket.result.recv_timeout(Duration::from_secs(2)).unwrap();
        picker.invalidate();
        assert_eq!(picker.poll(document.scene(), &ticket), PickPoll::Stale);

        let ticket = submit(&mut picker, document.scene(), budget);
        let _ = ticket.result.recv_timeout(Duration::from_secs(2)).unwrap();
        let revision = document.revision();
        document.commit(revision, &update(10, 8.)).unwrap();
        assert_eq!(picker.poll(document.scene(), &ticket), PickPoll::Stale);
        let ticket = submit(&mut picker, document.scene(), budget);
        assert_eq!(
            receive(&picker, document.scene(), ticket),
            PickPoll::Ready(ScenePickResult::Exact(None))
        );
    }
}
