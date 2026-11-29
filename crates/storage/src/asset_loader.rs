//! Fixed native loader lane. Only bounded internal completions carry page bytes.
use crate::worker::Envelope;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, mpsc},
    thread,
};
use threex_core::{
    AssetRef,
    asset_pages::{AssetManifest, MAX_PAGE_BYTES, ValidatedPage},
};
use threex_renderer::{asset_pages::PageFailure, resource_handles::ResourceHandle};
pub const ASSET_LOAD_CAPACITY: u32 = 8;
pub const ASSET_LOAD_THREADS: usize = 2;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssetLoadStatus {
    Queued,
    Busy,
    MissingReference,
    StaleTarget,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AssetLoaderStats {
    pub pending: usize,
    pub reserved_payload_bytes: u64,
    pub reserved_compressed_input_bytes: u64,
    pub reserved_manifest_bytes: u64,
    pub reserved_decoded_manifest_bytes: u64,
    pub cached_decoded_manifest_bytes: u64,
    pub queued: u64,
    pub completed: u64,
    pub failed: u64,
    pub stale: u64,
    pub capacity_rejections: u64,
    pub streaming_batches: u64,
    pub streaming_reserved_requests: u64,
    pub streaming_reserved_bytes: u64,
    pub streaming_visits: u64,
}
impl AssetLoaderStats {
    pub(crate) fn pending(&mut self, count: usize) {
        self.pending = count;
        self.reserved_decoded_manifest_bytes =
            count as u64 * threex_core::asset_pages::MAX_DECODED_MANIFEST_BYTES;
        self.reserved_payload_bytes = count as u64 * MAX_PAGE_BYTES;
        self.reserved_compressed_input_bytes = self.reserved_payload_bytes;
        self.reserved_manifest_bytes =
            count as u64 * threex_core::hierarchy_asset::MAX_MANIFEST_BYTES as u64;
    }
}
pub(crate) struct Loaded {
    pub manifest: Option<AssetManifest>,
    pub page: Result<ValidatedPage, PageFailure>,
}
pub(crate) trait PageSource: Send + Sync {
    fn read(&self, path: &Path, reference: AssetRef, level: u32) -> Loaded;
    fn read_known(
        &self,
        path: &Path,
        reference: AssetRef,
        level: u32,
        _known: Option<&AssetManifest>,
    ) -> Loaded {
        self.read(path, reference, level)
    }
}
pub(crate) struct DiskSource;
impl PageSource for DiskSource {
    fn read(&self, path: &Path, reference: AssetRef, level: u32) -> Loaded {
        self.read_known(path, reference, level, None)
    }
    fn read_known(
        &self,
        path: &Path,
        reference: AssetRef,
        level: u32,
        known: Option<&AssetManifest>,
    ) -> Loaded {
        // Normal assets are regular files; do not intentionally open a pipe/device as an asset.
        if !std::fs::metadata(path).is_ok_and(|m| m.is_file()) {
            return Loaded {
                manifest: None,
                page: Err(PageFailure::ReadFailed),
            };
        }
        match known.map_or_else(
            || crate::asset_pages::AssetReader::open(path, reference),
            |m| crate::asset_pages::AssetReader::open_known(path, reference, m.clone()),
        ) {
            Err(_) => Loaded {
                manifest: None,
                page: Err(PageFailure::ReadFailed),
            },
            Ok(mut reader) => Loaded {
                manifest: Some(reader.manifest().clone()),
                page: reader
                    .read_gpu_page(level)
                    .map_err(|_| PageFailure::ReadFailed),
            },
        }
    }
}
pub(crate) struct Task {
    pub priority: f64,
    pub cancelled: bool,
    pub ticket: ResourceHandle,
    pub path: PathBuf,
    pub reference: AssetRef,
    pub level: u32,
    pub manifest: Option<Arc<AssetManifest>>,
}
pub(crate) struct Completion {
    pub ticket: ResourceHandle,
    pub level: u32,
    pub loaded: Loaded,
}
// Bound how many dispatches may overtake a live waiting request.
const MAX_OVERTAKES: u8 = ASSET_LOAD_CAPACITY as u8;

struct WaitingTask {
    task: Task,
    overtakes: u8,
}

fn dequeue(queue: &mut Vec<WaitingTask>) -> Task {
    let index = queue
        .iter()
        .position(|entry| entry.task.cancelled)
        .or_else(|| {
            queue
                .iter()
                .position(|entry| entry.overtakes >= MAX_OVERTAKES)
        })
        .unwrap_or_else(|| best(queue, |entry| entry.task.priority));
    let selected = queue.remove(index).task;
    if !selected.cancelled {
        for entry in &mut queue[..index] {
            entry.overtakes = entry.overtakes.saturating_add(1);
        }
    }
    selected
}

type TaskQueue = Arc<(Mutex<(Vec<WaitingTask>, bool)>, Condvar)>;
pub(crate) struct Loader {
    queue: TaskQueue,
    threads: Vec<thread::JoinHandle<()>>,
}
impl Loader {
    pub fn new(
        completion: mpsc::SyncSender<Envelope>,
        source: Arc<dyn PageSource>,
    ) -> std::io::Result<Self> {
        let queue = Arc::new((
            Mutex::new((Vec::<WaitingTask>::new(), false)),
            Condvar::new(),
        ));
        let mut threads = Vec::new();
        for index in 0..ASSET_LOAD_THREADS {
            let rx = queue.clone();
            let tx = completion.clone();
            let source = source.clone();
            let result = thread::Builder::new()
                .name(format!("threex-asset-{index}"))
                .spawn(move || {
                    loop {
                        let task = {
                            let (lock, cv) = &*rx;
                            let mut state = lock.lock().unwrap();
                            while state.0.is_empty() && !state.1 {
                                state = cv.wait(state).unwrap();
                            }
                            if state.0.is_empty() {
                                break;
                            }
                            dequeue(&mut state.0)
                        };
                        let loaded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            if task.cancelled {
                                return Loaded {
                                    manifest: None,
                                    page: Err(PageFailure::Stale),
                                };
                            }
                            source.read_known(
                                &task.path,
                                task.reference,
                                task.level,
                                task.manifest.as_deref(),
                            )
                        }))
                        .unwrap_or(Loaded {
                            manifest: None,
                            page: Err(PageFailure::ReadFailed),
                        });
                        if tx
                            .send(Envelope::Asset(Completion {
                                ticket: task.ticket,
                                level: task.level,
                                loaded,
                            }))
                            .is_err()
                        {
                            break;
                        }
                    }
                });
            match result {
                Ok(t) => threads.push(t),
                Err(e) => {
                    queue.0.lock().unwrap().1 = true;
                    queue.1.notify_all();
                    for t in threads {
                        let _ = t.join();
                    }
                    return Err(e);
                }
            }
        }
        Ok(Self { queue, threads })
    }
    pub fn reprioritize(&self, mut update: impl FnMut(&mut Task)) {
        let mut state = self.queue.0.lock().unwrap();
        for task in &mut state.0 {
            update(&mut task.task);
        }
    }
    pub fn submit(&self, task: Task) -> Result<(), ()> {
        let mut state = self.queue.0.lock().unwrap();
        if state.1 || state.0.len() >= ASSET_LOAD_CAPACITY as usize {
            return Err(());
        }
        state.0.push(WaitingTask { task, overtakes: 0 });
        self.queue.1.notify_one();
        Ok(())
    }
}
fn best<T>(items: &[T], priority: impl Fn(&T) -> f64) -> usize {
    let mut best = 0;
    for i in 1..items.len() {
        if priority(&items[i])
            .total_cmp(&priority(&items[best]))
            .is_gt()
        {
            best = i;
        }
    }
    best
}
impl Drop for Loader {
    fn drop(&mut self) {
        self.queue.0.lock().unwrap().1 = true;
        self.queue.1.notify_all();
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod queue_tests {
    #[test]
    fn waiting_work_reprioritizes_across_assets_and_preserves_fifo_ties() {
        let mut items = vec![(1, 2.), (2, 8.), (3, 8.)];
        assert_eq!(super::best(&items, |v| v.1), 1);
        items[0].1 = 10.;
        assert_eq!(items.remove(super::best(&items, |v| v.1)).0, 1);
        assert_eq!(items.remove(super::best(&items, |v| v.1)).0, 2);
    }
    #[test]
    fn sustained_root_arrivals_cannot_starve_a_waiting_detail() {
        use super::*;
        let mut handles = threex_renderer::resource_handles::ResourcePool::<()>::new(2);
        let detail = handles.reserve().unwrap();
        let root = handles.reserve().unwrap();
        let entry = |ticket, level, priority, cancelled| WaitingTask {
            overtakes: 0,
            task: Task {
                priority,
                cancelled,
                ticket,
                level,
                path: PathBuf::new(),
                reference: AssetRef::new(
                    threex_core::AssetId::from_bytes([1; 16]).unwrap(),
                    1,
                    [0; 32],
                )
                .unwrap(),
                manifest: None,
            },
        };
        let mut queue = vec![entry(detail, 1, 1., false)];
        for _ in 0..MAX_OVERTAKES {
            queue.push(entry(root, 0, f64::INFINITY, false));
            assert_eq!(dequeue(&mut queue).ticket, root);
        }
        queue.push(entry(root, 0, f64::INFINITY, true));
        assert!(dequeue(&mut queue).cancelled);
        queue.push(entry(root, 0, f64::INFINITY, false));
        assert_eq!(dequeue(&mut queue).ticket, detail);
    }
}

#[cfg(test)]
mod g08_disk_gpu;
