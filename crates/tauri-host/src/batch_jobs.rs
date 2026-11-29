//! Trusted job registration, one native processing lane, and small UI snapshots.
use super::{ErrorDto, IpcHost, Locale};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use threex_core::{AssetId, AssetRef};
use threex_storage::{
    asset_batch::{AssetBatch, BatchError, BatchMode, BatchProgress},
    asset_gc::AssetRevisionLease,
    asset_revision::AssetRevisionStore,
};

pub struct AssetBatchSpec {
    pub source: PathBuf,
    pub reference: AssetRef,
    pub output: PathBuf,
    pub mode: BatchMode,
    pub memory_limit: u64,
}

const MAX_JOBS: usize = 8;
const MAX_REGISTRY_BYTES: u64 = 64 << 10;

#[derive(Clone, Serialize, Deserialize)]
struct Registration {
    owner: String,
    source: PathBuf,
    output: PathBuf,
    asset_id: [u8; 16],
    revision: u64,
    hash: [u8; 32],
    export_obj: bool,
    memory_limit: u64,
}

impl Registration {
    fn spec(&self) -> Option<AssetBatchSpec> {
        Some(AssetBatchSpec {
            source: self.source.clone(),
            reference: AssetRef::new(
                AssetId::from_bytes(self.asset_id)?,
                self.revision,
                self.hash,
            )?,
            output: self.output.clone(),
            mode: if self.export_obj {
                BatchMode::ExportObj
            } else {
                BatchMode::Analyze
            },
            memory_limit: self.memory_limit,
        })
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Registry {
    version: u32,
    document: String,
    next: u64,
    entries: BTreeMap<u64, Registration>,
}

#[derive(Clone, Debug, Serialize)]
pub struct AssetBatchStatus {
    pub job: String,
    pub mode: &'static str,
    pub status: &'static str,
    pub completed_pages: usize,
    pub total_pages: usize,
    pub vertices: String,
    pub triangles: String,
    pub area: f64,
    pub error: Option<&'static str>,
    pub required_bytes: Option<String>,
}

struct Job {
    owner: String,
    spec: Arc<AssetBatchSpec>,
    progress: BatchProgress,
    status: &'static str,
    error: Option<&'static str>,
    required: Option<u64>,
    cancel: Arc<AtomicBool>,
    _lease: Option<AssetRevisionLease>,
}

impl Job {
    fn new(owner: String, spec: AssetBatchSpec) -> Self {
        Self {
            owner,
            spec: Arc::new(spec),
            progress: BatchProgress::default(),
            status: "paused",
            error: None,
            required: None,
            cancel: Arc::new(AtomicBool::new(false)),
            _lease: None,
        }
    }

    fn fail(&mut self, error: BatchError) {
        self.status = "failed";
        self.error = Some(match error {
            BatchError::MemoryBudget { required } => {
                self.required = Some(required);
                "memory_budget"
            }
            BatchError::IncompatibleOutput => "incompatible_output",
            BatchError::Busy => "busy",
            BatchError::Io(_) | BatchError::Source(_) => "storage_failure",
        });
    }

    fn snapshot(&self, id: u64) -> AssetBatchStatus {
        AssetBatchStatus {
            job: id.to_string(),
            mode: match self.spec.mode {
                BatchMode::Analyze => "analyze",
                BatchMode::ExportObj => "export_obj",
            },
            status: self.status,
            completed_pages: self.progress.completed_pages,
            total_pages: self.progress.total_pages,
            vertices: self.progress.vertices.to_string(),
            triangles: self.progress.triangles.to_string(),
            area: self.progress.area,
            error: self.error,
            required_bytes: self.required.map(|value| value.to_string()),
        }
    }
}

struct State {
    registry: Registry,
    stopped: bool,
    running: Option<u64>,
    entries: BTreeMap<u64, Job>,
}

pub(crate) struct Jobs {
    pub(super) root: PathBuf,
    state: Mutex<State>,
    idle: Condvar,
    #[cfg(test)]
    pub(crate) after_page: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Jobs {
    pub(crate) fn open(root: &Path, document: String) -> io::Result<Self> {
        let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid asset batch registry");
        let registry: Registry = match File::open(root.join("asset-batches.json")) {
            Ok(file) => {
                let mut bytes = Vec::new();
                file.take(MAX_REGISTRY_BYTES + 1).read_to_end(&mut bytes)?;
                if bytes.len() as u64 > MAX_REGISTRY_BYTES {
                    return Err(invalid());
                }
                serde_json::from_slice(&bytes).map_err(|_| invalid())?
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Registry {
                version: 1,
                document: document.clone(),
                next: 0,
                entries: BTreeMap::new(),
            },
            Err(error) => return Err(error),
        };
        if registry.version != 1
            || registry.document != document
            || registry.entries.len() > MAX_JOBS
        {
            return Err(invalid());
        }
        let mut entries = BTreeMap::new();
        for (&id, record) in &registry.entries {
            if id == 0
                || id > registry.next
                || !super::valid_label(&record.owner)
                || !record.source.is_absolute()
                || !record.output.is_absolute()
            {
                return Err(invalid());
            }
            let mut job = Job::new(record.owner.clone(), record.spec().ok_or_else(invalid)?);
            // Only recover existing outputs. Untouched jobs still go through
            // normal admission when the user starts them.
            let recovered = (|| {
                job._lease = lease(&job.spec)?;
                match fs::symlink_metadata(job.spec.output.join(".batch")) {
                    Ok(_) => Ok(Some(open_batch(&job.spec)?.progress())),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                    Err(error) => Err(error.into()),
                }
            })();
            match recovered {
                Ok(Some(progress)) => {
                    job.progress = progress;
                    if progress.complete {
                        job.status = "complete";
                        job._lease = None;
                    }
                }
                Ok(None) => {}
                Err(error) => job.fail(error),
            }
            entries.insert(id, job);
        }
        Ok(Self {
            root: root.into(),
            state: Mutex::new(State {
                registry,
                entries,
                stopped: false,
                running: None,
            }),
            idle: Condvar::new(),
            #[cfg(test)]
            after_page: Mutex::new(None),
        })
    }

    fn persist(&self, state: &mut State, registry: Registry) -> io::Result<()> {
        let bytes = serde_json::to_vec(&registry)?;
        if bytes.len() as u64 > MAX_REGISTRY_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "asset batch registry too large",
            ));
        }
        let temp = self.root.join("asset-batches.tmp");
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&temp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(temp, self.root.join("asset-batches.json"))?;
        state.registry = registry;
        if let Err(error) = File::open(&self.root).and_then(|root| root.sync_all()) {
            // The rename is visible but its durability is unknown. Require
            // reopening before accepting any further registry mutations.
            state.stopped = true;
            return Err(error);
        }
        Ok(())
    }

    pub(super) fn register(
        &self,
        owner: &str,
        mut spec: AssetBatchSpec,
    ) -> Result<String, ErrorDto> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| ErrorDto::host("stopped", Locale::En))?;
        if state.stopped {
            return Err(ErrorDto::host("stopped", Locale::En));
        }
        if state.entries.len() >= MAX_JOBS {
            return Err(ErrorDto::host("queue_full", Locale::En));
        }
        let invalid = |_| ErrorDto::host("invalid_request", Locale::En);
        spec.source = std::path::absolute(&spec.source).map_err(invalid)?;
        spec.output = std::path::absolute(&spec.output).map_err(invalid)?;
        let mut job = Job::new(owner.into(), spec);
        job._lease = lease(&job.spec).map_err(|_| ErrorDto::host("storage_failure", Locale::En))?;
        let spec = &job.spec;
        let mut registry = state.registry.clone();
        let id = registry
            .next
            .checked_add(1)
            .ok_or_else(|| ErrorDto::host("stopped", Locale::En))?;
        registry.next = id;
        registry.entries.insert(
            id,
            Registration {
                owner: owner.into(),
                source: spec.source.clone(),
                output: spec.output.clone(),
                asset_id: spec.reference.id().bytes(),
                revision: spec.reference.revision(),
                hash: spec.reference.hash(),
                export_obj: spec.mode == BatchMode::ExportObj,
                memory_limit: spec.memory_limit,
            },
        );
        self.persist(&mut state, registry)
            .map_err(|_| ErrorDto::host("storage_failure", Locale::En))?;
        state.entries.insert(id, job);
        Ok(id.to_string())
    }

    pub(crate) fn list(
        &self,
        owner: &str,
        locale: Locale,
    ) -> Result<Vec<AssetBatchStatus>, ErrorDto> {
        let state = self
            .state
            .lock()
            .map_err(|_| ErrorDto::host("stopped", locale))?;
        if state.stopped {
            return Err(ErrorDto::host("stopped", locale));
        }
        Ok(state
            .entries
            .iter()
            .filter(|(_, job)| job.owner == owner)
            .map(|(&id, job)| job.snapshot(id))
            .collect())
    }

    pub(crate) fn command(
        self: &Arc<Self>,
        owner: &str,
        id: u64,
        action: super::dto::BatchAction,
        locale: Locale,
    ) -> Result<AssetBatchStatus, ErrorDto> {
        use super::dto::BatchAction::*;
        let mut state = self
            .state
            .lock()
            .map_err(|_| ErrorDto::host("stopped", locale))?;
        if state.stopped {
            return Err(ErrorDto::host("stopped", locale));
        }
        let occupied = state.running;
        let job = state
            .entries
            .get_mut(&id)
            .filter(|job| job.owner == owner)
            .ok_or_else(|| ErrorDto::host("forbidden", locale))?;
        match action {
            Inspect => {}
            Pause if job.status == "running" => {
                job.cancel.store(true, Ordering::Release);
                job.status = "pausing";
            }
            Pause => {}
            Resume if matches!(job.status, "complete" | "running") => {}
            Resume => {
                if occupied.is_some() {
                    return Err(ErrorDto::host("queue_full", locale));
                }
                job.cancel.store(false, Ordering::Release);
                job.status = "running";
                job.error = None;
                job.required = None;
                let snapshot = job.snapshot(id);
                let (spec, cancel) = (job.spec.clone(), job.cancel.clone());
                state.running = Some(id);
                let jobs = self.clone();
                if std::thread::Builder::new()
                    .name("threex-asset-batch".into())
                    .spawn(move || jobs.run(id, &spec, &cancel))
                    .is_err()
                {
                    state.running = None;
                    state.entries.get_mut(&id).unwrap().status = "paused";
                    return Err(ErrorDto::host("stopped", locale));
                }
                return Ok(snapshot);
            }
            Release => {
                if occupied == Some(id) {
                    return Err(ErrorDto::host("queue_full", locale));
                }
                let snapshot = job.snapshot(id);
                let mut registry = state.registry.clone();
                registry.entries.remove(&id);
                self.persist(&mut state, registry)
                    .map_err(|_| ErrorDto::host("storage_failure", locale))?;
                state.entries.remove(&id);
                return Ok(snapshot);
            }
        }
        Ok(job.snapshot(id))
    }

    fn run(&self, id: u64, spec: &AssetBatchSpec, cancel: &AtomicBool) {
        let result = (|| {
            if self.state.lock().unwrap().entries[&id]._lease.is_none() {
                let acquired = lease(spec)?;
                self.state
                    .lock()
                    .unwrap()
                    .entries
                    .get_mut(&id)
                    .unwrap()
                    ._lease = acquired;
            }
            let mut batch = open_batch(spec)?;
            let mut progress = batch.progress();
            loop {
                self.state
                    .lock()
                    .unwrap()
                    .entries
                    .get_mut(&id)
                    .unwrap()
                    .progress = progress;
                if progress.complete || cancel.load(Ordering::Acquire) {
                    return Ok(progress.complete);
                }
                progress = batch.run(1, || cancel.load(Ordering::Acquire))?;
                #[cfg(test)]
                if let Some(hook) = self.after_page.lock().unwrap().take() {
                    self.state
                        .lock()
                        .unwrap()
                        .entries
                        .get_mut(&id)
                        .unwrap()
                        .progress = progress;
                    hook();
                }
            }
        })();
        let mut state = self.state.lock().unwrap();
        let job = state.entries.get_mut(&id).unwrap();
        match result {
            Ok(true) => {
                job.status = "complete";
                job._lease = None;
            }
            Ok(false) => job.status = "paused",
            Err(error) => job.fail(error),
        }
        if job.owner.is_empty() {
            state.entries.remove(&id);
        }
        state.running = None;
        self.idle.notify_all();
    }

    pub(crate) fn revoke(&self, owner: &str) -> Result<(), ErrorDto> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| ErrorDto::host("stopped", Locale::En))?;
        if state.stopped {
            return Err(ErrorDto::host("stopped", Locale::En));
        }
        let mut registry = state.registry.clone();
        let previous = registry.entries.len();
        registry.entries.retain(|_, record| record.owner != owner);
        if registry.entries.len() != previous {
            self.persist(&mut state, registry)
                .map_err(|_| ErrorDto::host("storage_failure", Locale::En))?;
        }
        let running = state.running;
        state.entries.retain(|&id, job| {
            if job.owner != owner {
                return true;
            }
            if running != Some(id) {
                return false;
            }
            job.owner.clear();
            job.cancel.store(true, Ordering::Release);
            true
        });
        Ok(())
    }

    pub(crate) fn stop(&self) {
        let mut state = self.state.lock().unwrap();
        state.stopped = true;
        for job in state.entries.values() {
            job.cancel.store(true, Ordering::Release);
        }
        state = self
            .idle
            .wait_while(state, |state| state.running.is_some())
            .unwrap();
        state.entries.clear();
    }
}

