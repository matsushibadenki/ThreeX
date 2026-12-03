//! Async Tauri adapter. Only the application host owns the document worker.
mod batch_jobs;
#[cfg(all(
    feature = "asset-job-dialog",
    not(any(target_os = "android", target_os = "ios"))
))]
mod batch_registration;
#[cfg(all(
    feature = "asset-job-dialog",
    not(any(target_os = "android", target_os = "ios"))
))]
pub use batch_registration::AssetBatchSelection;
mod dto;
mod panels;
mod proposal_selection;
pub use batch_jobs::{AssetBatchSpec, AssetBatchStatus};
#[cfg(feature = "native-gpu-smoke")]
pub use panels::LayoutSavePoint;
pub use panels::{PanelConfig, WorkspacePanels};
use proposal_selection::ViewportPick;
pub mod redraw;
pub mod surface;
pub use dto::{EditAction, ErrorDto, IpcReply, IpcRequest, Locale, RetryAdvice, StateDto};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tauri::Runtime;
use threex_core::{DocumentId, SessionId, SessionStatus};
use threex_storage::{
    DocumentStore, JournalWorker, ProtocolRequest, WorkerAction, WorkerClient, WorkerConfig,
    WorkerOutcome, WorkerRequest, WorkerStartError,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    ReadOnly,
    Editor,
}
#[derive(Clone, Debug)]
pub struct WindowGrant {
    pub label: String,
    pub access: Access,
}
#[derive(Clone, Debug)]
pub struct HostConfig {
    pub worker: WorkerConfig,
    pub windows: Vec<WindowGrant>,
    pub dev_origin: Option<String>,
}
impl Default for HostConfig {
    fn default() -> Self {
        Self {
            worker: WorkerConfig::default(),
            windows: vec![WindowGrant {
                label: "main".into(),
                access: Access::Editor,
            }],
            dev_origin: None,
        }
    }
}
#[derive(Debug)]
pub enum HostOpenError {
    Worker(WorkerStartError),
    Io(std::io::Error),
    InvalidPolicy,
    InvalidBindings,
    Async,
    Scheduler(std::io::Error),
}
impl From<std::io::Error> for HostOpenError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}
#[derive(Clone)]
struct Grant {
    access: Access,
    session: Option<SessionId>,
    surface: Option<threex_renderer::native::SurfaceHandle>,
}
struct Ingress {
    next: u64,
    grants: BTreeMap<String, Grant>,
    stopped: bool,
    batch_panels: BTreeMap<String, String>,
    proposal_viewports: BTreeMap<String, String>,
    viewport_picks: BTreeMap<String, ViewportPick>,
}
impl Ingress {
    fn batch_owner<'a>(&'a self, caller: &'a str, locale: Locale) -> Result<&'a str, ErrorDto> {
        let owner = self
            .batch_panels
            .get(caller)
            .map(String::as_str)
            .unwrap_or(caller);
        if self.stopped || !self.grants.contains_key(caller) || !self.grants.contains_key(owner) {
            return Err(ErrorDto::host("forbidden", locale));
        }
        Ok(owner)
    }
}
pub struct IpcHost {
    saved_store: Arc<DocumentStore>,
    comparison_slot: Arc<tokio::sync::Semaphore>,
    owner: Mutex<Option<JournalWorker>>,
    client: WorkerClient,
    document: DocumentId,
    ingress: Arc<Mutex<Ingress>>,
    pending: Arc<tokio::sync::Semaphore>,
    dev: Option<tauri::Url>,
    surfaces: threex_renderer::native::NativeSurfaces,
    scheduler: Arc<redraw::Scheduler>,
    batches: Arc<batch_jobs::Jobs>,
    #[cfg(all(
        feature = "asset-job-dialog",
        not(any(target_os = "android", target_os = "ios"))
    ))]
    batch_selections: Arc<Mutex<BTreeMap<String, Arc<AssetBatchSelection>>>>,
    #[cfg(all(
        feature = "asset-job-dialog",
        not(any(target_os = "android", target_os = "ios"))
    ))]
    batch_routes: Mutex<BTreeMap<String, batch_registration::ViewportRoute>>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Bindings {
    version: u32,
    document_id: String,
    sessions: BTreeMap<String, String>,
}
fn valid_label(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}
fn load_bindings(
    root: &Path,
    id: DocumentId,
    windows: &[WindowGrant],
) -> Result<BTreeMap<String, Grant>, HostOpenError> {
    let path = root.join("ipc-sessions.json");
    let mut bindings = match File::open(&path) {
        Ok(file) => {
            if file.metadata()?.len() > 64 * 1024 {
                return Err(HostOpenError::InvalidBindings);
            }
            let mut bytes = Vec::new();
            file.take(64 * 1024 + 1).read_to_end(&mut bytes)?;
            serde_json::from_slice::<Bindings>(&bytes)
                .map_err(|_| HostOpenError::InvalidBindings)?
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Bindings {
            version: 1,
            document_id: id.to_string(),
            sessions: BTreeMap::new(),
        },
        Err(e) => return Err(e.into()),
    };
    if bindings.version != 1
        || bindings.document_id != id.to_string()
        || bindings.sessions.len() > 64
        || bindings
            .sessions
            .iter()
            .any(|(label, id)| !valid_label(label) || id.parse::<SessionId>().is_err())
    {
        return Err(HostOpenError::InvalidBindings);
    }
    let mut identities = std::collections::BTreeSet::new();
    if bindings
        .sessions
        .values()
        .any(|id| !identities.insert(id.parse::<SessionId>().expect("validated session identity")))
    {
        return Err(HostOpenError::InvalidBindings);
    }
    let mut grants = BTreeMap::new();
    let mut changed = !path.exists();
    for window in windows {
        let session = if window.access == Access::Editor {
            if !bindings.sessions.contains_key(&window.label) {
                if bindings.sessions.len() >= 64 {
                    return Err(HostOpenError::InvalidBindings);
                }
                bindings.sessions.insert(
                    window.label.clone(),
                    threex_storage::new_session_id()?.to_string(),
                );
                changed = true;
            }
            Some(
                bindings.sessions[&window.label]
                    .parse()
                    .map_err(|_| HostOpenError::InvalidBindings)?,
            )
        } else {
            None
        };
        grants.insert(
            window.label.clone(),
            Grant {
                access: window.access,
                session,
                surface: None,
            },
        );
    }
    if changed {
        let bytes = serde_json::to_vec(&bindings).map_err(|_| HostOpenError::InvalidBindings)?;
        let temp = root.join("ipc-sessions.tmp");
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&temp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(temp, path)?;
        File::open(root)?.sync_all()?;
    }
    Ok(grants)
}
impl IpcHost {
    /// Startup filesystem work and the worker's recovery handshake run off the async executor.
    pub async fn open(root: PathBuf, config: HostConfig) -> Result<Self, HostOpenError> {
        tauri::async_runtime::spawn_blocking(move || Self::open_blocking(root, config))
            .await
            .map_err(|_| HostOpenError::Async)?
    }
    fn open_blocking(root: PathBuf, config: HostConfig) -> Result<Self, HostOpenError> {
        if config.windows.is_empty() || config.windows.len() > 64 {
            return Err(HostOpenError::InvalidPolicy);
        }
        let mut labels = std::collections::BTreeSet::new();
        if config
            .windows
            .iter()
            .any(|w| !valid_label(&w.label) || !labels.insert(w.label.clone()))
        {
            return Err(HostOpenError::InvalidPolicy);
        }
        let dev = config
            .dev_origin
            .map(|s| {
                s.parse::<tauri::Url>()
                    .map_err(|_| HostOpenError::InvalidPolicy)
            })
            .transpose()?;
        if dev.as_ref().is_some_and(|u| {
            !matches!(u.scheme(), "http" | "https")
                || !matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
                || !u.username().is_empty()
                || u.password().is_some()
                || u.path() != "/"
                || u.query().is_some()
                || u.fragment().is_some()
        }) {
            return Err(HostOpenError::InvalidPolicy);
        }
        let surfaces = threex_renderer::native::NativeSurfaces::default();
        let owner = JournalWorker::start_with_surfaces(
            DocumentStore::new(&root),
            config.worker,
            surfaces.clone(),
        )
        .map_err(HostOpenError::Worker)?;
        let document = owner.initial_state.document_id;
        let grants = load_bindings(&root, document, &config.windows)?;
        let batches = Arc::new(batch_jobs::Jobs::open(&root, document.to_string())?);
        let client = owner.client();
        let ingress = Arc::new(Mutex::new(Ingress {
            batch_panels: BTreeMap::new(),
            proposal_viewports: BTreeMap::new(),
            viewport_picks: BTreeMap::new(),
            next: 1,
            grants,
            stopped: false,
        }));
        let pending = Arc::new(tokio::sync::Semaphore::new(64));
        let scheduler = redraw::Scheduler::start(ingress.clone(), client.clone(), pending.clone())
            .map_err(HostOpenError::Scheduler)?;
        let asset_wake = scheduler.handle();
        surfaces.set_asset_waker(Arc::new(move |handle| asset_wake.invalidate_target(handle)));
        let wake = scheduler.handle();
        surfaces.set_scene_waker(Arc::new(move || wake.invalidate_all()));
        Ok(Self {
            saved_store: Arc::new(DocumentStore::new(root)),
            comparison_slot: Arc::new(tokio::sync::Semaphore::new(1)),
            client,
            owner: Mutex::new(Some(owner)),
            document,
            ingress,
            pending,
            dev,
            surfaces,
            scheduler: Arc::new(scheduler),
            batches,
            #[cfg(all(
                feature = "asset-job-dialog",
                not(any(target_os = "android", target_os = "ios"))
            ))]
            batch_selections: Arc::default(),
            #[cfg(all(
                feature = "asset-job-dialog",
                not(any(target_os = "android", target_os = "ios"))
            ))]
            batch_routes: Mutex::default(),
        })
    }
    fn trusted_url(&self, url: &tauri::Url) -> bool {
        if !url.username().is_empty() || url.password().is_some() {
            return false;
        }
        (url.port().is_none()
            && ((url.scheme() == "tauri" && url.host_str() == Some("localhost"))
                || (matches!(url.scheme(), "http" | "https")
                    && url.host_str() == Some("tauri.localhost"))))
            || self.dev.as_ref().is_some_and(|dev| {
                url.scheme() == dev.scheme()
                    && url.host_str() == dev.host_str()
                    && url.port_or_known_default() == dev.port_or_known_default()
            })
    }
    /// Let a docked workspace present the floating panel's existing batch jobs and selection.
    /// This delegation applies only to asset batch IPC.
    pub fn bind_docked_asset_jobs(&self, workspace: &str, panel: &str) -> Result<(), ErrorDto> {
        let error = |code| ErrorDto::host(code, Locale::En);
        let mut ingress = self.ingress.lock().map_err(|_| error("stopped"))?;
        if ingress.stopped
            || workspace == panel
            || !ingress.grants.contains_key(workspace)
            || !ingress.grants.contains_key(panel)
        {
            return Err(error("forbidden"));
        }
        if ingress.batch_panels.contains_key(workspace)
            || ingress.batch_panels.contains_key(panel)
            || ingress
                .batch_panels
                .values()
                .any(|target| target == workspace || target == panel)
        {
            return Err(error("invalid_request"));
        }
        ingress.batch_panels.insert(workspace.into(), panel.into());
        Ok(())
    }
    /// Trusted Rust host may revoke a window. Previously accepted edits still finish.
    pub fn revoke_window(&self, label: &str) -> Result<(), ErrorDto> {
        let mut ingress = self
            .ingress
            .lock()
            .map_err(|_| ErrorDto::host("stopped", Locale::En))?;
        #[cfg(all(
            feature = "asset-job-dialog",
            not(any(target_os = "android", target_os = "ios"))
        ))]
        self.batch_selections
            .lock()
            .map_err(|_| ErrorDto::host("stopped", Locale::En))?
            .remove(label);
        #[cfg(all(
            feature = "asset-job-dialog",
            not(any(target_os = "android", target_os = "ios"))
        ))]
        self.invalidate_batch_pick(label, None)?;
        let result = self.batches.revoke(label);
        ingress.viewport_picks.remove(label);
        if let Some(grant) = ingress.grants.remove(label)
            && let Some(handle) = grant.surface
        {
            self.scheduler.handle().remove(label, handle);
            let _ = self.surfaces.detach(handle);
        }
        result
    }
    /// Stop ingress, drain accepted requests and join the worker off the async executor.
    pub async fn shutdown(&self) -> Result<(), ErrorDto> {
        self.ingress
            .lock()
            .map_err(|_| ErrorDto::host("stopped", Locale::En))?
            .stopped = true;
        let scheduler = self.scheduler.stop();
        let batches = self.batches.clone();
        tauri::async_runtime::spawn_blocking(move || {
            batches.stop();
            if let Some(join) = scheduler {
                let _ = join.join();
            }
        })
        .await
        .map_err(|_| ErrorDto::host("stopped", Locale::En))?;
        let owner = self
            .owner
            .lock()
            .map_err(|_| ErrorDto::host("stopped", Locale::En))?
            .take();
        if let Some(owner) = owner {
            tauri::async_runtime::spawn_blocking(move || owner.shutdown())
                .await
                .map_err(|_| ErrorDto::host("stopped", Locale::En))?
                .map_err(|_| ErrorDto::host("stopped", Locale::En))?;
        }
        self.surfaces
            .clear()
            .map_err(|_| ErrorDto::host("surface_unavailable", Locale::En))?;
        Ok(())
    }
    async fn dispatch(
        &self,
        label: &str,
        url: &tauri::Url,
        payload: serde_json::Value,
    ) -> Result<IpcReply, ErrorDto> {
        let locale = Locale::hint(&payload);
        if !self.trusted_url(url) {
            return Err(ErrorDto::host("forbidden", locale));
        }
        {
            let ingress = self
                .ingress
                .lock()
                .map_err(|_| ErrorDto::host("stopped", locale))?;
            if ingress.stopped {
                return Err(ErrorDto::host("stopped", locale));
            }
            if !ingress.grants.contains_key(label) {
                return Err(ErrorDto::host("forbidden", locale));
            }
        }
        let request: IpcRequest = serde_json::from_value(payload)
            .map_err(|_| ErrorDto::host("invalid_request", locale))?;
        if let IpcRequest::ProposalSelection { document_id, .. } = &request {
            if document_id.parse::<DocumentId>().ok() != Some(self.document) {
                return Err(ErrorDto::host("document_mismatch", locale));
            }
            return self.inspect_proposal_selection(label, locale);
        }
        let permit = if matches!(&request, IpcRequest::ClearPick { .. }) {
            None
        } else {
            match self.pending.clone().try_acquire_owned() {
                Ok(permit) => Some(permit),
                Err(_) => {
                    if matches!(&request, IpcRequest::Pick {document_id, ..} if document_id.parse::<DocumentId>().ok() == Some(self.document))
                        && let Ok(mut ingress) = self.ingress.lock()
                        && !ingress.stopped
                        && ingress.grants.contains_key(label)
                    {
                        ingress.viewport_picks.remove(label);
                        #[cfg(all(
                            feature = "asset-job-dialog",
                            not(any(target_os = "android", target_os = "ios"))
                        ))]
                        self.invalidate_batch_pick(label, None)?;
                    }
                    return Err(ErrorDto::host("queue_full", locale));
                }
            }
        };
        if let IpcRequest::SavedChanges { document_id, .. } = &request {
            if document_id.parse::<DocumentId>().ok() != Some(self.document) {
                return Err(ErrorDto::host("document_mismatch", locale));
            }
            let slot = self
                .comparison_slot
                .clone()
                .try_acquire_owned()
                .map_err(|_| ErrorDto::host("queue_full", locale))?;
            let store = Arc::clone(&self.saved_store);
            let changes = tauri::async_runtime::spawn_blocking(move || {
                let _slot = slot;
                store.latest_saved_changes()
            })
            .await
            .map_err(|_| ErrorDto::host("stopped", locale))?
            .map_err(|_| ErrorDto::host("saved_changes_unavailable", locale))?;
            if changes.as_ref().is_some_and(|diff| {
                diff.document_id.as_ref().and_then(|id| id.parse().ok()) != Some(self.document)
            }) {
                return Err(ErrorDto::host("document_mismatch", locale));
            }
            return Ok(IpcReply::SavedChanges {
                changes: changes.map(Box::new),
            });
        }
        if let IpcRequest::AssetBatch { document_id, .. }
        | IpcRequest::ListAssetBatches { document_id, .. }
        | IpcRequest::ClearPick { document_id, .. } = &request
        {
            let mut ingress = self
                .ingress
                .lock()
                .map_err(|_| ErrorDto::host("stopped", locale))?;
            if ingress.stopped {
                return Err(ErrorDto::host("stopped", locale));
            }
            if !ingress.grants.contains_key(label) {
                return Err(ErrorDto::host("forbidden", locale));
            }
            if document_id.parse::<DocumentId>().ok() != Some(self.document) {
                return Err(ErrorDto::host("document_mismatch", locale));
            }
            if matches!(request, IpcRequest::ClearPick { .. }) {
                ingress.viewport_picks.remove(label);
                #[cfg(all(
                    feature = "asset-job-dialog",
                    not(any(target_os = "android", target_os = "ios"))
                ))]
                self.invalidate_batch_pick(label, None)?;
                return Ok(IpcReply::PickCleared);
            }
            let owner = ingress.batch_owner(label, locale)?;
            let IpcRequest::AssetBatch { job, action, .. } = &request else {
                #[cfg(not(all(
                    feature = "asset-job-dialog",
                    not(any(target_os = "android", target_os = "ios"))
                )))]
                let selection = None;
                #[cfg(all(
                    feature = "asset-job-dialog",
                    not(any(target_os = "android", target_os = "ios"))
                ))]
                let selection = self
                    .batch_selections
                    .lock()
                    .map_err(|_| ErrorDto::host("stopped", locale))?
                    .get(owner)
                    .map(|selected| {
                        format!(
                            "{} · r{}",
                            selected.reference.id(),
                            selected.reference.revision()
                        )
                    });
                return self
                    .batches
                    .list(owner, locale)
                    .map(|jobs| IpcReply::AssetBatches { jobs, selection });
            };
            let id = job
                .parse::<u64>()
                .map_err(|_| ErrorDto::host("invalid_request", locale))?;
            return self
                .batches
                .command(owner, id, *action, locale)
                .map(|job| IpcReply::AssetBatch { job });
        }
        let (receiver, hello, session, scheduled) = {
            let mut ingress = self
                .ingress
                .lock()
                .map_err(|_| ErrorDto::host("stopped", locale))?;
            if ingress.stopped {
                return Err(ErrorDto::host("stopped", locale));
            }
            let grant = ingress
                .grants
                .get(label)
                .ok_or_else(|| ErrorDto::host("forbidden", locale))?
                .clone();
            let verify = |id: &str| {
                if id.parse::<DocumentId>().ok() == Some(self.document) {
                    Ok(())
                } else {
                    Err(ErrorDto::host("document_mismatch", locale))
                }
            };
            let edit_permission = || {
                if grant.access == Access::Editor {
                    Ok(())
                } else {
                    Err(ErrorDto::host("forbidden", locale))
                }
            };
            let hello = matches!(request, IpcRequest::Hello { .. });
            let mut scheduled = false;
            let action = match request {
                IpcRequest::ProposalSelection { .. }
                | IpcRequest::SavedChanges { .. }
                | IpcRequest::AssetBatch { .. }
                | IpcRequest::ListAssetBatches { .. }
                | IpcRequest::ClearPick { .. } => {
                    unreachable!()
                }
                IpcRequest::Draw {
                    document_id,
                    camera,
                    ..
                } => {
                    verify(&document_id)?;
                    if !camera.iter().all(|v| v.is_finite()) {
                        return Err(ErrorDto::host("invalid_request", locale));
                    }
                    let handle = grant
                        .surface
                        .ok_or_else(|| ErrorDto::host("surface_stale", locale))?;
                    scheduled = self
                        .scheduler
                        .camera(label, handle, camera)
                        .map_err(|e| ErrorDto::host(&e.code, locale))?;
                    if scheduled {
                        WorkerAction::ViewCamera {
                            target: handle,
                            camera: camera.map(f32::to_bits),
                        }
                    } else {
                        WorkerAction::Render(threex_renderer::native::SurfaceRequest {
                            handle,
                            op: threex_renderer::native::SurfaceOp::Draw {
                                camera: camera.map(f32::to_bits),
                            },
                        })
                    }
                }
                IpcRequest::Pick {
                    document_id,
                    origin,
                    direction,
                    ..
                } => {
                    verify(&document_id)?;
                    if !origin.iter().chain(&direction).all(|v| v.is_finite())
                        || direction == [0.; 3]
                    {
                        return Err(ErrorDto::host("invalid_request", locale));
                    }
                    let target = grant
                        .surface
                        .ok_or_else(|| ErrorDto::host("surface_stale", locale))?;
                    let token = ingress.next;
                    ingress.viewport_picks.insert(
                        label.into(),
                        ViewportPick::Pending {
                            token,
                            surface: target,
                        },
                    );
                    #[cfg(all(
                        feature = "asset-job-dialog",
                        not(any(target_os = "android", target_os = "ios"))
                    ))]
                    self.invalidate_batch_pick(label, Some(ingress.next))?;
                    let [x, y, z] = origin;
                    let [dx, dy, dz] = direction;
                    WorkerAction::BeginPick {
                        target,
                        ray: [x, y, z, dx, dy, dz].map(f32::to_bits),
                    }
                }
                IpcRequest::PollPick {
                    document_id, token, ..
                } => {
                    verify(&document_id)?;
                    let token = token
                        .parse::<u64>()
                        .ok()
                        .filter(|token| *token > 0)
                        .ok_or_else(|| ErrorDto::host("invalid_request", locale))?;
                    let target = grant
                        .surface
                        .ok_or_else(|| ErrorDto::host("surface_stale", locale))?;
                    WorkerAction::PollPick { target, token }
                }
                IpcRequest::Hello { .. } => WorkerAction::Inspect,
                IpcRequest::Inspect { document_id, .. } => {
                    verify(&document_id)?;
                    WorkerAction::Inspect
                }
                IpcRequest::ContentHash { document_id, .. } => {
                    verify(&document_id)?;
                    WorkerAction::InspectContentHash
                }
                IpcRequest::Session { document_id, .. } => {
                    verify(&document_id)?;
                    edit_permission()?;
                    WorkerAction::InspectSession {
                        session_id: grant.session.unwrap(),
                    }
                }
                IpcRequest::Save { document_id, .. } => {
                    verify(&document_id)?;
                    edit_permission()?;
                    WorkerAction::Save
                }
                IpcRequest::ReviewProposal {
                    document_id,
                    base_revision,
                    selection,
                    pick_token,
                    edits,
                    ..
                } => {
                    verify(&document_id)?;
                    edit_permission()?;
                    let base_revision = dto::number(&base_revision)
                        .ok_or_else(|| ErrorDto::host("invalid_request", locale))?;
                    let (selection, viewport) = if let Some(viewport) =
                        ingress.proposal_viewport(label)
                    {
                        let pick = self
                            .confirmed_pick(&ingress, viewport)
                            .filter(|pick| {
                                selection.is_empty()
                                    && pick_token.as_deref().and_then(dto::number)
                                        == Some(pick.token)
                                    && base_revision == pick.revision
                            })
                            .ok_or_else(|| ErrorDto::host("proposal_selection_changed", locale))?;
                        ([pick.entity].into(), Some(pick.guard()))
                    } else {
                        if pick_token.is_some() {
                            return Err(ErrorDto::host("proposal_selection_changed", locale));
                        }
                        (selection.into_iter().collect(), None)
                    };
                    WorkerAction::ReviewProposal {
                        session_id: grant.session.unwrap(),
                        base_revision,
                        selection,
                        edits: edits.into_iter().map(Into::into).collect(),
                        viewport,
                    }
                }
                IpcRequest::ApproveProposal {
                    document_id, token, ..
                } => {
                    verify(&document_id)?;
                    edit_permission()?;
                    WorkerAction::ApproveProposal {
                        session_id: grant.session.unwrap(),
                        viewport_required: ingress.proposal_viewport(label).is_some(),
                        token: token
                            .parse()
                            .map_err(|_| ErrorDto::host("invalid_request", locale))?,
                    }
                }
                IpcRequest::Edit {
                    document_id,
                    session_id,
                    sequence,
                    action,
                    ..
                } => {
                    verify(&document_id)?;
                    edit_permission()?;
                    if session_id.parse::<SessionId>().ok() != grant.session {
                        return Err(ErrorDto::host("session_forbidden", locale));
                    }
                    let sequence = dto::number(&sequence)
                        .filter(|&n| n > 0)
                        .ok_or_else(|| ErrorDto::host("invalid_request", locale))?;
                    WorkerAction::Protocol(ProtocolRequest {
                        protocol_version: threex_storage::REQUEST_PROTOCOL_VERSION,
                        document_id: self.document,
                        session_id: grant.session.unwrap(),
                        sequence,
                        action: action.protocol(locale)?,
                    })
                }
            };
            let id = ingress.next;
            let next = id
                .checked_add(1)
                .ok_or_else(|| ErrorDto::host("stopped", locale))?;
            let receiver = self
                .client
                .try_submit(WorkerRequest { id, action })
                .map_err(|e| {
                    ErrorDto::host(
                        if e.code == threex_storage::WorkerCode::QueueFull {
                            "queue_full"
                        } else {
                            "stopped"
                        },
                        locale,
                    )
                })?;
            ingress.next = next;
            (receiver, hello, grant.session, scheduled)
        };
        // Dropping the frontend response does not cancel accepted durable operations.
        let reply = tauri::async_runtime::spawn_blocking(move || {
            let _permit = permit;
            receiver.recv()
        })
        .await
        .map_err(|_| ErrorDto::host("stopped", locale))?
        .map_err(|_| ErrorDto::host("stopped", locale))?;
        let outcome = reply
            .result
            .map_err(|failure| ErrorDto::worker(failure, locale))?;
        Ok(match outcome {
            WorkerOutcome::ProposalReviewed {
                token,
                revision,
                changes,
            } => IpcReply::ProposalReviewed {
                token: token.to_string(),
                revision: revision.to_string(),
                changes: changes.into_iter().map(Into::into).collect(),
            },
            WorkerOutcome::Picking {
                token,
                status,
                asset,
                state,
            } => {
                use threex_storage::scene_picking::{PickPoll, ScenePickResult};
                let exact = match &status {
                    PickPoll::Ready(ScenePickResult::Exact(Some((id, _)))) => {
                        Some((*id, state.revision))
                    }
                    _ => None,
                };
                let current = self.publish_viewport_pick(
                    label,
                    token,
                    status == PickPoll::Pending,
                    exact,
                    locale,
                )?;
                #[cfg(all(
                    feature = "asset-job-dialog",
                    not(any(target_os = "android", target_os = "ios"))
                ))]
                if current {
                    self.publish_batch_pick(label, token, asset)?;
                }
                #[cfg(not(all(
                    feature = "asset-job-dialog",
                    not(any(target_os = "android", target_os = "ios"))
                )))]
                let _ = asset;
                let status = if current { status } else { PickPoll::Stale };
                let (status, hit, unresolved_distance) = match status {
                    PickPoll::Pending => ("pending", None, None),
                    PickPoll::Stale => ("stale", None, None),
                    PickPoll::Stopped => return Err(ErrorDto::host("stopped", locale)),
                    PickPoll::Ready(ScenePickResult::Exact(hit)) => ("exact", hit, None),
                    PickPoll::Ready(ScenePickResult::Incomplete {
                        verified_hit,
                        unresolved_distance,
                        ..
                    }) => ("incomplete", verified_hit, Some(unresolved_distance)),
                };
                IpcReply::Picking {
                    token: token.to_string(),
                    status,
                    hit: hit.map(|(entity, hit)| dto::PickHitDto {
                        entity,
                        page: hit.page,
                        triangle: hit.triangle,
                        distance: hit.distance,
                    }),
                    unresolved_distance,
                    state: state.into(),
                }
            }
            WorkerOutcome::Rendered { result, state } => {
                surface::frame_reply(result, state, locale)?
            }
            WorkerOutcome::State(state) if scheduled => IpcReply::Frame {
                status: "scheduled",
                state: state.into(),
            },
            WorkerOutcome::State(state) if hello => IpcReply::Hello {
                state: state.into(),
                session_id: session.map(|s| s.to_string()),
            },
            WorkerOutcome::State(state) => IpcReply::State {
                state: state.into(),
            },
            WorkerOutcome::Protocol {
                revision,
                replayed,
                state,
            } => IpcReply::Edited {
                revision: revision.to_string(),
                replayed,
                state: state.into(),
            },
            WorkerOutcome::Saved { generation, state } => IpcReply::Saved {
                generation: generation.to_string(),
                state: state.into(),
            },
            WorkerOutcome::Session {
                sequence,
                status,
                state,
                ..
            } => IpcReply::Session {
                sequence: sequence.map(|v| v.to_string()),
                status: status.map(|s| match s {
                    SessionStatus::Active { .. } => "active",
                    SessionStatus::Closed { .. } => "closed",
                }),
                state: state.into(),
            },
            WorkerOutcome::ContentHash { hash, state } => IpcReply::ContentHash {
                hash: hash.to_string(),
                version: threex_core::CONTENT_HASH_VERSION,
                state: state.into(),
            },
            _ => return Err(ErrorDto::host("stopped", locale)),
        })
    }
}
pub mod commands {
    use super::*;
    /// Tauri injects the caller Webview and managed host; neither comes from request JSON.
    #[tauri::command]
    pub async fn document_ipc<R: Runtime>(
        webview: tauri::Webview<R>,
        host: tauri::State<'_, IpcHost>,
        payload: serde_json::Value,
    ) -> Result<IpcReply, ErrorDto> {
        if webview.window().label() != webview.label() {
            return Err(ErrorDto::host("forbidden", Locale::hint(&payload)));
        }
        let url = webview
            .url()
            .map_err(|_| ErrorDto::host("forbidden", Locale::hint(&payload)))?;
        host.dispatch(webview.label(), &url, payload).await
    }
}
fn has_remote_scope(scopes: Option<&[tauri::utils::acl::resolved::ResolvedCommand]>) -> bool {
    scopes.is_some_and(|scopes| {
        scopes.iter().any(|s| {
            matches!(
                s.context,
                tauri::utils::acl::ExecutionContext::Remote { .. }
            )
        })
    })
}
/// Compose this handler with other app handlers if needed. It also rejects explicitly granted remote ACL contexts.
pub fn invoke_handler<R: Runtime>() -> impl Fn(tauri::ipc::Invoke<R>) -> bool + Send + Sync + 'static
{
    let generated: fn(tauri::ipc::Invoke<R>) -> bool =
        tauri::generate_handler![commands::document_ipc, panels::workspace_panel];
    #[cfg(all(
        feature = "asset-job-dialog",
        not(any(target_os = "android", target_os = "ios"))
    ))]
    let batch_registration: fn(tauri::ipc::Invoke<R>) -> bool =
        tauri::generate_handler![batch_registration::register_selected_asset_batch];
    move |invoke: tauri::ipc::Invoke<R>| {
        let name = invoke.message.command();
        if matches!(
            name,
            "document_ipc" | "register_selected_asset_batch" | "workspace_panel"
        ) && has_remote_scope(invoke.acl.as_deref())
        {
            invoke
                .resolver
                .reject(ErrorDto::host("forbidden", Locale::En));
            return true;
        }
        #[cfg(all(
            feature = "asset-job-dialog",
            not(any(target_os = "android", target_os = "ios"))
        ))]
        if name == "register_selected_asset_batch" {
            return batch_registration(invoke);
        }
        generated(invoke)
    }
}
/// Creates a standalone top-level webview window on the Tauri event loop.
pub fn create_webview_window<R: Runtime>(
    app: &tauri::AppHandle<R>,
    label: &str,
    url: tauri::WebviewUrl,
) -> tauri::Result<tauri::WebviewWindow<R>> {
    tauri::WebviewWindowBuilder::new(app, label, url).build()
}