fn open_batch(spec: &AssetBatchSpec) -> Result<AssetBatch, BatchError> {
    AssetBatch::open_path(
        &spec.source,
        spec.reference,
        &spec.output,
        spec.mode,
        spec.memory_limit,
    )
}

fn lease(spec: &AssetBatchSpec) -> Result<Option<AssetRevisionLease>, BatchError> {
    if !spec.source.is_dir() {
        return Ok(None);
    }
    let root = spec.source.parent().ok_or(BatchError::IncompatibleOutput)?;
    let store = AssetRevisionStore::new(root);
    if store.path(spec.reference) != spec.source {
        return Err(BatchError::IncompatibleOutput);
    }
    store
        .lease(spec.reference)
        .map(Some)
        .map_err(BatchError::from)
}

impl IpcHost {
    /// Discover durable jobs assigned to this trusted window label.
    pub fn asset_batch_ids(&self, label: &str) -> Result<Vec<String>, ErrorDto> {
        let ingress = self
            .ingress
            .lock()
            .map_err(|_| ErrorDto::host("stopped", Locale::En))?;
        if ingress.stopped || !ingress.grants.contains_key(label) {
            return Err(ErrorDto::host("forbidden", Locale::En));
        }
        Ok(self
            .batches
            .list(label, Locale::En)?
            .into_iter()
            .map(|job| job.job)
            .collect())
    }

    /// Register trusted paths and a memory cap. WebView requests carry only the job identifier.
    pub fn register_asset_batch(
        &self,
        label: &str,
        spec: AssetBatchSpec,
    ) -> Result<String, ErrorDto> {
        let ingress = self
            .ingress
            .lock()
            .map_err(|_| ErrorDto::host("stopped", Locale::En))?;
        if ingress.stopped {
            return Err(ErrorDto::host("stopped", Locale::En));
        }
        if !ingress.grants.contains_key(label) {
            return Err(ErrorDto::host("forbidden", Locale::En));
        }
        self.batches.register(label, spec)
    }
}