/// Registers the command handlers and managed application host.
pub fn attach<R: Runtime>(builder: tauri::Builder<R>, host: IpcHost) -> tauri::Builder<R> {
    #[cfg(all(
        feature = "asset-job-dialog",
        not(any(target_os = "android", target_os = "ios"))
    ))]
    let builder = builder.plugin(tauri_plugin_dialog::init());
    builder
        .manage(host)
        .on_window_event(WorkspacePanels::on_window_event)
        .invoke_handler(invoke_handler())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::{
        future::Future,
        sync::atomic::{AtomicU64, Ordering},
    };
    use tauri::{
        Manager,
        ipc::{CallbackFn, InvokeBody},
        test::{MockRuntime, mock_builder, mock_context, noop_assets},
        webview::InvokeRequest,
    };
    static NEXT: AtomicU64 = AtomicU64::new(0);
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!(
                "threex-ipc-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn config() -> HostConfig {
        HostConfig {
            windows: vec![
                WindowGrant {
                    label: "main".into(),
                    access: Access::Editor,
                },
                WindowGrant {
                    label: "panel".into(),
                    access: Access::Editor,
                },
                WindowGrant {
                    label: "viewer".into(),
                    access: Access::ReadOnly,
                },
            ],
            ..Default::default()
        }
    }
    fn open(t: &Temp) -> IpcHost {
        tauri::async_runtime::block_on(IpcHost::open(t.0.clone(), config())).unwrap()
    }
    fn app(t: &Temp) -> tauri::App<MockRuntime> {
        attach(mock_builder(), open(t))
            .build(mock_context(noop_assets()))
            .unwrap()
    }
    fn view(app: &tauri::App<MockRuntime>, label: &str) -> tauri::WebviewWindow<MockRuntime> {
        tauri::WebviewWindowBuilder::new(app, label, tauri::WebviewUrl::App("index.html".into()))
            .build()
            .unwrap()
    }
    fn ipc_origin(
        w: &tauri::WebviewWindow<MockRuntime>,
        payload: Value,
        origin: &str,
    ) -> Result<Value, Value> {
        tauri::test::get_ipc_response(
            w,
            InvokeRequest {
                cmd: "document_ipc".into(),
                callback: CallbackFn(0),
                error: CallbackFn(1),
                url: origin.parse().unwrap(),
                body: InvokeBody::Json(json!({"payload":payload})),
                headers: Default::default(),
                invoke_key: tauri::test::INVOKE_KEY.into(),
            },
        )
        .map(|b| b.deserialize::<Value>().unwrap())
    }
    fn ipc(w: &tauri::WebviewWindow<MockRuntime>, payload: Value) -> Result<Value, Value> {
        ipc_origin(w, payload, "tauri://localhost")
    }
    fn hello(w: &tauri::WebviewWindow<MockRuntime>) -> Value {
        ipc(w, json!({"type":"hello"})).unwrap()
    }
    fn command(id: u32) -> Vec<u8> {
        let mut b = vec![0; 64];
        b[..4].copy_from_slice(&1u32.to_le_bytes());
        b[4..8].copy_from_slice(&id.to_le_bytes());
        b
    }
    fn edit(hello: &Value, seq: &str, revision: &str, id: u32) -> Value {
        json!({"type":"edit","document_id":hello["state"]["document_id"],"session_id":hello["session_id"],"sequence":seq,"action":{"type":"commit","expected_revision":revision,"commands":command(id)}})
    }
    fn shutdown(app: &tauri::App<MockRuntime>) {
        tauri::async_runtime::block_on(app.state::<IpcHost>().shutdown()).unwrap();
    }
    #[test]
    fn real_tauri_invoke_shares_rust_owner_and_replays_after_restart() {
        let t = Temp::new();
        let a = app(&t);
        let main = view(&a, "main");
        let panel = view(&a, "panel");
        let h = hello(&main);
        let p = hello(&panel);
        assert_eq!(h["state"]["document_id"], p["state"]["document_id"]);
        assert_ne!(h["session_id"], p["session_id"]);
        let first = edit(&h, "1", "0", 1);
        let second = edit(&p, "1", "1", 2);
        assert_eq!(ipc(&main, first.clone()).unwrap()["revision"], "1");
        assert_eq!(ipc(&panel, second.clone()).unwrap()["revision"], "2");
        ipc(
            &panel,
            json!({"type":"save","document_id":h["state"]["document_id"]}),
        )
        .unwrap();
        main.close().unwrap();
        assert_eq!(
            ipc(
                &panel,
                json!({"type":"inspect","document_id":h["state"]["document_id"]})
            )
            .unwrap()["state"]["objects"],
            2
        );
        shutdown(&a);
        drop(a);
        let a = app(&t);
        let main = view(&a, "main");
        let panel = view(&a, "panel");
        assert_eq!(hello(&main)["session_id"], h["session_id"]);
        for (view, request, revision) in [(&main, first, "1"), (&panel, second, "2")] {
            let r = ipc(view, request).unwrap();
            assert_eq!(r["revision"], revision);
            assert_eq!(r["replayed"], true);
            assert_eq!(r["state"]["revision"], "2");
            assert_eq!(r["state"]["successful_sync_groups"], "0");
        }
        shutdown(&a);
        assert_eq!(
            DocumentStore::new(&t.0)
                .load()
                .unwrap()
                .document
                .scene()
                .len(),
            2
        );
    }
    #[test]
    fn proposal_previews_are_scoped_to_editor_and_revision_and_apply_once() {
        let t = Temp::new();
        let a = app(&t);
        let main = view(&a, "main");
        let other = view(&a, "panel");
        let viewer = view(&a, "viewer");
        let h = hello(&main);
        let other_hello = hello(&other);
        let id = &h["state"]["document_id"];
        ipc(&main, edit(&h, "1", "0", 10)).unwrap();
        let review = |revision: &str, selection: u32| {
            json!({"type":"review_proposal","document_id":id,"base_revision":revision,
                "selection":[selection],"edits":[{"target":10,"position":[4,2,1]}]})
        };
        let approve = |result: &Value| json!({"type":"approve_proposal","document_id":id,"token":result["token"]});
        assert_eq!(
            ipc(&main, review("1", 20)).unwrap_err()["code"],
            "invalid_command"
        );
        let mut unselected = review("1", 10);
        unselected["edits"][0]["target"] = json!(20);
        assert_eq!(
            ipc(&main, unselected).unwrap_err()["code"],
            "proposal_outside_selection"
        );
        assert_eq!(
            ipc(&viewer, review("1", 10)).unwrap_err()["code"],
            "forbidden"
        );
        let first = ipc(&main, review("1", 10)).unwrap();
        assert_eq!(
            first["changes"][0]["attributes"]["position"]["before"],
            json!([0.0, 0.0, 0.0])
        );
        assert_eq!(
            first["changes"][0]["attributes"]["position"]["after"],
            json!([4.0, 2.0, 1.0])
        );
        assert_eq!(hello(&main)["state"]["revision"], "1");
        assert_eq!(
            ipc(&other, approve(&first)).unwrap_err()["code"],
            "proposal_unavailable"
        );
        assert_eq!(
            ipc(&viewer, approve(&first)).unwrap_err()["code"],
            "forbidden"
        );

        ipc(&other, edit(&other_hello, "1", "1", 20)).unwrap();
        let stale = ipc(&main, approve(&first)).unwrap_err();
        assert_eq!(stale["code"], "revision_conflict");
        assert_eq!(stale["observed_revision"], "2");
        let replaced = ipc(&main, review("2", 10)).unwrap();
        let reviewed = ipc(&main, review("2", 10)).unwrap();
        assert_eq!(
            ipc(&main, approve(&replaced)).unwrap_err()["code"],
            "proposal_unavailable"
        );
        let approval = approve(&reviewed);
        assert_eq!(ipc(&main, approval.clone()).unwrap()["revision"], "3");
        let replay = ipc(&main, approval.clone()).unwrap();
        assert_eq!(replay["replayed"], true);
        assert_eq!(replay["state"]["successful_sync_groups"], "3");
        shutdown(&a);
        drop(a);

        let a = app(&t);
        let main = view(&a, "main");
        assert_eq!(
            ipc(&main, approval).unwrap_err()["code"],
            "proposal_unavailable"
        );
        assert_eq!(hello(&main)["state"]["revision"], "3");
        let undo = json!({"type":"edit","document_id":id,"session_id":h["session_id"],
            "sequence":"3","action":{"type":"undo","expected_revision":"3"}});
        assert_eq!(ipc(&main, undo).unwrap()["revision"], "4");
        shutdown(&a);
        let loaded = DocumentStore::new(&t.0).load().unwrap();
        assert_eq!(
            loaded.document.scene().object(10).unwrap().position,
            [0.; 3]
        );
        assert!(loaded.document.scene().object(20).is_some());
    }

    #[test]
    fn viewport_proposal_scope_rejects_stale_results_and_surface_replacement() {
        let t = Temp::new();
        let a = app(&t);
        let main = view(&a, "main");
        let viewport = view(&a, "viewer");
        let h = hello(&main);
        let id = &h["state"]["document_id"];
        let host = a.state::<IpcHost>();
        let log = Arc::new(Mutex::new(ScheduledLog::default()));
        ipc(&main, edit(&h, "1", "0", 10)).unwrap();
        host.bind_proposal_viewport("main", "viewer").unwrap();
        host.attach_surface("viewer", 1, scheduled_backend(&log), 64, 64)
            .unwrap();
        let start = || {
            let reply = ipc(
                &viewport,
                json!({"type":"pick","document_id":id,"origin":[0,0,1],"direction":[0,0,-1]}),
            )
            .unwrap();
            reply["token"].as_str().unwrap().parse::<u64>().unwrap()
        };
        let inspect_scope =
            || ipc(&main, json!({"type":"proposal_selection","document_id":id})).unwrap();
        let old = start();
        let current = start();
        assert!(
            !host
                .publish_viewport_pick("viewer", old, false, Some((10, 1)), Locale::En)
                .unwrap()
        );
        assert!(inspect_scope()["selection"].is_null());
        assert!(
            host.publish_viewport_pick("viewer", current, false, Some((10, 1)), Locale::En)
                .unwrap()
        );
        assert_eq!(inspect_scope()["selection"]["entity"], 10);
        let review = |token| {
            ipc(
                &main,
                json!({
                    "type":"review_proposal","document_id":id,"base_revision":"1",
                    "pick_token":token,"edits":[{"target":10,"visible":false}],
                }),
            )
        };
        assert_eq!(
            review(old.to_string()).unwrap_err()["code"],
            "proposal_selection_changed"
        );
        let reviewed = review(current.to_string()).unwrap();
        let approve = || {
            ipc(
                &main,
                json!({"type":"approve_proposal","document_id":id,"token":reviewed["token"]}),
            )
        };
        host.attach_surface("viewer", 1, scheduled_backend(&log), 64, 64)
            .unwrap();
        assert_eq!(approve().unwrap_err()["code"], "proposal_selection_changed");
        assert!(inspect_scope()["selection"].is_null());

        let current = start();
        assert!(
            host.publish_viewport_pick("viewer", current, false, Some((10, 1)), Locale::En)
                .unwrap()
        );
        let permits = host.pending.clone().try_acquire_many_owned(64).unwrap();
        let blocked = ipc(
            &viewport,
            json!({"type":"pick","document_id":id,"origin":[0,0,1],"direction":[0,0,-1]}),
        );
        assert_eq!(blocked.unwrap_err()["code"], "queue_full");
        assert!(inspect_scope()["selection"].is_null());
        drop(permits);
        let current = start();
        assert!(
            host.publish_viewport_pick("viewer", current, false, Some((10, 1)), Locale::En)
                .unwrap()
        );
        let token = review(current.to_string()).unwrap()["token"].clone();
        let apply = json!({"type":"approve_proposal","document_id":id,"token":token});
        assert_eq!(ipc(&main, apply.clone()).unwrap()["revision"], "2");
        ipc(&viewport, json!({"type":"clear_pick","document_id":id})).unwrap();
        let replay = ipc(&main, apply).unwrap();
        assert_eq!(replay["replayed"], true);
        assert_eq!(replay["state"]["revision"], "2");
        assert_eq!(replay["state"]["successful_sync_groups"], "2");
        shutdown(&a);
    }

    #[test]
    fn saved_comparison_is_read_only_scoped_and_survives_restart() {
        let t = Temp::new();
        let a = app(&t);
        let main = view(&a, "main");
        let viewer = view(&a, "viewer");
        let h = hello(&main);
        let id = &h["state"]["document_id"];
        let compare = json!({"type":"saved_changes","document_id":id});
        let save = json!({"type":"save","document_id":id});
        assert!(ipc(&viewer, compare.clone()).unwrap()["changes"].is_null());
        assert_eq!(ipc(&viewer, save.clone()).unwrap_err()["code"], "forbidden");
        assert_eq!(
            ipc(
                &viewer,
                json!({"type":"saved_changes","document_id":"other"})
            )
            .unwrap_err()["code"],
            "document_mismatch"
        );
        ipc(&main, save.clone()).unwrap();
        ipc(&main, edit(&h, "1", "0", 42)).unwrap();
        ipc(&main, save).unwrap();
        let result = ipc(&viewer, compare.clone()).unwrap();
        assert_eq!(result["changes"]["details"][0]["id"], 42);
        shutdown(&a);
        drop(a);
        let a = app(&t);
        assert_eq!(ipc(&view(&a, "viewer"), compare).unwrap(), result);
        shutdown(&a);
    }
    #[test]
    fn localized_durable_error_dto_is_identical_after_state_change_and_restart() {
        let t = Temp::new();
        let a = app(&t);
        let w = view(&a, "main");
        let h = hello(&w);
        let bad = json!({"type":"edit","document_id":h["state"]["document_id"],"session_id":h["session_id"],"sequence":"1","locale":"ja","action":{"type":"undo","expected_revision":"0"}});
        let original = ipc(&w, bad.clone()).unwrap_err();
        assert_eq!(original["code"], "no_history");
        assert_eq!(original["observed_revision"], "0");
        assert_eq!(original["retry"], "new_request");
        assert!(original["message"].as_str().unwrap().contains("履歴"));
        ipc(&w, edit(&h, "2", "0", 1)).unwrap();
        assert_eq!(ipc(&w, bad.clone()).unwrap_err(), original);
        shutdown(&a);
        drop(a);
        let a = app(&t);
        let w = view(&a, "main");
        assert_eq!(ipc(&w, bad).unwrap_err(), original);
        assert_eq!(hello(&w)["state"]["objects"], 1);
        shutdown(&a);
    }
    #[test]
    fn caller_roles_document_session_origin_and_revocation_are_enforced() {
        let t = Temp::new();
        let a = app(&t);
        let main = view(&a, "main");
        let panel = view(&a, "panel");
        let viewer = view(&a, "viewer");
        let stranger = view(&a, "stranger");
        let h = hello(&main);
        assert!(hello(&viewer)["session_id"].is_null());
        assert_eq!(
            ipc(&viewer, edit(&h, "1", "0", 1)).unwrap_err()["code"],
            "forbidden"
        );
        assert_eq!(
            ipc(
                &viewer,
                json!({"type":"save","document_id":h["state"]["document_id"]})
            )
            .unwrap_err()["code"],
            "forbidden"
        );
        assert_eq!(
            ipc(&panel, edit(&h, "1", "0", 1)).unwrap_err()["code"],
            "session_forbidden"
        );
        assert_eq!(
            ipc(&stranger, json!({"type":"hello","label":"main"})).unwrap_err()["code"],
            "forbidden"
        );
        assert_eq!(
            ipc(
                &main,
                json!({"type":"inspect","document_id":"00000000000000000000000000000000"})
            )
            .unwrap_err()["code"],
            "document_mismatch"
        );
        assert!(ipc_origin(&main, edit(&h, "1", "0", 1), "https://evil.example").is_err());
        a.state::<IpcHost>().revoke_window("main").unwrap();
        assert_eq!(
            ipc(&main, edit(&h, "1", "0", 1)).unwrap_err()["code"],
            "forbidden"
        );
        assert_eq!(hello(&panel)["state"]["successful_sync_groups"], "0");
        shutdown(&a);
        assert!(
            DocumentStore::new(&t.0)
                .load()
                .unwrap()
                .document
                .scene()
                .is_empty()
        );
    }
    #[test]
    fn strict_json_and_numeric_precision_reject_before_worker_admission() {
        let t = Temp::new();
        let a = app(&t);
        let w = view(&a, "main");
        let h = hello(&w);
        for seq in ["01", "-1", "1.0", " 1", "18446744073709551616"] {
            assert_eq!(
                ipc(&w, edit(&h, seq, "0", 1)).unwrap_err()["code"],
                "invalid_request"
            );
        }
        let mut numeric = edit(&h, "1", "0", 1);
        numeric["sequence"] = json!(1);
        assert_eq!(ipc(&w, numeric).unwrap_err()["code"], "invalid_request");
        let mut unknown = edit(&h, "1", "0", 1);
        unknown["path"] = json!("/tmp/forbidden-save");
        assert_eq!(ipc(&w, unknown).unwrap_err()["code"], "invalid_request");
        let mut huge = edit(&h, "1", "0", 1);
        huge["action"]["commands"] = json!(vec![0u8; 256 * 1024 + 1]);
        assert_eq!(ipc(&w, huge).unwrap_err()["code"], "invalid_request");
        assert_eq!(ipc(&w, edit(&h, "1", "0", 1)).unwrap()["revision"], "1");
        shutdown(&a);
        assert_eq!(dto::number("18446744073709551615"), Some(u64::MAX));
        let state = StateDto::from(threex_storage::WorkerState {
            document_id: DocumentId::from_bytes([1; 16]).unwrap(),
            revision: 9007199254740993,
            objects: 0,
            saved_revision: Some(u64::MAX),
            dirty: false,
            discarded_journal_bytes: u64::MAX,
            successful_sync_groups: u64::MAX,
        });
        let value = serde_json::to_value(state).unwrap();
        assert_eq!(value["revision"], "9007199254740993");
        assert_eq!(value["saved_revision"], u64::MAX.to_string());
    }
    #[test]
    fn bounded_async_bridge_cancellation_and_stop_do_not_cancel_accepted_edit() {
        let t = Temp::new();
        let host = open(&t);
        let url = "tauri://localhost".parse().unwrap();
        let permits = host.pending.clone().try_acquire_many_owned(64).unwrap();
        assert_eq!(
            tauri::async_runtime::block_on(host.dispatch("main", &url, json!({"type":"hello"})))
                .unwrap_err()
                .code,
            "queue_full"
        );
        drop(permits);
        let hello = serde_json::to_value(
            tauri::async_runtime::block_on(host.dispatch("main", &url, json!({"type":"hello"})))
                .unwrap(),
        )
        .unwrap();
        let mut future = Box::pin(host.dispatch("main", &url, edit(&hello, "1", "0", 1)));
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        let _ = future.as_mut().poll(&mut context);
        drop(future);
        host.revoke_window("main").unwrap();
        tauri::async_runtime::block_on(host.shutdown()).unwrap();
        assert_eq!(
            DocumentStore::new(&t.0)
                .load()
                .unwrap()
                .document
                .scene()
                .len(),
            1
        );
        assert_eq!(
            tauri::async_runtime::block_on(host.dispatch("main", &url, json!({"type":"hello"})))
                .unwrap_err()
                .code,
            "stopped"
        );
    }
    #[test]
    fn session_end_and_retry_cross_tauri_and_restart_boundaries() {
        let t = Temp::new();
        let a = app(&t);
        let w = view(&a, "main");
        let h = hello(&w);
        let first = edit(&h, "1", "0", 1);
        ipc(&w, first.clone()).unwrap();
        let close = json!({"type":"edit","document_id":h["state"]["document_id"],"session_id":h["session_id"],"sequence":"2","action":{"type":"end_session","expected_revision":"1"}});
        ipc(&w, close.clone()).unwrap();
        shutdown(&a);
        drop(a);
        let a = app(&t);
        let w = view(&a, "main");
        assert_eq!(ipc(&w, first).unwrap()["replayed"], true);
        assert_eq!(ipc(&w, close).unwrap()["replayed"], true);
        let status = ipc(
            &w,
            json!({"type":"session","document_id":h["state"]["document_id"]}),
        )
        .unwrap();
        assert_eq!(status["status"], "closed");
        assert_eq!(status["sequence"], "2");
        assert_eq!(
            ipc(&w, edit(&h, "3", "1", 2)).unwrap_err()["code"],
            "session_closed"
        );
        shutdown(&a);
    }
    #[test]
    fn corrupt_session_bindings_fail_closed_without_minting_replacement_identity() {
        let t = Temp::new();
        let host = open(&t);
        tauri::async_runtime::block_on(host.shutdown()).unwrap();
        drop(host);
        let path = t.0.join("ipc-sessions.json");
        fs::write(&path, b"broken").unwrap();
        assert!(matches!(
            tauri::async_runtime::block_on(IpcHost::open(t.0.clone(), config())),
            Err(HostOpenError::InvalidBindings)
        ));
        assert_eq!(fs::read(&path).unwrap(), b"broken");
        let id = DocumentStore::new(&t.0)
            .load()
            .unwrap()
            .document
            .document_id()
            .unwrap();
        let duplicate = threex_storage::new_session_id().unwrap().to_string();
        fs::write(
            &path,
            serde_json::to_vec(&json!({
                "version": 1, "document_id": id.to_string(),
                "sessions": {"main": duplicate, "panel": duplicate}
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(matches!(
            tauri::async_runtime::block_on(IpcHost::open(t.0.clone(), config())),
            Err(HostOpenError::InvalidBindings)
        ));
    }
    #[test]
    fn policy_origin_and_remote_acl_context_checks_are_fail_closed() {
        let t = Temp::new();
        let host = open(&t);
        for origin in [
            "https://evil.example",
            "file:///tmp/index.html",
            "tauri://evil",
            "http://user@tauri.localhost",
            "http://tauri.localhost:5555",
        ] {
            assert!(!host.trusted_url(&origin.parse().unwrap()));
        }
        assert!(host.trusted_url(&"tauri://localhost/index.html".parse().unwrap()));
        let remote = tauri::utils::acl::resolved::ResolvedCommand {
            context: tauri::utils::acl::ExecutionContext::Remote {
                url: "https://evil.example".parse().unwrap(),
            },
            ..Default::default()
        };
        assert!(has_remote_scope(Some(&[remote])));
        assert!(!has_remote_scope(None));
        tauri::async_runtime::block_on(host.shutdown()).unwrap();
        let invalid = HostConfig {
            dev_origin: Some("https://evil.example".into()),
            ..config()
        };
        assert!(matches!(
            tauri::async_runtime::block_on(IpcHost::open(t.0.clone(), invalid)),
            Err(HostOpenError::InvalidPolicy)
        ));
    }
    #[test]
    fn dto_translation_and_retry_advice_cover_every_worker_code() {
        use threex_storage::WorkerCode::*;
        for code in [
            QueueFull,
            Stopped,
            InvalidId,
            CommandTooLarge,
            RequestMismatch,
            Expired,
            RevisionConflict,
            InvalidCommand,
            HistoryCapacity,
            NoHistory,
            JournalLimit,
            StorageFailure,
            DocumentMismatch,
            SequenceGap,
            SessionLimit,
            SessionClosed,
            SessionUnknown,
            UnsupportedProtocol,
        ] {
            let failure = threex_storage::WorkerFailure {
                code,
                current_revision: u64::MAX,
            };
            let mut messages = std::collections::BTreeSet::new();
            for locale in [Locale::En, Locale::Ja, Locale::ZhCn] {
                let dto = ErrorDto::worker(failure.clone(), locale);
                messages.insert(dto.message);
                assert_eq!(dto.observed_revision, Some(u64::MAX.to_string()));
            }
            assert_eq!(messages.len(), 3);
        }
    }
    #[derive(Default)]
    struct RenderLog {
        frames: Vec<(usize, usize, String)>,
        drops: usize,
        sizes: Vec<(u32, u32)>,
        lose: bool,
        asset_uploads: Vec<String>,
    }
    struct TestSurface(Arc<Mutex<RenderLog>>);
    impl Drop for TestSurface {
        fn drop(&mut self) {
            self.0.lock().unwrap().drops += 1;
        }
    }
    impl threex_renderer::native::SurfaceBackend for TestSurface {
        fn upload_asset(
            &mut self,
            document: &threex_core::Document,
            entity: u32,
            manifest: threex_core::asset_pages::AssetManifest,
            _level: u32,
            page: Result<
                threex_core::asset_pages::ValidatedPage,
                threex_renderer::asset_pages::PageFailure,
            >,
        ) -> Result<threex_renderer::native::AssetDelivery, threex_renderer::native::SurfaceFailure>
        {
            assert_eq!(
                document.scene().object(entity).unwrap().asset,
                Some(manifest.reference())
            );
            self.0
                .lock()
                .unwrap()
                .asset_uploads
                .push(std::thread::current().name().unwrap().to_owned());
            Ok(threex_renderer::native::AssetDelivery {
                changed: page.is_ok(),
                ready: page.is_ok(),
                failure: page.err(),
            })
        }

        fn configure(
            &mut self,
            w: u32,
            h: u32,
        ) -> Result<(), threex_renderer::native::SurfaceFailure> {
            if w > 4096 || h > 4096 {
                Err(threex_renderer::native::SurfaceFailure::InvalidSize)
            } else {
                self.0.lock().unwrap().sizes.push((w, h));
                Ok(())
            }
        }
        fn draw(
            &mut self,
            scene: &threex_core::Scene,
            _: &[f32; 16],
        ) -> Result<(), threex_renderer::native::AcquireFailure> {
            let mut log = self.0.lock().unwrap();
            log.frames.push((
                scene as *const _ as usize,
                scene.len(),
                std::thread::current().name().unwrap_or("").into(),
            ));
            if log.lose {
                Err(threex_renderer::native::AcquireFailure::DeviceLost)
            } else {
                Ok(())
            }
        }
    }
    fn camera() -> [f32; 16] {
        let mut m = [0.; 16];
        for i in [0, 5, 10, 15] {
            m[i] = 1.;
        }
        m
    }
    #[test]
    fn renderer_reads_worker_scene_and_restart_replay_cannot_duplicate_edits() {
        use threex_renderer::native::SurfaceOp;
        let t = Temp::new();
        let a = app(&t);
        let w = view(&a, "main");
        let h = hello(&w);
        let log = Arc::new(Mutex::new(RenderLog::default()));
        let host = a.state::<IpcHost>();
        let handle = host
            .attach_surface("main", 1, Box::new(TestSurface(log.clone())), 64, 64)
            .unwrap();
        let draw = json!({"type":"draw","document_id":h["state"]["document_id"],"camera":camera(),"locale":"ja"});
        let original = edit(&h, "1", "0", 1);
        ipc(&w, original.clone()).unwrap();
        let result = ipc(&w, draw.clone()).unwrap();
        assert_eq!(result["status"], "presented");
        assert_eq!(result["state"]["revision"], "1");
        ipc(&w, edit(&h, "2", "1", 2)).unwrap();
        ipc(&w, draw.clone()).unwrap();
        {
            let log = log.lock().unwrap();
            assert_eq!(log.frames.len(), 2);
            assert_eq!(log.frames[0].0, log.frames[1].0);
            assert_eq!((log.frames[0].1, log.frames[1].1), (1, 2));
            assert!(log.frames.iter().all(|f| f.2 == "threex-document"));
        }
        assert_eq!(
            serde_json::to_value(
                tauri::async_runtime::block_on(host.surface_request(
                    "main",
                    handle,
                    SurfaceOp::Suspend
                ))
                .unwrap()
            )
            .unwrap()["status"],
            "suspended"
        );
        assert_eq!(ipc(&w, draw.clone()).unwrap()["status"], "suspended");
        tauri::async_runtime::block_on(host.surface_request("main", handle, SurfaceOp::Resume))
            .unwrap();
        let panel = view(&a, "panel");
        let panel_handle = host
            .attach_surface("panel", 2, Box::new(TestSurface(log.clone())), 64, 64)
            .unwrap();
        assert_eq!(ipc(&panel, draw.clone()).unwrap()["status"], "presented");
        {
            let entries = &log.lock().unwrap().frames;
            assert_eq!(entries[0].0, entries.last().unwrap().0);
        }
        tauri::async_runtime::block_on(host.surface_request(
            "panel",
            panel_handle,
            SurfaceOp::Detach,
        ))
        .unwrap();
        drop(panel);
        log.lock().unwrap().lose = true;
        let error = ipc(&w, draw.clone()).unwrap_err();
        assert_eq!(error["code"], "device_lost");
        assert_ne!(error["message"], "device_lost");
        // GPU failure does not prevent durable editing or saving.
        ipc(&w, edit(&h, "3", "2", 3)).unwrap();
        ipc(
            &w,
            json!({"type":"save","document_id":h["state"]["document_id"]}),
        )
        .unwrap();
        shutdown(&a);
        assert_eq!(log.lock().unwrap().drops, 2);
        drop(w);
        drop(a);
        let a = app(&t);
        let w = view(&a, "main");
        let next = hello(&w);
        assert_eq!(h["session_id"], next["session_id"]);
        let replay = ipc(&w, original).unwrap();
        assert_eq!(replay["replayed"], true);
        assert_eq!(replay["revision"], "1");
        assert_eq!(replay["state"]["revision"], "3");
        assert_eq!(replay["state"]["objects"], 3);
        assert_eq!(ipc(&w, draw.clone()).unwrap_err()["code"], "surface_stale");
        let log = Arc::new(Mutex::new(RenderLog::default()));
        a.state::<IpcHost>()
            .attach_surface("main", 1, Box::new(TestSurface(log.clone())), 64, 64)
            .unwrap();
        assert_eq!(ipc(&w, draw).unwrap()["status"], "presented");
        assert_eq!(log.lock().unwrap().frames[0].1, 3);
        shutdown(&a);
    }
    #[test]
    fn native_event_generation_and_window_authorization_preserve_document() {
        use threex_renderer::native::SurfaceOp;
        let t = Temp::new();
        let a = app(&t);
        let w = view(&a, "main");
        let h = hello(&w);
        let host = a.state::<IpcHost>();
        let log = Arc::new(Mutex::new(RenderLog::default()));
        let old = host
            .attach_surface("main", 1, Box::new(TestSurface(log.clone())), 64, 64)
            .unwrap();
        assert!(
            host.attach_surface("panel", 1, Box::new(TestSurface(log.clone())), 64, 64)
                .is_err()
        );
        assert!(
            host.attach_surface("stranger", 2, Box::new(TestSurface(log.clone())), 64, 64)
                .is_err()
        );
        assert!(
            host.attach_surface("main", 1, Box::new(TestSurface(log.clone())), 9999, 64)
                .is_err()
        );
        let new = host
            .attach_surface("main", 1, Box::new(TestSurface(log.clone())), 64, 64)
            .unwrap();
        let stale = tauri::async_runtime::block_on(host.surface_window_event(
            "main",
            old,
            &tauri::WindowEvent::Destroyed,
        ))
        .unwrap_err();
        assert_eq!(stale.code, "surface_stale");
        let first = host
            .try_surface_window_event(
                "main",
                new,
                &tauri::WindowEvent::Resized(tauri::PhysicalSize {
                    width: 80,
                    height: 80,
                }),
            )
            .unwrap()
            .unwrap();
        let second = host
            .try_surface_window_event(
                "main",
                new,
                &tauri::WindowEvent::Resized(tauri::PhysicalSize {
                    width: 90,
                    height: 90,
                }),
            )
            .unwrap()
            .unwrap();
        // Waiting in reverse order must not reorder native events.
        tauri::async_runtime::block_on(second.wait()).unwrap();
        tauri::async_runtime::block_on(first.wait()).unwrap();
        assert!(log.lock().unwrap().sizes.ends_with(&[(80, 80), (90, 90)]));
        let resized = tauri::WindowEvent::Resized(tauri::PhysicalSize {
            width: 0,
            height: 0,
        });
        let suspended =
            tauri::async_runtime::block_on(host.surface_window_event("main", new, &resized))
                .unwrap()
                .unwrap();
        assert_eq!(
            serde_json::to_value(suspended).unwrap()["status"],
            "suspended"
        );
        tauri::async_runtime::block_on(host.surface_request(
            "main",
            new,
            SurfaceOp::Resize {
                width: 100,
                height: 100,
            },
        ))
        .unwrap();
        tauri::async_runtime::block_on(host.surface_window_event(
            "main",
            new,
            &tauri::WindowEvent::Destroyed,
        ))
        .unwrap();
        let draw = json!({"type":"draw","document_id":h["state"]["document_id"],"camera":camera()});
        assert_eq!(ipc(&w, draw).unwrap_err()["code"], "surface_stale");
        let current = ipc(
            &w,
            json!({"type":"inspect","document_id":h["state"]["document_id"]}),
        )
        .unwrap();
        assert_eq!(current["state"]["revision"], "0");
        assert_eq!(current["state"]["objects"], 0);
        assert_eq!(current["state"]["successful_sync_groups"], "0");
        shutdown(&a);
    }
    #[derive(Default)]
    struct ScheduledLog {
        frames: Vec<(usize, usize, [f32; 16], String)>,
        sizes: Vec<(u32, u32)>,
        drops: usize,
    }
    struct ScheduledBackend {
        log: Arc<Mutex<ScheduledLog>>,
        error: Option<threex_renderer::native::AcquireFailure>,
        gate: Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>,
    }
    impl Drop for ScheduledBackend {
        fn drop(&mut self) {
            self.log.lock().unwrap().drops += 1;
        }
    }
    impl threex_renderer::native::SurfaceBackend for ScheduledBackend {
        fn configure(
            &mut self,
            w: u32,
            h: u32,
        ) -> Result<(), threex_renderer::native::SurfaceFailure> {
            if w > 4096 || h > 4096 {
                return Err(threex_renderer::native::SurfaceFailure::InvalidSize);
            }
            self.log.lock().unwrap().sizes.push((w, h));
            Ok(())
        }
        fn draw(
            &mut self,
            scene: &threex_core::Scene,
            camera: &[f32; 16],
        ) -> Result<(), threex_renderer::native::AcquireFailure> {
            self.log.lock().unwrap().frames.push((
                scene as *const _ as usize,
                scene.len(),
                *camera,
                std::thread::current().name().unwrap_or("").into(),
            ));
            if let Some((entered, release)) = self.gate.take() {
                entered.send(()).unwrap();
                release
                    .recv_timeout(std::time::Duration::from_secs(3))
                    .unwrap();
            }
            self.error.map_or(Ok(()), Err)
        }
    }
    fn scheduled_backend(log: &Arc<Mutex<ScheduledLog>>) -> Box<ScheduledBackend> {
        Box::new(ScheduledBackend {
            log: log.clone(),
            error: None,
            gate: None,
        })
    }
    fn inspect(w: &tauri::WebviewWindow<MockRuntime>, h: &Value) -> Value {
        ipc(
            w,
            json!({"type":"inspect","document_id":h["state"]["document_id"]}),
        )
        .unwrap()
    }
    #[test]
    fn native_asset_batch_pauses_and_reuses_committed_output() {
        use threex_core::{
            AssetId,
            cluster_builder::SimplifiedClusters,
            lod_hierarchy::{LodHierarchy, LodNode},
            simplify::{SimplifiedMesh, SimplifyStop},
        };
        use threex_storage::{
            asset_batch::BatchMode, asset_pages::AssetReader,
            hierarchy_asset::write_hierarchy_asset,
        };
        let temp = Temp::new();
        let first_app = app(&temp);
        let main = view(&first_app, "main");
        let other = view(&first_app, "panel");
        let h = hello(&main);
        let document = &h["state"]["document_id"];
        let host = first_app.state::<IpcHost>();
        let source = temp.0.join("source");
        let output = temp.0.join("obj");
        let left = [0., 0., 0., 1., 1., 0.];
        let right = [3., 0., 0., 4., 1., 0.];
        let tree = SimplifiedClusters {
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
                        bounds: left,
                        error: 0.,
                        page: 1,
                        children: vec![],
                    },
                    LodNode {
                        bounds: right,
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
        let reference = write_hierarchy_asset(
            &source,
            AssetId::from_bytes([72; 16]).unwrap(),
            1,
            &tree,
            1 << 20,
        )
        .unwrap();
        let register = |output, memory_limit| {
            host.register_asset_batch(
                "main",
                AssetBatchSpec {
                    source: source.clone(),
                    reference,
                    output,
                    mode: BatchMode::ExportObj,
                    memory_limit,
                },
            )
            .unwrap()
        };
        let call = |window: &tauri::WebviewWindow<MockRuntime>, job: &str, action| {
            ipc(
                window,
                json!({"type":"asset_batch","document_id":document,"job":job,"action":action}),
            )
        };
        let until = |job: &str, status| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            loop {
                let response = call(&main, job, "inspect").unwrap();
                if response["job"]["status"] == status {
                    break response;
                }
                assert!(std::time::Instant::now() < deadline, "{response}");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };

        let job = register(output.clone(), 1 << 20);
        assert_eq!(
            call(&other, &job, "inspect").unwrap_err()["code"],
            "forbidden"
        );
        let (entered, waiting) = std::sync::mpsc::channel();
        let (release, proceed) = std::sync::mpsc::channel();
        *host.batches.after_page.lock().unwrap() = Some(Box::new(move || {
            entered.send(()).unwrap();
            proceed
                .recv_timeout(std::time::Duration::from_secs(3))
                .unwrap();
        }));
        assert_eq!(
            call(&main, &job, "resume").unwrap()["job"]["status"],
            "running"
        );
        waiting
            .recv_timeout(std::time::Duration::from_secs(3))
            .unwrap();
        let snapshot = call(&main, &job, "pause").unwrap();
        assert_eq!(snapshot["job"]["status"], "pausing");
        assert_eq!(snapshot["job"]["completed_pages"], 1);
        release.send(()).unwrap();
        assert_eq!(until(&job, "paused")["job"]["completed_pages"], 1);

        let first = fs::read(output.join("page-00000001.obj")).unwrap();
        let offset = AssetReader::open(&source, reference)
            .unwrap()
            .manifest()
            .page(1)
            .unwrap()
            .offset;
        use std::io::{Seek, SeekFrom};
        let mut file = OpenOptions::new().write(true).open(&source).unwrap();
        file.seek(SeekFrom::Start(offset)).unwrap();
        file.write_all(&[0xff]).unwrap();
        assert!(
            AssetReader::open(&source, reference)
                .unwrap()
                .read_page(1)
                .is_err()
        );
        call(&main, &job, "resume").unwrap();
        let final_output = until(&job, "complete");
        assert_eq!(final_output["job"]["completed_pages"], 2);
        assert_eq!(fs::read(output.join("page-00000001.obj")).unwrap(), first);
        assert!(output.join("page-00000002.obj").exists());

        let limited = register(temp.0.join("too-small"), 64);
        call(&main, &limited, "resume").unwrap();
        let failure = until(&limited, "failed");
        assert_eq!(failure["job"]["error"], "memory_budget");
        assert_eq!(failure["job"]["completed_pages"], 0);
        assert!(!temp.0.join("too-small").exists());
        shutdown(&first_app);

        let reopened = app(&temp);
        let main = view(&reopened, "main");
        let other = view(&reopened, "panel");
        let host = reopened.state::<IpcHost>();
        assert_eq!(
            host.asset_batch_ids("main").unwrap(),
            [job.as_str(), limited.as_str()]
        );
        assert!(host.asset_batch_ids("panel").unwrap().is_empty());
        let list = |window, document_id| {
            ipc(
                window,
                json!({"type":"list_asset_batches","document_id":document_id}),
            )
        };
        let jobs = list(&main, document.clone()).unwrap();
        assert_eq!(jobs["jobs"][0]["job"], job);
        assert_eq!(jobs["jobs"][0]["mode"], "export_obj");
        assert!(jobs["jobs"][0].get("source").is_none());
        assert!(jobs["jobs"][0].get("output").is_none());
        assert_eq!(list(&other, document.clone()).unwrap()["jobs"], json!([]));
        assert_eq!(
            list(&main, json!("wrong")).unwrap_err()["code"],
            "document_mismatch"
        );

        assert_eq!(
            call(&other, &job, "inspect").unwrap_err()["code"],
            "forbidden"
        );
        let restored = call(&main, &job, "inspect").unwrap();
        assert_eq!(restored["job"]["status"], "complete");
        assert_eq!(restored["job"]["completed_pages"], 2);
        call(&main, &job, "release").unwrap();
        shutdown(&reopened);

        let reopened = app(&temp);
        let host = reopened.state::<IpcHost>();
        assert_eq!(host.asset_batch_ids("main").unwrap(), [limited.as_str()]);
        let next = host
            .register_asset_batch(
                "main",
                AssetBatchSpec {
                    source,
                    reference,
                    output,
                    mode: BatchMode::ExportObj,
                    memory_limit: 1 << 20,
                },
            )
            .unwrap();
        assert_eq!(next, "3");
        host.revoke_window("main").unwrap();
        shutdown(&reopened);

        let reopened = app(&temp);
        assert!(
            reopened
                .state::<IpcHost>()
                .asset_batch_ids("main")
                .unwrap()
                .is_empty()
        );
        shutdown(&reopened);
    }

    #[test]
    fn native_pick_ipc_checks_window_and_invalidates_on_edit_and_camera() {
        let temp = Temp::new();
        let app = app(&temp);
        let main = view(&app, "main");
        let panel = view(&app, "panel");
        let h = hello(&main);
        let document = &h["state"]["document_id"];
        let host = app.state::<IpcHost>();
        let log = Arc::new(Mutex::new(ScheduledLog::default()));
        let target = host
            .attach_surface("main", 1, scheduled_backend(&log), 64, 64)
            .unwrap();
        host.attach_surface("panel", 2, scheduled_backend(&log), 64, 64)
            .unwrap();
        let redraw = host.schedule_surface("main", target, 64, 64).unwrap();
        assert!(redraw.wait_idle());
        let start = || {
            let response = ipc(
                &main,
                json!({
                    "type":"pick","document_id":document,"origin":[0,0,1],"direction":[0,0,-1]
                }),
            )
            .unwrap();
            assert_eq!(response["status"], "pending");
            response["token"].clone()
        };
        let poll = |window: &tauri::WebviewWindow<MockRuntime>, token: &Value| {
            ipc(
                window,
                json!({
                    "type":"poll_pick","document_id":document,"token":token
                }),
            )
            .unwrap()
        };
        let token = start();
        assert_eq!(poll(&panel, &token)["status"], "stale");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let reply = poll(&main, &token);
            if reply["status"] != "pending" {
                assert_eq!(reply["status"], "exact");
                assert!(reply["hit"].is_null());
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        let token = start();
        ipc(&main, edit(&h, "1", "0", 11)).unwrap();
        assert_eq!(poll(&main, &token)["status"], "stale");
        let token = start();
        let mut changed = camera();
        changed[12] = 0.5;
        ipc(
            &main,
            json!({"type":"draw","document_id":document,"camera":changed}),
        )
        .unwrap();
        assert_eq!(poll(&main, &token)["status"], "stale");
        assert!(redraw.wait_idle());

        let reference = threex_core::AssetRef::new(
            threex_core::AssetId::from_bytes([7; 16]).unwrap(),
            1,
            [8; 32],
        )
        .unwrap();
        let mut update = command(11);
        update[..4].copy_from_slice(&2u32.to_le_bytes());
        for at in [32, 36, 40, 44, 48, 52] {
            update[at..at + 4].copy_from_slice(&1f32.to_le_bytes());
        }
        update[56..60].copy_from_slice(&7u32.to_le_bytes());
        let mut request = edit(&h, "2", "1", 11);
        update.extend(threex_core::asset_command(11, Some(reference)));
        request["action"]["commands"] = json!(update);
        ipc(&main, request).unwrap();
        assert!(redraw.wait_idle());
        let token = start();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let reply = poll(&main, &token);
            if reply["status"] != "pending" {
                assert_eq!(reply["status"], "incomplete");
                assert_eq!(reply["unresolved_distance"].as_f64(), Some(0.));
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        shutdown(&app);
    }

    #[test]
    fn scheduled_native_callback_coalesces_pressure_resize_and_retains_destroy() {
        let t = Temp::new();
        let a = app(&t);
        let w = view(&a, "main");
        let h = hello(&w);
        let host = a.state::<IpcHost>();
        let log = Arc::new(Mutex::new(ScheduledLog::default()));
        let handle = host
            .attach_surface("main", 1, scheduled_backend(&log), 64, 64)
            .unwrap();
        let permits = host.pending.clone().try_acquire_many_owned(64).unwrap();
        let redraw = host.schedule_surface("main", handle, 64, 64).unwrap();
        let mut event = None;
        redraw::install_callback(&redraw, |callback| event = Some(callback));
        let event = event.unwrap();
        for n in 1..=1000 {
            event(&tauri::WindowEvent::Resized(tauri::PhysicalSize {
                width: 100 + n % 200,
                height: 200 + n % 100,
            }));
        }
        event(&tauri::WindowEvent::Resized(tauri::PhysicalSize {
            width: 400,
            height: 300,
        }));
        assert_eq!(log.lock().unwrap().frames.len(), 0);
        drop(permits);
        assert!(redraw.wait_idle());
        assert_eq!(log.lock().unwrap().sizes, vec![(64, 64), (400, 300)]);
        assert_eq!(log.lock().unwrap().frames.len(), 1);
        let idle = redraw.status().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert_eq!(redraw.status().unwrap(), idle);
        event(&tauri::WindowEvent::Focused(false));
        assert!(redraw.wait_idle());
        assert_eq!(log.lock().unwrap().frames.len(), 1);
        event(&tauri::WindowEvent::Focused(true));
        assert!(redraw.wait_idle());
        assert_eq!(log.lock().unwrap().frames.len(), 2);
        event(&tauri::WindowEvent::Resized(tauri::PhysicalSize {
            width: 0,
            height: 0,
        }));
        assert!(redraw.wait_idle());
        redraw.request_redraw().unwrap();
        assert!(redraw.wait_idle());
        assert_eq!(log.lock().unwrap().frames.len(), 2);
        event(&tauri::WindowEvent::Resized(tauri::PhysicalSize {
            width: 200,
            height: 100,
        }));
        assert!(redraw.wait_idle());
        assert_eq!(log.lock().unwrap().frames.len(), 3);
        let permits = host.pending.clone().try_acquire_many_owned(64).unwrap();
        event(&tauri::WindowEvent::Destroyed);
        assert!(redraw.status().unwrap().closed);
        drop(permits);
        assert!(redraw.wait_idle());
        assert!(redraw.status().is_none());
        assert_eq!(log.lock().unwrap().drops, 1);
        let state = inspect(&w, &h);
        assert_eq!(state["state"]["revision"], "0");
        assert_eq!(state["state"]["successful_sync_groups"], "0");
        shutdown(&a);
    }
    #[test]
    fn scheduled_document_changes_notify_without_response_and_restart_replays_stay_idle() {
        let t = Temp::new();
        let a = app(&t);
        let w = view(&a, "main");
        let h = hello(&w);
        let host = a.state::<IpcHost>();
        let log = Arc::new(Mutex::new(ScheduledLog::default()));
        let handle = host
            .attach_surface("main", 1, scheduled_backend(&log), 64, 64)
            .unwrap();
        let redraw = host.schedule_surface("main", handle, 64, 64).unwrap();
        assert!(redraw.wait_idle());
        let original = edit(&h, "1", "0", 1);
        ipc(&w, original.clone()).unwrap();
        assert!(redraw.wait_idle());
        assert_eq!(log.lock().unwrap().frames.len(), 2);
        assert_eq!(ipc(&w, original.clone()).unwrap()["replayed"], true);
        assert!(redraw.wait_idle());
        assert_eq!(log.lock().unwrap().frames.len(), 2);
        let noop = json!({"type":"edit","document_id":h["state"]["document_id"],"session_id":h["session_id"],"sequence":"2","action":{"type":"commit","expected_revision":"1","commands":[]}});
        ipc(&w, noop).unwrap();
        assert!(redraw.wait_idle());
        assert_eq!(log.lock().unwrap().frames.len(), 2);
        let rejected = json!({"type":"edit","document_id":h["state"]["document_id"],"session_id":h["session_id"],"sequence":"3","action":{"type":"redo","expected_revision":"1"},"locale":"ja"});
        let error = ipc(&w, rejected.clone()).unwrap_err();
        assert_eq!(error["code"], "no_history");
        assert!(redraw.wait_idle());
        assert_eq!(log.lock().unwrap().frames.len(), 2);
        let url = "tauri://localhost".parse().unwrap();
        let mut future = Box::pin(host.dispatch("main", &url, edit(&h, "4", "1", 2)));
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        let _ = future.as_mut().poll(&mut context);
        drop(future);
        assert_eq!(inspect(&w, &h)["state"]["objects"], 2);
        assert!(redraw.wait_idle());
        {
            let log = log.lock().unwrap();
            assert_eq!(log.frames.len(), 3);
            assert_eq!(log.frames.last().unwrap().1, 2);
            assert!(
                log.frames
                    .iter()
                    .all(|f| f.0 == log.frames[0].0 && f.3 == "threex-document")
            );
        }
        let mut camera = camera();
        camera[12] = 0.5;
        let drawn = ipc(
            &w,
            json!({"type":"draw","document_id":h["state"]["document_id"],"camera":camera}),
        )
        .unwrap();
        assert_eq!(drawn["status"], "scheduled");
        assert!(redraw.wait_idle());
        assert_eq!(log.lock().unwrap().frames.last().unwrap().2, camera);
        ipc(
            &w,
            json!({"type":"save","document_id":h["state"]["document_id"]}),
        )
        .unwrap();
        assert!(redraw.wait_idle());
        shutdown(&a);
        drop(w);
        drop(a);
        let a = app(&t);
        let w = view(&a, "main");
        let next = hello(&w);
        assert_eq!(h["session_id"], next["session_id"]);
        let log = Arc::new(Mutex::new(ScheduledLog::default()));
        let host = a.state::<IpcHost>();
        let handle = host
            .attach_surface("main", 1, scheduled_backend(&log), 64, 64)
            .unwrap();
        let redraw = host.schedule_surface("main", handle, 64, 64).unwrap();
        assert!(redraw.wait_idle());
        assert_eq!(ipc(&w, original).unwrap()["replayed"], true);
        assert_eq!(ipc(&w, rejected).unwrap_err(), error);
        assert!(redraw.wait_idle());
        assert_eq!(log.lock().unwrap().frames.len(), 1);
        assert_eq!(log.lock().unwrap().frames[0].1, 2);
        assert_eq!(inspect(&w, &next)["state"]["successful_sync_groups"], "0");
        shutdown(&a);
    }
    #[test]
    fn scheduled_inflight_invalidations_survive_and_latest_camera_is_drawn() {
        let t = Temp::new();
        let a = app(&t);
        let w = view(&a, "main");
        let h = hello(&w);
        let host = a.state::<IpcHost>();
        let log = Arc::new(Mutex::new(ScheduledLog::default()));
        let (entered, arrived) = std::sync::mpsc::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let mut backend = scheduled_backend(&log);
        backend.gate = Some((entered, wait));
        let handle = host.attach_surface("main", 1, backend, 64, 64).unwrap();
        let redraw = host.schedule_surface("main", handle, 64, 64).unwrap();
        arrived
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
        let mut matrix = camera();
        for n in 0..100 {
            matrix[12] = n as f32;
            redraw.set_camera(matrix).unwrap();
        }
        let url = "tauri://localhost".parse().unwrap();
        let mut future = Box::pin(host.dispatch("main", &url, edit(&h, "1", "0", 1)));
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        let _ = future.as_mut().poll(&mut context);
        drop(future);
        release.send(()).unwrap();
        inspect(&w, &h);
        assert!(redraw.wait_idle());
        {
            let entries = &log.lock().unwrap().frames;
            assert_eq!(entries.last().unwrap().1, 1);
            assert_eq!(entries.last().unwrap().2, matrix);
            assert!(entries.len() <= 3);
        }
        shutdown(&a);
    }
    #[test]
    fn scheduled_retry_budget_fairness_and_gpu_fault_replacement() {
        use threex_renderer::native::AcquireFailure;
        let t = Temp::new();
        let a = app(&t);
        let host = a.state::<IpcHost>();
        let log = Arc::new(Mutex::new(ScheduledLog::default()));
        let mut backend = scheduled_backend(&log);
        backend.error = Some(AcquireFailure::Timeout);
        let handle = host.attach_surface("main", 1, backend, 64, 64).unwrap();
        let redraw = host.schedule_surface("main", handle, 64, 64).unwrap();
        let panel_log = Arc::new(Mutex::new(ScheduledLog::default()));
        let panel = host
            .attach_surface("panel", 2, scheduled_backend(&panel_log), 64, 64)
            .unwrap();
        let other = host.schedule_surface("panel", panel, 64, 64).unwrap();
        assert!(other.wait_idle());
        assert!(redraw.wait_idle());
        assert_eq!(log.lock().unwrap().frames.len(), 3);
        assert_eq!(panel_log.lock().unwrap().frames.len(), 1);
        let attempts = redraw.status().unwrap().attempts;
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert_eq!(redraw.status().unwrap().attempts, attempts);
        redraw.request_redraw().unwrap();
        assert!(redraw.wait_idle());
        assert_eq!(log.lock().unwrap().frames.len(), 6);
        let mut backend = scheduled_backend(&log);
        backend.error = Some(AcquireFailure::DeviceLost);
        let failed = host.attach_surface("main", 1, backend, 64, 64).unwrap();
        let failed_view = host.schedule_surface("main", failed, 64, 64).unwrap();
        assert!(failed_view.wait_idle());
        assert_eq!(
            failed_view.status().unwrap().last_error.as_deref(),
            Some("device_lost")
        );
        let attempts = failed_view.status().unwrap().attempts;
        failed_view.request_redraw().unwrap();
        assert!(failed_view.wait_idle());
        assert_eq!(failed_view.status().unwrap().attempts, attempts);
        let recovered = host
            .attach_surface("main", 1, scheduled_backend(&log), 64, 64)
            .unwrap();
        let recovered_view = host.schedule_surface("main", recovered, 64, 64).unwrap();
        assert!(recovered_view.wait_idle());
        assert_eq!(redraw.close().unwrap_err().code, "surface_stale");
        assert_eq!(failed_view.close().unwrap_err().code, "surface_stale");
        assert_eq!(recovered_view.status().unwrap().presented, 1);
        shutdown(&a);
    }
    #[test]
    fn scheduled_suspend_resume_and_shutdown_under_backpressure_release_ownership() {
        let t = Temp::new();
        let a = app(&t);
        let host = a.state::<IpcHost>();
        let log = Arc::new(Mutex::new(ScheduledLog::default()));
        let handle = host
            .attach_surface("main", 1, scheduled_backend(&log), 64, 64)
            .unwrap();
        let redraw = host.schedule_surface("main", handle, 64, 64).unwrap();
        assert!(redraw.wait_idle());
        redraw.suspend().unwrap();
        assert!(redraw.wait_idle());
        redraw.resize(300, 200).unwrap();
        redraw.request_redraw().unwrap();
        assert!(redraw.wait_idle());
        assert_eq!(log.lock().unwrap().frames.len(), 1);
        redraw.resume().unwrap();
        assert!(redraw.wait_idle());
        assert_eq!(log.lock().unwrap().frames.len(), 2);
        assert_eq!(log.lock().unwrap().sizes.last(), Some(&(300, 200)));
        let permits = host.pending.clone().try_acquire_many_owned(64).unwrap();
        redraw.close().unwrap();
        shutdown(&a);
        assert_eq!(log.lock().unwrap().drops, 1);
        assert_eq!(redraw.request_redraw().unwrap_err().code, "stopped");
        drop(permits);
        let reopened = open(&t);
        tauri::async_runtime::block_on(reopened.shutdown()).unwrap();
    }
    #[test]
    fn real_native_window_binding_installs_without_document_or_scene_ownership() {
        let t = Temp::new();
        let a = app(&t);
        let host = a.state::<IpcHost>();
        let log = Arc::new(Mutex::new(ScheduledLog::default()));
        let handle = host
            .attach_surface("main", 1, scheduled_backend(&log), 64, 64)
            .unwrap();
        let window = create_webview_window(
            a.handle(),
            "viewport",
            tauri::WebviewUrl::App("index.html".into()),
        )
        .unwrap();
        let panel = view(&a, "panel");
        assert_ne!(window.label(), panel.label());
        assert!(a.get_webview_window("viewport").is_some());
        assert!(a.get_webview_window("panel").is_some());
        let redraw = host.bind_native_window("main", handle, &window).unwrap();
        assert!(redraw.wait_idle());
        assert!(log.lock().unwrap().frames.is_empty());
        // MockRuntime has size zero and deliberately does not dispatch OS callbacks. The callback adapter is exercised above.
        redraw
            .window_event(&tauri::WindowEvent::Resized(tauri::PhysicalSize {
                width: 100,
                height: 80,
            }))
            .unwrap();
        assert!(redraw.wait_idle());
        assert_eq!(log.lock().unwrap().frames.last().unwrap().1, 0);
        shutdown(&a);
    }
    #[test]
    fn trusted_asset_load_drives_only_its_target_redraw_without_document_edit() {
        use threex_core::{
            AssetId, asset_command,
            asset_pages::{
                AssetManifest, DESCRIPTOR_BYTES, HEADER_BYTES, PageDescriptor, page_hash,
            },
        };
        let t = Temp::new();
        let a = app(&t);
        let w = view(&a, "main");
        let h = hello(&w);
        let mut page = Vec::new();
        for v in [[0f32, 0., 0.], [1., 0., 0.], [0., 1., 0.]] {
            for x in v {
                page.extend(x.to_le_bytes());
            }
        }
        for i in [0u32, 1, 2] {
            page.extend(i.to_le_bytes());
        }
        let offset = (HEADER_BYTES + DESCRIPTOR_BYTES) as u64;
        let p = PageDescriptor {
            offset,
            length: page.len() as u64,
            vertices: 3,
            indices: 3,
            error: 0.,
            hash: page_hash(&page),
        };
        let (reference, mut bytes) = AssetManifest::encode(
            AssetId::from_bytes([4; 16]).unwrap(),
            1,
            [0., 0., 0., 1., 1., 0.],
            offset + p.length,
            &[p],
        )
        .unwrap();
        bytes.extend_from_slice(&page);
        let path = t.0.join("asset.bin");
        fs::write(&path, bytes).unwrap();
        let mut edit = edit(&h, "1", "0", 1);
        let mut update = command(1);
        update[..4].copy_from_slice(&2u32.to_le_bytes());
        for at in [32, 36, 40, 44, 48, 52] {
            update[at..at + 4].copy_from_slice(&1f32.to_le_bytes());
        }
        update[56..60].copy_from_slice(&7u32.to_le_bytes());
        let commands = [
            command(1),
            update,
            asset_command(1, Some(reference)).to_vec(),
        ]
        .concat();
        edit["action"]["commands"] = json!(commands);
        ipc(&w, edit).unwrap();
        let host = a.state::<IpcHost>();
        let main_log = Arc::new(Mutex::new(RenderLog::default()));
        let panel_log = Arc::new(Mutex::new(RenderLog::default()));
        let main = host
            .attach_surface("main", 1, Box::new(TestSurface(main_log.clone())), 64, 64)
            .unwrap();
        let panel = host
            .attach_surface("panel", 2, Box::new(TestSurface(panel_log.clone())), 64, 64)
            .unwrap();
        let main_redraw = host.schedule_surface("main", main, 64, 64).unwrap();
        let panel_redraw = host.schedule_surface("panel", panel, 64, 64).unwrap();
        assert!(main_redraw.wait_idle());
        assert!(panel_redraw.wait_idle());
        let before = main_log.lock().unwrap().frames.len();
        let other = panel_log.lock().unwrap().frames.len();
        assert_eq!(
            tauri::async_runtime::block_on(host.load_asset("panel", main, 1, path.clone(), false))
                .unwrap_err()
                .code,
            "surface_stale"
        );
        assert_eq!(
            tauri::async_runtime::block_on(host.load_asset(
                "unknown",
                main,
                1,
                path.clone(),
                false
            ))
            .unwrap_err()
            .code,
            "forbidden"
        );
        assert_eq!(
            tauri::async_runtime::block_on(host.load_asset("main", main, 1, path.clone(), false))
                .unwrap(),
            threex_storage::AssetLoadStatus::Queued
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while main_log.lock().unwrap().frames.len() == before {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(main_redraw.wait_idle());
        assert_eq!(
            main_log.lock().unwrap().asset_uploads,
            vec!["threex-document"]
        );
        assert_eq!(panel_log.lock().unwrap().frames.len(), other);
        let current = inspect(&w, &h);
        assert_eq!(current["state"]["revision"], "1");
        assert_eq!(current["state"]["successful_sync_groups"], "1");
        let frames = main_log.lock().unwrap().frames.len();
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(main_log.lock().unwrap().frames.len(), frames);
        #[cfg(all(
            feature = "asset-job-dialog",
            not(any(target_os = "android", target_os = "ios"))
        ))]
        {
            use threex_storage::asset_batch::BatchMode;
            let jobs = view(&a, "panel");
            host.bind_asset_batch_viewport("main", "panel", 4 << 20)
                .unwrap();
            let document = &h["state"]["document_id"];
            let listing = || {
                ipc(
                    &jobs,
                    json!({"type":"list_asset_batches", "document_id":document}),
                )
                .unwrap()
            };
            let select = || {
                let begin = ipc(
                    &w,
                    json!({"type":"pick", "document_id":document,
                    "origin":[0.2, 0.2, 1.0], "direction":[0.0, 0.0, -1.0]}),
                )
                .unwrap();
                let token = &begin["token"];
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
                loop {
                    let reply = ipc(
                        &w,
                        json!({"type":"poll_pick", "document_id":document, "token":token}),
                    )
                    .unwrap();
                    if reply["status"] != "pending" {
                        assert_eq!(reply["status"], "exact", "{reply}");
                        assert_eq!(reply["hit"]["entity"], 1, "{reply}");
                        break;
                    }
                    assert!(std::time::Instant::now() < deadline);
                    std::thread::yield_now();
                }
                token.as_str().unwrap().parse::<u64>().unwrap()
            };
            assert!(listing()["selection"].is_null());
            let token = select();
            let captured = host.batch_selections.lock().unwrap()["panel"].clone();
            assert_eq!(captured.reference, reference);
            assert_eq!(captured.source, path);
            assert_eq!(captured.memory_limit, 4 << 20);
            assert!(
                listing()["selection"]
                    .as_str()
                    .unwrap()
                    .contains(&reference.id().to_string())
            );
            let commit = |selected| {
                batch_registration::commit_selection(
                    &host.ingress,
                    &host.batch_selections,
                    &host.batches,
                    "panel",
                    selected,
                    (t.0.join("export"), BatchMode::ExportObj),
                    Locale::En,
                )
            };
            // The picker callback may arrive after an explicit deselection.
            ipc(&w, json!({"type":"clear_pick", "document_id":document})).unwrap();
            host.publish_batch_pick("main", token, Some((reference, Some(path.clone()))))
                .unwrap();
            assert!(listing()["selection"].is_null());
            assert_eq!(
                commit(&captured).unwrap_err().code,
                "asset_selection_changed"
            );

            select();
            let before_dialog = host.batch_selections.lock().unwrap()["panel"].clone();
            // Change the selected entity's asset, then pick the replacement
            // while the previous registration still holds the dialog snapshot.
            let (replacement, mut replacement_bytes) = AssetManifest::encode(
                AssetId::from_bytes([9; 16]).unwrap(),
                1,
                [0., 0., 0., 1., 1., 0.],
                offset + p.length,
                &[p],
            )
            .unwrap();
            replacement_bytes.extend_from_slice(&page);
            let replacement_path = t.0.join("replacement.bin");
            fs::write(&replacement_path, replacement_bytes).unwrap();
            let mut replace = super::tests::edit(&h, "2", "1", 1);
            replace["action"]["commands"] = json!(asset_command(1, Some(replacement)).to_vec());
            ipc(&w, replace).unwrap();
            assert_eq!(
                tauri::async_runtime::block_on(host.load_asset(
                    "main",
                    main,
                    1,
                    replacement_path,
                    false
                ))
                .unwrap(),
                threex_storage::AssetLoadStatus::Queued
            );
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while main_log.lock().unwrap().asset_uploads.len() < 2 {
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            select();
            assert_eq!(
                host.batch_selections.lock().unwrap()["panel"].reference,
                replacement
            );
            assert_eq!(
                commit(&before_dialog).unwrap_err().code,
                "asset_selection_changed"
            );
            assert_eq!(listing()["jobs"], json!([]));
            assert!(!t.0.join("export").exists());
            let current = host.batch_selections.lock().unwrap()["panel"].clone();
            assert_eq!(commit(&current).unwrap(), "1");
            assert_eq!(current.memory_limit, 4 << 20);
            let request = |action| json!({"type":"asset_batch", "job":"1", "action":action, "document_id": document});
            ipc(&jobs, request("resume")).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            loop {
                let reply = ipc(&jobs, request("inspect")).unwrap();
                if reply["job"]["status"] == "complete" {
                    assert_eq!(reply["job"]["completed_pages"], 1);
                    break;
                }
                assert!(std::time::Instant::now() < deadline, "{reply}");
                std::thread::yield_now();
            }
        }
        shutdown(&a);
    }
}
