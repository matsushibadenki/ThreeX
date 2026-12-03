//! Bounded native host service. Commands enter; small state/results leave.
use crate::asset_loader::{
    ASSET_LOAD_CAPACITY, AssetLoadStatus, AssetLoaderStats, Completion, DiskSource, Loader,
    PageSource, Task,
};
use crate::edit_proposal::{
    EditProposal, MAX_PROPOSAL_TARGETS, ObjectChange, ProposalError, ProposalInput,
    ReviewedProposal, ViewportSelectionGuard,
};
use crate::scene_picking::{PickPoll, PickTicket, ScenePicker, SubmitPickError};
use crate::texture_mips::{NativeMipBatch, NativeMipCompletion};
use crate::{AutosaveDocument, DocumentStore, StorageError};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use threex_core::{DocumentError, Object, SessionId, SessionStatus};
use threex_renderer::native::{SurfaceHandle, SurfaceOp};
use threex_renderer::streaming::RequestBudget;
const ROOT_METADATA_CAPACITY: usize = 8;
const MAX_COMMAND: usize = 256 * 1024;
const MAX_PROPOSAL_SESSIONS: usize = 64;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerConfig {
    pub queue_capacity: usize,
    pub batch_size: usize,
    pub batch_window: Duration,
    pub result_capacity: usize,
}
impl Default for WorkerConfig {
    fn default() -> Self {
        Self {
            queue_capacity: 32,
            batch_size: 32,
            batch_window: Duration::from_millis(2),
            result_capacity: 64,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkerAction {
    Render(threex_renderer::native::SurfaceRequest),
    ViewCamera {
        target: SurfaceHandle,
        camera: [u32; 16],
    },
    BeginPick {
        target: SurfaceHandle,
        ray: [u32; 6],
    },
    PollPick {
        target: SurfaceHandle,
        token: u64,
    },
    Commit {
        expected_revision: u64,
        commands: Vec<u8>,
    },
    Undo {
        expected_revision: u64,
    },
    Redo {
        expected_revision: u64,
    },
    Protocol(crate::ProtocolRequest),
    ReviewProposal {
        session_id: SessionId,
        base_revision: u64,
        selection: BTreeSet<u32>,
        edits: Vec<ProposalInput>,
        viewport: Option<ViewportSelectionGuard>,
    },
    ApproveProposal {
        session_id: SessionId,
        token: SessionId,
        viewport_required: bool,
    },
    ActivateAssetRevision(Box<crate::AssetRevisionRequest>),
    CollectAssetRevisions,
    InspectSession {
        session_id: threex_core::SessionId,
    },
    BeginAssetJob {
        id: u32,
    },
    FinishAssetJob {
        ticket: threex_renderer::resource_handles::ResourceHandle,
        reference: threex_core::AssetRef,
    },
    LoadAsset {
        target: threex_renderer::native::SurfaceHandle,
        entity: u32,
        path: std::path::PathBuf,
        detail: bool,
    },
    /// Trusted Rust batch: at most eight roots; all detail requests share one allowance.
    StreamAssets {
        target: threex_renderer::native::SurfaceHandle,
        assets: Vec<(u32, std::path::PathBuf)>,
        view: Box<threex_renderer::streaming::StreamingView>,
        budget: threex_renderer::streaming::RequestBudget,
    },
    InspectAssetLoads,
    Save,
    Inspect,
    InspectContentHash,
    ReadObject {
        id: u32,
    },
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerRequest {
    pub id: u64,
    pub action: WorkerAction,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkerCode {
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
    ProposalUnavailable,
    ProposalOutsideSelection,
    ProposalEmpty,
    ProposalSelectionChanged,
}
impl WorkerCode {
    /// Stable codes stay locale-independent; hosts may replace these default translations.
    pub fn message(self, locale: &str) -> &'static str {
        let (en, ja, zh) = match self {
            Self::SessionClosed => ("Session is closed", "sessionは終了済みです", "会话已关闭"),
            Self::SessionUnknown => (
                "Session has not started",
                "sessionは開始されていません",
                "会话尚未开始",
            ),
            Self::DocumentMismatch => ("Wrong document", "文書IDが一致しません", "文档 ID 不匹配"),
            Self::SequenceGap => (
                "Session sequence gap",
                "sessionの連番が欠落しています",
                "会话序号不连续",
            ),
            Self::SessionLimit => (
                "Document session limit reached",
                "文書のsession上限に達しました",
                "文档会话达到上限",
            ),
            Self::UnsupportedProtocol => (
                "Unsupported request protocol",
                "未対応のrequest protocolです",
                "不支持的请求协议",
            ),
            Self::QueueFull => ("Edit queue is full", "編集キューが満杯です", "编辑队列已满"),
            Self::Stopped => (
                "Worker has stopped",
                "workerは停止しています",
                "工作线程已停止",
            ),
            Self::InvalidId => (
                "Request ID must be nonzero",
                "request IDは0以外を指定してください",
                "请求 ID 不能为零",
            ),
            Self::CommandTooLarge => (
                "Command exceeds the limit",
                "命令が上限を超えています",
                "命令超过限制",
            ),
            Self::RequestMismatch => (
                "Request ID has different content",
                "同じrequest IDの内容が一致しません",
                "相同请求 ID 的内容不一致",
            ),
            Self::Expired => (
                "Request result expired; resynchronize",
                "結果が期限切れです。状態を再同期してください",
                "请求结果已过期，请重新同步状态",
            ),
            Self::RevisionConflict => (
                "Document revision changed",
                "文書のrevisionが変わりました",
                "文档版本已改变",
            ),
            Self::InvalidCommand => ("Invalid edit", "無効な編集です", "无效编辑"),
            Self::ProposalUnavailable => (
                "Preview the proposal again",
                "編集提案をもう一度確認してください",
                "请重新预览编辑提案",
            ),
            Self::ProposalOutsideSelection => (
                "The proposal targets an object outside the selection",
                "選択範囲外のオブジェクトが提案に含まれています",
                "提案包含选择范围之外的对象",
            ),
            Self::ProposalEmpty => (
                "The proposal contains no changes",
                "提案に変更がありません",
                "提案中没有更改",
            ),
            Self::ProposalSelectionChanged => (
                "Viewport selection changed. Preview the proposal again.",
                "ビューポートの選択が変わりました。提案をもう一度確認してください。",
                "视口选择已更改。请重新预览提案。",
            ),
            Self::HistoryCapacity => (
                "Edit history limit exceeded",
                "編集履歴の上限を超えています",
                "编辑历史超过限制",
            ),
            Self::NoHistory => (
                "No undo or redo entry",
                "UndoまたはRedoの履歴がありません",
                "没有撤销或重做记录",
            ),
            Self::JournalLimit => (
                "Journal is full; save a checkpoint",
                "journalが満杯です。保存してください",
                "日志已满，请保存检查点",
            ),
            Self::StorageFailure => (
                "Storage operation failed; resynchronize",
                "保存処理に失敗しました。状態を再同期してください",
                "存储操作失败，请重新同步状态",
            ),
        };
        match locale {
            "ja" => ja,
            "zh-CN" => zh,
            _ => en,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerFailure {
    pub code: WorkerCode,
    pub current_revision: u64,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerState {
    pub document_id: threex_core::DocumentId,
    pub revision: u64,
    pub objects: usize,
    pub saved_revision: Option<u64>,
    pub dirty: bool,
    pub discarded_journal_bytes: u64,
    pub successful_sync_groups: u64,
}
#[derive(Clone, Debug, PartialEq)]
pub enum WorkerOutcome {
    ProposalReviewed {
        token: SessionId,
        revision: u64,
        changes: Vec<ObjectChange>,
    },
    CollectedAssets {
        report: crate::asset_gc::AssetGcReport,
        state: WorkerState,
    },
    Picking {
        token: u64,
        status: PickPoll,
        asset: Option<(threex_core::AssetRef, Option<std::path::PathBuf>)>,
        state: WorkerState,
    },
    AssetLoad {
        status: AssetLoadStatus,
        ticket: Option<threex_renderer::resource_handles::ResourceHandle>,
        state: WorkerState,
    },
    StreamAssets {
        accepted: usize,
        state: WorkerState,
    },
    AssetLoads {
        stats: AssetLoaderStats,
        state: WorkerState,
    },
    AssetJob {
        ticket: Option<threex_renderer::resource_handles::ResourceHandle>,
        reference: Option<threex_core::AssetRef>,
        state: WorkerState,
    },
    AssetFinished {
        accepted: bool,
        reference: Option<threex_core::AssetRef>,
        state: WorkerState,
    },
    Rendered {
        result:
            Result<threex_renderer::native::FrameStatus, threex_renderer::native::SurfaceFailure>,
        state: WorkerState,
    },
    ContentHash {
        hash: threex_core::ContentHash,
        state: WorkerState,
    },
    Session {
        session_id: threex_core::SessionId,
        sequence: Option<u64>,
        status: Option<threex_core::SessionStatus>,
        state: WorkerState,
    },
    Protocol {
        revision: u64,
        replayed: bool,
        state: WorkerState,
    },
    Changed {
        revision: u64,
        state: WorkerState,
    },
    Saved {
        generation: u64,
        state: WorkerState,
    },
    State(WorkerState),
    Object {
        id: u32,
        object: Option<Object>,
        state: WorkerState,
    },
}
#[derive(Clone, Debug, PartialEq)]
pub struct WorkerReply {
    pub id: u64,
    pub replayed: bool,
    pub result: Result<WorkerOutcome, WorkerFailure>,
}
#[derive(Debug)]
pub struct RejectedRequest {
    pub request: WorkerRequest,
    pub code: WorkerCode,
}
#[derive(Debug)]
pub enum WorkerStartError {
    InvalidConfig,
    Thread(std::io::Error),
    Storage(StorageError),
    Stopped,
}
pub(crate) struct Message {
    request: WorkerRequest,
    reply: mpsc::Sender<WorkerReply>,
}
pub(crate) enum Envelope {
    Client(Message),
    Asset(Completion),
    Texture(NativeMipCompletion),
    Wake,
}
/// Window-independent client. Submission never waits for queue space or disk IO.
#[derive(Clone)]
pub struct WorkerClient {
    sender: Arc<Mutex<Option<mpsc::SyncSender<Envelope>>>>,
    closed: Arc<AtomicBool>,
}
impl WorkerClient {
    pub fn try_submit(
        &self,
        request: WorkerRequest,
    ) -> Result<mpsc::Receiver<WorkerReply>, RejectedRequest> {
        let reject = |request, code| Err(RejectedRequest { request, code });
        if request.id == 0 {
            return reject(request, WorkerCode::InvalidId);
        }
        if matches!(&request.action,WorkerAction::Commit {commands,..} if commands.len()>MAX_COMMAND)
        {
            return reject(request, WorkerCode::CommandTooLarge);
        }
        if matches!(&request.action,WorkerAction::Protocol(r) if r.action.parts().2.len()>MAX_COMMAND)
        {
            return reject(request, WorkerCode::CommandTooLarge);
        }
        if matches!(&request.action, WorkerAction::ReviewProposal { selection, edits, .. }
            if selection.len() > MAX_PROPOSAL_TARGETS || edits.len() > MAX_PROPOSAL_TARGETS)
        {
            return reject(request, WorkerCode::CommandTooLarge);
        }
        if matches!(&request.action,WorkerAction::LoadAsset {path,..} if path.as_os_str().as_encoded_bytes().len()>8192)
        {
            return reject(request, WorkerCode::CommandTooLarge);
        }
        if matches!(&request.action,WorkerAction::StreamAssets {assets,..} if assets.len()>8 || assets.iter().any(|(_,p)|p.as_os_str().as_encoded_bytes().len()>8192))
        {
            return reject(request, WorkerCode::CommandTooLarge);
        }
        let Ok(sender) = self.sender.lock() else {
            return reject(request, WorkerCode::Stopped);
        };
        let Some(sender) = sender.as_ref() else {
            return reject(request, WorkerCode::Stopped);
        };
        let (reply, receiver) = mpsc::channel();
        match sender.try_send(Envelope::Client(Message { request, reply })) {
            Ok(()) => Ok(receiver),
            Err(mpsc::TrySendError::Full(Envelope::Client(m))) => {
                reject(m.request, WorkerCode::QueueFull)
            }
            Err(mpsc::TrySendError::Disconnected(Envelope::Client(m))) => {
                reject(m.request, WorkerCode::Stopped)
            }
            _ => unreachable!("client envelope"),
        }
    }
}
/// The application owns this service; windows retain clients only. Drop closes ingress
/// and drains accepted work asynchronously. Explicit shutdown joins after that drain.
pub struct JournalWorker {
    client: WorkerClient,
    join: Option<thread::JoinHandle<()>>,
    pub initial_state: WorkerState,
}
impl JournalWorker {
    pub fn start(store: DocumentStore, config: WorkerConfig) -> Result<Self, WorkerStartError> {
        Self::start_with_surfaces(
            store,
            config,
            threex_renderer::native::NativeSurfaces::default(),
        )
    }
    pub fn start_with_surfaces(
        store: DocumentStore,
        config: WorkerConfig,
        surfaces: threex_renderer::native::NativeSurfaces,
    ) -> Result<Self, WorkerStartError> {
        Self::start_native(store, config, surfaces, Arc::new(DiskSource))
    }
    pub(crate) fn start_native(
        store: DocumentStore,
        config: WorkerConfig,
        surfaces: threex_renderer::native::NativeSurfaces,
        source: Arc<dyn PageSource>,
    ) -> Result<Self, WorkerStartError> {
        if !(1..=64).contains(&config.queue_capacity)
            || !(1..=32).contains(&config.batch_size)
            || !(1..=256).contains(&config.result_capacity)
            || config.batch_window > Duration::from_millis(50)
        {
            return Err(WorkerStartError::InvalidConfig);
        }
        let manifest_bytes = threex_core::hierarchy_asset::MAX_MANIFEST_BYTES as u64;
        let decoded_bytes = threex_core::asset_pages::MAX_DECODED_MANIFEST_BYTES;
        let cpu_bytes = u64::from(ASSET_LOAD_CAPACITY)
            * (2 * threex_core::asset_pages::MAX_PAGE_BYTES + manifest_bytes + decoded_bytes)
            + ROOT_METADATA_CAPACITY as u64 * decoded_bytes;
        surfaces
            .reserve_asset_loader_memory(cpu_bytes)
            .map_err(|_| WorkerStartError::InvalidConfig)?;
        let (sender, receiver) = mpsc::sync_channel(config.queue_capacity);
        let (ready, startup) = mpsc::channel();
        let closed = Arc::new(AtomicBool::new(false));
        let driver_closed = closed.clone();
        let completion_sender = sender.clone();
        let join = thread::Builder::new()
            .name("threex-document".into())
            .spawn(move || {
                let saved = match store.load_checkpoint() {
                    Ok(d) => Some(d.document.revision()),
                    Err(StorageError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => None,
                    Err(StorageError::NoValidGeneration) => None,
                    Err(e) => {
                        let _ = ready.send(Err(e));
                        return;
                    }
                };
                let texture_root = store.root.clone();
                let mip_loader =
                    match crate::texture_mips::native_mip_loader(completion_sender.clone()) {
                        Ok(loader) => loader,
                        Err(e) => {
                            let _ = ready.send(Err(StorageError::Io(e)));
                            return;
                        }
                    };
                let owner = match AutosaveDocument::open(store) {
                    Ok(d) => d,
                    Err(e) => {
                        let _ = ready.send(Err(e));
                        return;
                    }
                };
                let render_stamp = Some(owner.document().scene().stamp());
                let loader = match Loader::new(completion_sender, source) {
                    Ok(loader) => loader,
                    Err(e) => {
                        let _ = ready.send(Err(StorageError::Io(e)));
                        return;
                    }
                };
                let mut service = Service {
                    loader,
                    mip_loader,
                    texture_root,
                    mip_batches: 0,
                    mip_waiters: BTreeMap::new(),
                    picks: BTreeMap::new(),
                    load_tickets: threex_renderer::resource_handles::ResourcePool::new(
                        ASSET_LOAD_CAPACITY,
                    ),
                    loads: BTreeMap::new(),
                    load_stats: AssetLoaderStats::default(),
                    root_metadata: BTreeMap::new(),
                    stream_batch: None,
                    closed: driver_closed,
                    render_stamp,
                    asset_jobs: threex_renderer::resource_handles::ResourcePool::new(128),
                    asset_guards: BTreeMap::new(),
                    surfaces,
                    owner,
                    proposals: BTreeMap::new(),
                    saved,
                    sync_groups: 0,
                    highest: 0,
                    cache: BTreeMap::new(),
                    order: VecDeque::new(),
                    config,
                };
                if ready.send(Ok(service.state())).is_err() {
                    return;
                }
                service.run(receiver);
            })
            .map_err(WorkerStartError::Thread)?;
        let initial_state = startup
            .recv()
            .map_err(|_| WorkerStartError::Stopped)?
            .map_err(WorkerStartError::Storage)?;
        Ok(Self {
            client: WorkerClient {
                sender: Arc::new(Mutex::new(Some(sender))),
                closed,
            },
            join: Some(join),
            initial_state,
        })
    }
    pub fn client(&self) -> WorkerClient {
        self.client.clone()
    }
    fn close(&self) {
        if let Ok(mut sender) = self.client.sender.lock()
            && let Some(sender) = sender.take()
        {
            self.client.closed.store(true, Ordering::Release);
            let _ = sender.try_send(Envelope::Wake);
        }
    }
    pub fn shutdown(mut self) -> thread::Result<()> {
        self.close();
        self.join.take().unwrap().join()
    }
}
impl Drop for JournalWorker {
    fn drop(&mut self) {
        self.close();
    }
}
type ResultValue = Result<WorkerOutcome, WorkerFailure>;
struct LoadJob {
    guard: threex_core::AssetJobGuard,
    target: threex_renderer::native::SurfaceHandle,
    path: std::path::PathBuf,
    level: u32,
    remaining: VecDeque<u32>,
    detail: bool,
    cancelled: bool,
    streaming: Option<(
        threex_renderer::streaming::StreamingView,
        Arc<Mutex<StreamingAllowance>>,
    )>,
}
struct StreamingAllowance {
    base: RequestBudget,
    remaining: RequestBudget,
    detail_used: RequestBudget,
}
impl StreamingAllowance {
    fn new(base: RequestBudget) -> Self {
        Self {
            base,
            remaining: base,
            detail_used: RequestBudget {
                requests: 0,
                visits: 0,
                bytes: 0,
            },
        }
    }

    fn detail_budget(&self, cap: RequestBudget) -> RequestBudget {
        RequestBudget {
            requests: self
                .remaining
                .requests
                .min(cap.requests.saturating_sub(self.detail_used.requests)),
            visits: self
                .remaining
                .visits
                .min(cap.visits.saturating_sub(self.detail_used.visits)),
            bytes: self
                .remaining
                .bytes
                .min(cap.bytes.saturating_sub(self.detail_used.bytes)),
        }
    }

    fn charge_detail(&mut self, used: RequestBudget) {
        self.remaining.requests -= used.requests;
        self.remaining.visits -= used.visits;
        self.remaining.bytes -= used.bytes;
        self.detail_used.requests += used.requests;
        self.detail_used.visits += used.visits;
        self.detail_used.bytes += used.bytes;
    }
}
#[derive(PartialEq)]
struct StreamBatchKey {
    target: threex_renderer::native::SurfaceHandle,
    assets: Vec<(u32, std::path::PathBuf)>,
    view: threex_renderer::streaming::StreamingView,
    budget: threex_renderer::streaming::RequestBudget,
    stamp: threex_core::SceneStamp,
}
struct ViewPicking {
    target: SurfaceHandle,
    picker: ScenePicker,
    active: Option<(u64, PickTicket)>,
    camera: Option<[u32; 16]>,
}

enum ProposalState {
    Reviewed(ReviewedProposal),
    Approved(crate::ProtocolRequest),
}

struct PendingProposal {
    token: SessionId,
    state: ProposalState,
    viewport: Option<ViewportSelectionGuard>,
}

struct Service {
    picks: BTreeMap<u64, ViewPicking>,
    loader: Loader,
    load_tickets: threex_renderer::resource_handles::ResourcePool<()>,
    loads: BTreeMap<threex_renderer::resource_handles::ResourceHandle, LoadJob>,
    load_stats: AssetLoaderStats,
    root_metadata: BTreeMap<
        (std::path::PathBuf, threex_core::AssetRef),
        Arc<threex_core::asset_pages::AssetManifest>,
    >,
    stream_batch: Option<StreamBatchKey>,
    closed: Arc<AtomicBool>,
    asset_jobs: threex_renderer::resource_handles::ResourcePool<()>,
    asset_guards:
        BTreeMap<threex_renderer::resource_handles::ResourceHandle, threex_core::AssetJobGuard>,
    render_stamp: Option<threex_core::SceneStamp>,
    surfaces: threex_renderer::native::NativeSurfaces,
    owner: AutosaveDocument,
    proposals: BTreeMap<SessionId, PendingProposal>,
    mip_loader: mpsc::SyncSender<NativeMipBatch>,
    texture_root: std::path::PathBuf,
    mip_batches: usize,
    mip_waiters: BTreeMap<u64, threex_renderer::native::SurfaceHandle>,
    saved: Option<u64>,
    sync_groups: u64,
    highest: u64,
    cache: BTreeMap<u64, (WorkerAction, ResultValue)>,
    order: VecDeque<u64>,
    config: WorkerConfig,
}
impl Service {
    fn check_proposal_viewport(
        &self,
        viewport: Option<&ViewportSelectionGuard>,
    ) -> Result<(), WorkerFailure> {
        if viewport
            .is_some_and(|guard| !guard.is_current() || self.surfaces.size(guard.surface).is_err())
        {
            return Err(self.failure(WorkerCode::ProposalSelectionChanged));
        }
        Ok(())
    }

    fn review_proposal(
        &mut self,
        session: SessionId,
        revision: u64,
        selection: &BTreeSet<u32>,
        edits: &[ProposalInput],
        viewport: Option<&ViewportSelectionGuard>,
    ) -> ResultValue {
        let document = self.owner.document();
        if matches!(
            document.session_status(session),
            Some(SessionStatus::Closed { .. })
        ) {
            return Err(self.failure(WorkerCode::SessionClosed));
        }
        // A failed re-review must invalidate the previous preview for this session.
        self.proposals.remove(&session);
        self.check_proposal_viewport(viewport)?;
        self.proposals.retain(|id, _| {
            !matches!(
                document.session_status(*id),
                Some(SessionStatus::Closed { .. })
            )
        });
        if self.proposals.len() == MAX_PROPOSAL_SESSIONS {
            return Err(self.failure(WorkerCode::SessionLimit));
        }
        let reviewed = EditProposal {
            document_id: document.document_id().expect("persisted document identity"),
            base_revision: revision,
            edits: edits.iter().cloned().map(Into::into).collect(),
        }
        .review(document, selection)
        .map_err(|error| match error {
            ProposalError::WrongDocument => self.failure(WorkerCode::DocumentMismatch),
            ProposalError::Empty => self.failure(WorkerCode::ProposalEmpty),
            ProposalError::Limit => self.failure(WorkerCode::CommandTooLarge),
            ProposalError::OutsideSelection(_) => {
                self.failure(WorkerCode::ProposalOutsideSelection)
            }
            ProposalError::DuplicateTarget(_) | ProposalError::UnknownTarget(_) => {
                self.failure(WorkerCode::InvalidCommand)
            }
            ProposalError::Edit(error) => self.storage_error(StorageError::Edit(error)),
        })?;
        let token = crate::new_session_id().map_err(|error| self.storage_error(error.into()))?;
        let changes = reviewed.changes().to_vec();
        self.proposals.insert(
            session,
            PendingProposal {
                token,
                state: ProposalState::Reviewed(reviewed),
                viewport: viewport.cloned(),
            },
        );
        Ok(WorkerOutcome::ProposalReviewed {
            token,
            revision,
            changes,
        })
    }

    fn approve_proposal(
        &mut self,
        session: SessionId,
        token: SessionId,
        viewport_required: bool,
    ) -> ResultValue {
        let Some(current) = self.proposals.get(&session) else {
            return Err(self.failure(WorkerCode::ProposalUnavailable));
        };
        if current.token != token {
            return Err(self.failure(WorkerCode::ProposalUnavailable));
        }
        let PendingProposal {
            state, viewport, ..
        } = self.proposals.remove(&session).expect("validated proposal");
        let request = match state {
            ProposalState::Approved(request) => request,
            ProposalState::Reviewed(review) => {
                let document = self.owner.document();
                if review.base_revision() != document.revision() {
                    return Err(self.failure(WorkerCode::RevisionConflict));
                }
                if matches!(
                    document.session_status(session),
                    Some(SessionStatus::Closed { .. })
                ) {
                    return Err(self.failure(WorkerCode::SessionClosed));
                }
                let sequence = document
                    .session_sequence(session)
                    .unwrap_or(0)
                    .checked_add(1)
                    .ok_or_else(|| self.failure(WorkerCode::InvalidId))?;
                review.approve(session, sequence)
            }
        };
        // An existing receipt can be replayed after selection changes. An
        // uncommitted write must still pass the selection check.
        if self.owner.document().session_sequence(session).unwrap_or(0) < request.sequence {
            if viewport_required && viewport.is_none() {
                return Err(self.failure(WorkerCode::ProposalSelectionChanged));
            }
            self.check_proposal_viewport(viewport.as_ref())?;
        }
        let generation = self.owner.document().request_generation();
        let result = self.owner.request(&request);
        self.proposals.insert(
            session,
            PendingProposal {
                token,
                state: ProposalState::Approved(request),
                viewport,
            },
        );
        if self.owner.document().request_generation() != generation {
            self.sync_groups += 1;
        }
        result
            .map(|receipt| WorkerOutcome::Protocol {
                revision: receipt.revision,
                replayed: receipt.replayed,
                state: self.state(),
            })
            .map_err(|error| self.storage_error(error))
    }

    fn update_pick_view(&mut self, target: SurfaceHandle, camera: Option<[u32; 16]>) {
        if let Some(view) = self.picks.get_mut(&target.id)
            && view.target == target
            && (camera.is_none() || view.camera != camera)
        {
            view.camera = camera;
            view.picker.invalidate();
        }
    }

    fn begin_pick(
        &mut self,
        target: SurfaceHandle,
        token: u64,
        ray: [u32; 6],
    ) -> Result<WorkerOutcome, StorageError> {
        if self.surfaces.size(target).is_err() {
            return Ok(self.pick_reply(token, PickPoll::Stale));
        }
        self.picks
            .retain(|_, view| self.surfaces.size(view.target).is_ok());
        use std::collections::btree_map::Entry;
        let view = match self.picks.entry(target.id) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(ViewPicking {
                target,
                picker: ScenePicker::new()?,
                active: None,
                camera: None,
            }),
        };
        for ((path, _), manifest) in &self.root_metadata {
            view.picker.register_shared(manifest.clone(), path.clone());
        }
        let [x, y, z, dx, dy, dz] = ray.map(f32::from_bits);
        let ticket = view.picker.submit(
            self.owner.document().scene(),
            [x, y, z],
            [dx, dy, dz],
            4096,
            Default::default(),
        );
        match ticket {
            Ok(ticket) => {
                view.active = Some((token, ticket));
                Ok(self.pick_reply(token, PickPoll::Pending))
            }
            Err(SubmitPickError::Busy) => Err(StorageError::Busy),
            Err(SubmitPickError::InvalidRay(_)) => Err(StorageError::Edit(
                DocumentError::InvalidCommand("invalid pick ray".into()),
            )),
            Err(SubmitPickError::Stopped) => Ok(self.pick_reply(token, PickPoll::Stopped)),
        }
    }

    fn pick_reply(&self, token: u64, status: PickPoll) -> WorkerOutcome {
        let asset = match &status {
            PickPoll::Ready(crate::scene_picking::ScenePickResult::Exact(Some((entity, _)))) => {
                self.owner
                    .document()
                    .scene()
                    .object(*entity)
                    .and_then(|object| object.asset)
                    .map(|reference| {
                        let source = self
                            .root_metadata
                            .keys()
                            .find(|(_, asset)| *asset == reference)
                            .map(|(path, _)| path.clone());
                        (reference, source)
                    })
            }
            _ => None,
        };
        WorkerOutcome::Picking {
            token,
            status,
            asset,
            state: self.state(),
        }
    }

    fn poll_pick(&mut self, target: SurfaceHandle, token: u64) -> WorkerOutcome {
        let status = if self.surfaces.size(target).is_err() {
            PickPoll::Stale
        } else if let Some(view) = self.picks.get_mut(&target.id)
            && view.target == target
            && let Some((active, ticket)) = &view.active
            && *active == token
        {
            let status = view.picker.poll(self.owner.document().scene(), ticket);
            if status != PickPoll::Pending {
                view.active = None;
            }
            status
        } else {
            PickPoll::Stale
        };
        self.pick_reply(token, status)
    }

    fn render(
        &mut self,
        request: &threex_renderer::native::SurfaceRequest,
    ) -> Result<threex_renderer::native::FrameStatus, threex_renderer::native::SurfaceFailure> {
        use threex_renderer::native::FrameStatus;
        let document = self.owner.document();
        let target = request.handle;
        if request.op.is_draw() {
            self.surfaces.sync_document_textures(target, document);
        }
        let status = self.surfaces.execute(document.scene(), request)?;
        if status == FrameStatus::Detached {
            self.mip_waiters.remove(&target.id);
        }
        if status == FrameStatus::Presented {
            let requests: Vec<_> = self
                .surfaces
                .take_document_mips(target)
                .into_iter()
                .filter_map(|request| {
                    let material = document.textures().materials.get(request.material)?;
                    Some((
                        request,
                        self.texture_root
                            .join(crate::texture_sidecar_name(material.source)),
                        material.layout.clone(),
                    ))
                })
                .collect();
            if !requests.is_empty() {
                let batch = NativeMipBatch { target, requests };
                let submitted = if self.mip_batches >= 3 {
                    Err(mpsc::TrySendError::Full(batch))
                } else {
                    self.mip_loader.try_send(batch)
                };
                match submitted {
                    Ok(()) => self.mip_batches += 1,
                    Err(error) => {
                        let full = matches!(&error, mpsc::TrySendError::Full(_));
                        let (mpsc::TrySendError::Full(batch)
                        | mpsc::TrySendError::Disconnected(batch)) = error;
                        for (request, _, _) in batch.requests {
                            self.surfaces.complete_document_mip(
                                target,
                                document,
                                request,
                                Err(threex_core::texture_mips::MipError::Budget),
                            );
                        }
                        if full {
                            self.mip_waiters.insert(target.id, target);
                        }
                    }
                }
            }
        }
        Ok(status)
    }

    fn complete_mips(&mut self, completion: NativeMipCompletion) {
        self.mip_batches -= 1;
        let mut changed = false;
        for (request, page) in completion.pages {
            changed |= self.surfaces.complete_document_mip(
                completion.target,
                self.owner.document(),
                request,
                page.as_deref().map_err(|&e| e),
            );
        }
        if changed {
            self.mip_waiters
                .insert(completion.target.id, completion.target);
        }
        for target in std::mem::take(&mut self.mip_waiters).into_values() {
            self.surfaces.asset_changed(target);
        }
    }

    fn load_asset(
        &mut self,
        target: threex_renderer::native::SurfaceHandle,
        entity: u32,
        path: &std::path::Path,
        detail: bool,
    ) -> WorkerOutcome {
        let outcome = |this: &Self, status, ticket| WorkerOutcome::AssetLoad {
            status,
            ticket,
            state: this.state(),
        };
        if self.surfaces.size(target).is_err() {
            return outcome(self, AssetLoadStatus::StaleTarget, None);
        }
        let Some(guard) = self.owner.document().asset_job_guard(entity) else {
            return outcome(self, AssetLoadStatus::MissingReference, None);
        };
        if let Some((&ticket, _)) = self.loads.iter().find(|(_, job)| {
            !job.cancelled
                && job.target == target
                && job.guard == guard
                && job.path == path
                && job.detail == detail
        }) {
            return outcome(self, AssetLoadStatus::Queued, Some(ticket));
        }
        let Some(ticket) = self.load_tickets.reserve() else {
            self.load_stats.capacity_rejections += 1;
            return outcome(self, AssetLoadStatus::Busy, None);
        };
        let task = Task {
            priority: f64::INFINITY,
            cancelled: false,
            ticket,
            path: path.to_owned(),
            reference: guard.reference(),
            level: 0,
            manifest: self
                .root_metadata
                .get(&(path.to_owned(), guard.reference()))
                .cloned(),
        };
        if self.loader.submit(task).is_err() {
            self.load_tickets.release(ticket);
            self.load_stats.capacity_rejections += 1;
            return outcome(self, AssetLoadStatus::Busy, None);
        }
        for job in self
            .loads
            .values_mut()
            .filter(|j| j.target == target && j.guard.entity() == entity)
        {
            job.cancelled = true;
        }
        self.loads.insert(
            ticket,
            LoadJob {
                guard,
                target,
                path: path.to_owned(),
                level: 0,
                remaining: VecDeque::new(),
                detail,
                cancelled: false,
                streaming: None,
            },
        );
        self.load_stats.queued += 1;
        self.load_stats.pending(self.loads.len());
        outcome(self, AssetLoadStatus::Queued, Some(ticket))
    }
    fn reduced_geometry_prefetch(
        &self,
        target: threex_renderer::native::SurfaceHandle,
    ) -> Option<RequestBudget> {
        let base = RequestBudget::default();
        let cap = self.surfaces.geometry_prefetch_budget(target, base);
        (cap != base).then_some(cap)
    }

    fn stream_assets(
        &mut self,
        target: threex_renderer::native::SurfaceHandle,
        assets: &[(u32, std::path::PathBuf)],
        view: threex_renderer::streaming::StreamingView,
        mut budget: threex_renderer::streaming::RequestBudget,
    ) -> WorkerOutcome {
        budget.requests = budget.requests.min(4096);
        budget.visits = budget.visits.min(4096);
        let key = StreamBatchKey {
            target,
            assets: assets.to_vec(),
            view,
            budget,
            stamp: self.owner.document().scene().stamp(),
        };
        let pending = self
            .loads
            .values()
            .filter(|j| j.target == target && j.streaming.is_some() && !j.cancelled)
            .count();
        if self.stream_batch.as_ref() == Some(&key)
            && pending > 0
            && self.surfaces.size(target).is_ok()
        {
            return WorkerOutcome::StreamAssets {
                accepted: pending,
                state: self.state(),
            };
        }
        let compatible = self.stream_batch.as_ref().is_some_and(|old| {
            old.target == target
                && old.view == view
                && old.budget == budget
                && old.stamp == key.stamp
        });
        let retained: std::collections::BTreeSet<_> = self
            .loads
            .iter()
            .filter(|(_, j)| {
                compatible
                    && !j.cancelled
                    && j.target == target
                    && j.streaming.is_some()
                    && assets
                        .iter()
                        .any(|(id, path)| *id == j.guard.entity() && *path == j.path)
            })
            .map(|(&ticket, _)| ticket)
            .collect();
        let shared = retained
            .first()
            .and_then(|ticket| {
                self.loads[ticket]
                    .streaming
                    .as_ref()
                    .map(|(_, b)| b.clone())
            })
            .unwrap_or_else(|| Arc::new(Mutex::new(StreamingAllowance::new(budget))));
        self.loader.reprioritize(|task| {
            if let Some(job) = self.loads.get(&task.ticket)
                && job.target == target
                && job.streaming.is_some()
            {
                task.cancelled = !retained.contains(&task.ticket);
                if task.cancelled {
                    task.priority = f64::NEG_INFINITY;
                }
            }
        });
        self.stream_batch = Some(key);
        for (ticket, job) in self
            .loads
            .iter_mut()
            .filter(|(_, j)| j.target == target && j.streaming.is_some())
        {
            if !retained.contains(ticket) {
                job.cancelled = true;
            }
        }
        self.load_stats.streaming_batches += 1;
        let mut accepted = retained.len();
        // Metadata-known assets compete by projected root error; unknown roots bootstrap first.
        let camera = threex_core::visibility::BoundsView::new(
            &view.camera.map(f32::from_bits),
            view.size[0],
            view.size[1],
        );
        let mut ordered: Vec<_> = assets.iter().collect();
        let priority = |(entity, path): &&(u32, std::path::PathBuf)| {
            let document = self.owner.document();
            document
                .asset_job_guard(*entity)
                .and_then(|g| self.root_metadata.get(&(path.clone(), g.reference())))
                .and_then(|m| {
                    document.scene().world_transform(*entity).map(|model| {
                        camera.as_ref().map_or(f64::INFINITY, |v| {
                            let a = v.assess(m.bounds(), &model, m.page(0).unwrap().error);
                            if a.visibility == threex_core::visibility::BoundsVisibility::Outside {
                                0.
                            } else {
                                a.error_pixels
                            }
                        })
                    })
                })
                .unwrap_or(f64::INFINITY)
        };
        ordered.sort_by(|a, b| priority(b).total_cmp(&priority(a)).then(a.0.cmp(&b.0)));
        let mut seen = std::collections::BTreeSet::new();
        for (entity, path) in ordered {
            if retained
                .iter()
                .any(|ticket| self.loads[ticket].guard.entity() == *entity)
            {
                continue;
            }
            let root_bytes = threex_core::asset_pages::MAX_PAGE_BYTES
                + threex_core::hierarchy_asset::MAX_MANIFEST_BYTES as u64;
            let remaining = shared.lock().unwrap().remaining;
            if !seen.insert(*entity) || remaining.requests == 0 || remaining.bytes < root_bytes {
                continue;
            }
            // Do not coalesce with a legacy job: this view has its own shared request accounting.
            for job in self
                .loads
                .values_mut()
                .filter(|j| j.target == target && j.guard.entity() == *entity)
            {
                job.cancelled = true;
            }
            if let WorkerOutcome::AssetLoad {
                ticket: Some(ticket),
                ..
            } = self.load_asset(target, *entity, path, true)
                && let Some(job) = self.loads.get_mut(&ticket)
            {
                job.streaming = Some((view, shared.clone()));
                let mut allowance = shared.lock().unwrap();
                allowance.remaining.requests -= 1;
                allowance.remaining.bytes -= root_bytes;
                self.load_stats.streaming_reserved_bytes += root_bytes;
                accepted += 1;
                self.load_stats.streaming_reserved_requests += 1;
            }
        }
        WorkerOutcome::StreamAssets {
            accepted,
            state: self.state(),
        }
    }
    fn complete_load(&mut self, completion: Completion) {
        if !self
            .loads
            .get(&completion.ticket)
            .is_some_and(|job| job.level == completion.level)
        {
            return;
        }
        let Some(mut job) = self.loads.remove(&completion.ticket) else {
            return;
        };
        let document = self.owner.document();
        if job.cancelled || !document.accepts_asset_result(&job.guard, job.guard.reference()) {
            self.load_stats.stale += 1;
        } else if let Some(manifest) = completion.loaded.manifest {
            let cache_key = (job.path.clone(), manifest.reference());
            if !self.root_metadata.contains_key(&cache_key)
                && self.root_metadata.len() == ROOT_METADATA_CAPACITY
            {
                self.root_metadata.pop_first();
            }
            self.root_metadata
                .insert(cache_key, Arc::new(manifest.clone()));
            self.load_stats.cached_decoded_manifest_bytes = self
                .root_metadata
                .values()
                .map(|manifest| manifest.decoded_bytes())
                .sum();
            if job.level == 0 && job.detail {
                if let Some((view, budget)) = &job.streaming {
                    if let Some(model) = document.scene().world_transform(job.guard.entity()) {
                        let mut allowance = budget.lock().unwrap();
                        let cap = self
                            .surfaces
                            .geometry_prefetch_budget(job.target, allowance.base);
                        let before = allowance.detail_budget(cap);
                        let mut remaining = before;
                        let plan = threex_renderer::streaming::plan(
                            &manifest,
                            &model,
                            *view,
                            &mut remaining,
                        );
                        let used = RequestBudget {
                            requests: before.requests - remaining.requests,
                            visits: before.visits - remaining.visits,
                            bytes: before.bytes - remaining.bytes,
                        };
                        allowance.charge_detail(used);
                        self.load_stats.streaming_reserved_bytes += used.bytes;
                        self.load_stats.streaming_reserved_requests += used.requests as u64;
                        self.load_stats.streaming_visits += used.visits as u64;
                        job.remaining = plan.pages.into();
                    }
                } else if let Some(mut budget) = self.reduced_geometry_prefetch(job.target) {
                    // Explicit detail loads have no view. Use conservative projected
                    // error and preserve complete child groups under the reduced cap.
                    let view = threex_renderer::streaming::StreamingView {
                        camera: [0; 16],
                        size: [0; 2],
                        error_pixels: 2f32.to_bits(),
                    };
                    if let Some(model) = document.scene().world_transform(job.guard.entity()) {
                        job.remaining =
                            threex_renderer::streaming::plan(&manifest, &model, view, &mut budget)
                                .pages
                                .into();
                    }
                } else if let Some(h) = manifest.hierarchy() {
                    let mut order: Vec<u32> =
                        h.nodes()[0].children.iter().map(|&n| n as u32).collect();
                    let mut at = 0;
                    while at < order.len() {
                        let n = order[at] as usize;
                        order.extend(h.nodes()[n].children.iter().map(|&c| c as u32));
                        at += 1;
                    }
                    job.remaining = order.into();
                } else if manifest.page(1).is_some() {
                    job.remaining.push_back(1);
                }
            }
            let known = manifest.clone();
            match self.surfaces.upload_asset(
                document,
                job.target,
                job.guard.entity(),
                manifest,
                job.level,
                completion.loaded.page,
            ) {
                Ok(delivery) => {
                    if delivery.changed {
                        self.surfaces.asset_changed(job.target);
                    }
                    if delivery.ready {
                        self.load_stats.completed += 1;
                    } else {
                        self.load_stats.failed += 1;
                    }
                    if job.streaming.is_some() {
                        job.remaining.retain(|&page| {
                            !self
                                .surfaces
                                .asset_resident(job.target, job.guard.reference(), page)
                        });
                    }
                    if delivery.ready
                        && job.detail
                        && let Some(next_level) = job.remaining.pop_front()
                    {
                        // Previous input was consumed/dropped before the next page under the same lease.
                        job.level = next_level;
                        let priority = job
                            .streaming
                            .as_ref()
                            .and_then(|(view, _)| {
                                let model = document.scene().world_transform(job.guard.entity())?;
                                let camera = threex_core::visibility::BoundsView::new(
                                    &view.camera.map(f32::from_bits),
                                    view.size[0],
                                    view.size[1],
                                );
                                let node = known.hierarchy().and_then(|h| {
                                    h.nodes()
                                        .iter()
                                        .find(|n| n.children.contains(&(next_level as usize)))
                                });
                                Some(camera.as_ref().map_or(f64::INFINITY, |v| {
                                    v.assess(
                                        node.map_or(known.bounds(), |n| n.bounds),
                                        &model,
                                        node.map_or(known.page(next_level).unwrap().error, |n| {
                                            n.error
                                        }),
                                    )
                                    .error_pixels
                                }))
                            })
                            .unwrap_or(0.);
                        let task = Task {
                            priority,
                            cancelled: false,
                            ticket: completion.ticket,
                            path: job.path.clone(),
                            reference: job.guard.reference(),
                            level: next_level,
                            manifest: Some(Arc::new(known)),
                        };
                        if self.loader.submit(task).is_ok() {
                            self.loads.insert(completion.ticket, job);
                            self.load_stats.pending(self.loads.len());
                            return;
                        }
                        self.load_stats.failed += 1;
                    }
                }
                Err(threex_renderer::native::SurfaceFailure::Stale) => self.load_stats.stale += 1,
                Err(_) => self.load_stats.failed += 1,
            }
        } else {
            self.load_stats.failed += 1;
        }
        self.load_tickets.release(completion.ticket);
        self.load_stats.pending(self.loads.len());
    }

    fn begin_asset(&mut self, id: u32) -> WorkerOutcome {
        let document = self.owner.document();
        self.asset_guards.retain(|ticket, guard| {
            let keep =
                guard.entity() != id && document.accepts_asset_result(guard, guard.reference());
            if !keep {
                self.asset_jobs.release(*ticket);
            }
            keep
        });
        let guard = document.asset_job_guard(id);
        let reference = guard.as_ref().map(|g| g.reference());
        let ticket = guard.and_then(|guard| {
            let ticket = self.asset_jobs.reserve()?;
            self.asset_guards.insert(ticket, guard);
            Some(ticket)
        });
        WorkerOutcome::AssetJob {
            ticket,
            reference,
            state: self.state(),
        }
    }
    fn finish_asset(
        &mut self,
        ticket: threex_renderer::resource_handles::ResourceHandle,
        reference: threex_core::AssetRef,
    ) -> WorkerOutcome {
        let accepted = self.asset_guards.remove(&ticket).is_some_and(|guard| {
            self.owner
                .document()
                .accepts_asset_result(&guard, reference)
                && self.asset_jobs.publish(ticket, ()).is_ok()
        });
        self.asset_jobs.release(ticket);
        WorkerOutcome::AssetFinished {
            accepted,
            reference: accepted.then_some(reference),
            state: self.state(),
        }
    }
    fn state(&self) -> WorkerState {
        let d = self.owner.document();
        WorkerState {
            document_id: d.document_id().unwrap(),
            revision: d.revision(),
            objects: d.scene().len(),
            saved_revision: self.saved,
            dirty: self.saved != Some(d.revision()),
            discarded_journal_bytes: self.owner.discarded_bytes,
            successful_sync_groups: self.sync_groups,
        }
    }
    fn failure(&self, code: WorkerCode) -> WorkerFailure {
        WorkerFailure {
            code,
            current_revision: self.owner.document().revision(),
        }
    }
    fn storage_error(&self, error: StorageError) -> WorkerFailure {
        let code = match error {
            StorageError::Rejected(failure) => {
                let mut result = self.storage_error(StorageError::Edit(failure.error));
                result.current_revision = failure.revision;
                return result;
            }
            StorageError::Request(threex_core::RequestError::SessionClosed) => {
                WorkerCode::SessionClosed
            }
            StorageError::Request(threex_core::RequestError::SessionUnknown) => {
                WorkerCode::SessionUnknown
            }
            StorageError::Request(threex_core::RequestError::DocumentMismatch)
            | StorageError::IdentityMismatch => WorkerCode::DocumentMismatch,
            StorageError::Request(threex_core::RequestError::Expired) => WorkerCode::Expired,
            StorageError::Request(threex_core::RequestError::Mismatch) => {
                WorkerCode::RequestMismatch
            }
            StorageError::Request(threex_core::RequestError::InvalidSequence) => {
                WorkerCode::InvalidId
            }
            StorageError::Request(threex_core::RequestError::SequenceGap) => {
                WorkerCode::SequenceGap
            }
            StorageError::Request(threex_core::RequestError::SessionLimit) => {
                WorkerCode::SessionLimit
            }
            StorageError::UnsupportedRequestProtocol => WorkerCode::UnsupportedProtocol,
            StorageError::Request(threex_core::RequestError::Edit(e)) => {
                return self.storage_error(StorageError::Edit(e));
            }
            StorageError::Edit(DocumentError::RevisionConflict { .. }) => {
                WorkerCode::RevisionConflict
            }
            StorageError::Edit(DocumentError::InvalidCommand(_)) => WorkerCode::InvalidCommand,
            StorageError::Edit(DocumentError::CommandTooLarge) => WorkerCode::CommandTooLarge,
            StorageError::Edit(DocumentError::HistoryCapacity) => WorkerCode::HistoryCapacity,
            StorageError::Edit(DocumentError::NothingToUndo | DocumentError::NothingToRedo) => {
                WorkerCode::NoHistory
            }
            StorageError::JournalLimit => WorkerCode::JournalLimit,
            _ => WorkerCode::StorageFailure,
        };
        self.failure(code)
    }
    fn finish(&mut self, message: Message, result: ResultValue) {
        if !self
            .owner
            .document()
            .scene()
            .is_current(self.render_stamp.as_ref())
        {
            self.render_stamp = Some(self.owner.document().scene().stamp());
            self.surfaces.scene_changed();
        }
        self.highest = self.highest.max(message.request.id);
        if !matches!(
            message.request.action,
            WorkerAction::BeginPick { .. } | WorkerAction::PollPick { .. }
        ) {
            self.order.push_back(message.request.id);
            self.cache
                .insert(message.request.id, (message.request.action, result.clone()));
            while self.order.len() > self.config.result_capacity {
                self.cache.remove(&self.order.pop_front().unwrap());
            }
        }
        let _ = message.reply.send(WorkerReply {
            id: message.request.id,
            replayed: false,
            result,
        });
    }
    fn replay(&self, message: &Message) -> bool {
        let result = if let Some((action, result)) = self.cache.get(&message.request.id) {
            if action == &message.request.action {
                let _ = message.reply.send(WorkerReply {
                    id: message.request.id,
                    replayed: true,
                    result: result.clone(),
                });
                return true;
            }
            Some(Err(self.failure(WorkerCode::RequestMismatch)))
        } else if message.request.id <= self.highest {
            Some(Err(self.failure(WorkerCode::Expired)))
        } else {
            None
        };
        if let Some(result) = result {
            let _ = message.reply.send(WorkerReply {
                id: message.request.id,
                replayed: false,
                result,
            });
            return true;
        }
        false
    }
    fn run(&mut self, receiver: mpsc::Receiver<Envelope>) {
        loop {
            let first = match receiver.try_recv() {
                Ok(event) => event,
                Err(mpsc::TryRecvError::Disconnected) => break,
                Err(mpsc::TryRecvError::Empty) => {
                    if self.closed.load(Ordering::Acquire)
                        && self.loads.is_empty()
                        && self.mip_batches == 0
                    {
                        break;
                    }
                    match receiver.recv() {
                        Ok(event) => event,
                        Err(_) => break,
                    }
                }
            };
            let mut events = VecDeque::from([first]);
            let deadline = Instant::now() + self.config.batch_window;
            while events.len() < self.config.batch_size {
                match receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(e) => events.push_back(e),
                    Err(_) => break,
                }
            }
            while let Some(event) = events.pop_front() {
                match event {
                    Envelope::Wake => (),
                    Envelope::Asset(completion) => self.complete_load(completion),
                    Envelope::Texture(completion) => self.complete_mips(completion),
                    Envelope::Client(first) => {
                        let mut chunk = VecDeque::from([first]);
                        while matches!(events.front(), Some(Envelope::Client(_))) {
                            let Some(Envelope::Client(message)) = events.pop_front() else {
                                unreachable!()
                            };
                            chunk.push_back(message);
                        }
                        self.process_chunk(&mut chunk);
                    }
                }
            }
        }
    }
    fn process_chunk(&mut self, chunk: &mut VecDeque<Message>) {
        while let Some(message) = chunk.pop_front() {
            if self.replay(&message) {
                continue;
            }
            let proposal = match &message.request.action {
                WorkerAction::ReviewProposal {
                    session_id,
                    base_revision,
                    selection,
                    edits,
                    viewport,
                } => Some(self.review_proposal(
                    *session_id,
                    *base_revision,
                    selection,
                    edits,
                    viewport.as_ref(),
                )),
                WorkerAction::ApproveProposal {
                    session_id,
                    token,
                    viewport_required,
                } => Some(self.approve_proposal(*session_id, *token, *viewport_required)),
                _ => None,
            };
            if let Some(result) = proposal {
                self.finish(message, result);
                continue;
            }
            if matches!(message.request.action, WorkerAction::Commit { .. }) {
                self.group(message, chunk);
                continue;
            }
            if matches!(&message.request.action, WorkerAction::Protocol(r) if matches!(r.action, crate::ProtocolAction::Commit { .. }))
            {
                self.protocol_group(message, chunk);
                continue;
            }
            let result = match &message.request.action {
                WorkerAction::ViewCamera { target, camera } => {
                    self.update_pick_view(*target, Some(*camera));
                    Ok(WorkerOutcome::State(self.state()))
                }
                WorkerAction::BeginPick { target, ray } => {
                    self.begin_pick(*target, message.request.id, *ray)
                }
                WorkerAction::PollPick { target, token } => Ok(self.poll_pick(*target, *token)),
                WorkerAction::Render(request) => {
                    match request.op {
                        SurfaceOp::Draw { camera }
                        | SurfaceOp::DrawWithQuality {
                            camera,
                            quality: threex_renderer::native::InteractionQuality::Interactive,
                        } => self.update_pick_view(request.handle, Some(camera)),
                        SurfaceOp::Resize { .. } | SurfaceOp::Suspend => {
                            self.update_pick_view(request.handle, None)
                        }
                        _ => {}
                    }
                    if matches!(request.op, SurfaceOp::Detach)
                        && self
                            .picks
                            .get(&request.handle.id)
                            .is_some_and(|view| view.target == request.handle)
                    {
                        self.picks.remove(&request.handle.id);
                    }
                    Ok(WorkerOutcome::Rendered {
                        result: self.render(request),
                        state: self.state(),
                    })
                }
                WorkerAction::InspectSession { session_id } => Ok(WorkerOutcome::Session {
                    session_id: *session_id,
                    sequence: self.owner.document().session_sequence(*session_id),
                    status: self.owner.document().session_status(*session_id),
                    state: self.state(),
                }),
                WorkerAction::CollectAssetRevisions => {
                    let referenced = self
                        .surfaces
                        .retained_asset_revisions()
                        .map_err(|_| StorageError::AssetRevisionUnavailable);
                    referenced
                        .and_then(|mut referenced| {
                            referenced.extend(self.loads.values().map(|job| job.guard.reference()));
                            referenced
                                .extend(self.asset_guards.values().map(|guard| guard.reference()));
                            self.owner.collect_asset_revisions(referenced)
                        })
                        .map(|report| WorkerOutcome::CollectedAssets {
                            report,
                            state: self.state(),
                        })
                }
                WorkerAction::ActivateAssetRevision(request) => {
                    let generation = self.owner.document().request_generation();
                    let result = self.owner.request_asset_revision(request);
                    if self.owner.document().request_generation() != generation {
                        self.sync_groups += 1;
                    }
                    result.map(|receipt| WorkerOutcome::Protocol {
                        revision: receipt.revision,
                        replayed: receipt.replayed,
                        state: self.state(),
                    })
                }
                WorkerAction::Protocol(request) => {
                    let generation = self.owner.document().request_generation();
                    let result = self.owner.request(request);
                    if self.owner.document().request_generation() != generation {
                        self.sync_groups += 1;
                    }
                    result.map(|receipt| WorkerOutcome::Protocol {
                        revision: receipt.revision,
                        replayed: receipt.replayed,
                        state: self.state(),
                    })
                }
                WorkerAction::Undo { expected_revision } => {
                    self.owner.undo(*expected_revision).map(|revision| {
                        self.sync_groups += 1;
                        WorkerOutcome::Changed {
                            revision,
                            state: self.state(),
                        }
                    })
                }
                WorkerAction::Redo { expected_revision } => {
                    self.owner.redo(*expected_revision).map(|revision| {
                        self.sync_groups += 1;
                        WorkerOutcome::Changed {
                            revision,
                            state: self.state(),
                        }
                    })
                }
                WorkerAction::BeginAssetJob { id } => Ok(self.begin_asset(*id)),
                WorkerAction::FinishAssetJob { ticket, reference } => {
                    Ok(self.finish_asset(*ticket, *reference))
                }
                WorkerAction::Save => self.owner.save().map(|receipt| {
                    self.saved = Some(receipt.revision);
                    WorkerOutcome::Saved {
                        generation: receipt.generation,
                        state: self.state(),
                    }
                }),
                WorkerAction::InspectContentHash => Ok(WorkerOutcome::ContentHash {
                    hash: self.owner.document().content_hash(),
                    state: self.state(),
                }),
                WorkerAction::LoadAsset {
                    target,
                    entity,
                    path,
                    detail,
                } => Ok(self.load_asset(*target, *entity, path, *detail)),
                WorkerAction::StreamAssets {
                    target,
                    assets,
                    view,
                    budget,
                } => Ok(self.stream_assets(*target, assets, **view, *budget)),
                WorkerAction::InspectAssetLoads => Ok(WorkerOutcome::AssetLoads {
                    stats: self.load_stats.clone(),
                    state: self.state(),
                }),
                WorkerAction::Inspect => Ok(WorkerOutcome::State(self.state())),
                WorkerAction::ReadObject { id } => Ok(WorkerOutcome::Object {
                    id: *id,
                    object: self.owner.document().scene().object(*id),
                    state: self.state(),
                }),
                WorkerAction::Commit { .. }
                | WorkerAction::ReviewProposal { .. }
                | WorkerAction::ApproveProposal { .. } => unreachable!(),
            }
            .map_err(|e| self.storage_error(e));
            self.finish(message, result);
        }
    }
    fn protocol_group(&mut self, first: Message, chunk: &mut VecDeque<Message>) {
        let mut group = vec![first];
        let mut builder = match self.owner.document().request_group_builder() {
            Ok(builder) => builder,
            Err(error) => {
                let failure = self.storage_error(StorageError::Request(error));
                self.finish(group.pop().unwrap(), Err(failure));
                return;
            }
        };
        let WorkerAction::Protocol(request) = &group[0].request.action else {
            unreachable!()
        };
        if crate::protocol::push_protocol_candidate(&mut builder, request).is_err() {
            drop(builder);
            let generation = self.owner.document().request_generation();
            let result = self.owner.request(request);
            if self.owner.document().request_generation() != generation {
                self.sync_groups += 1;
            }
            let result = result
                .map(|receipt| WorkerOutcome::Protocol {
                    revision: receipt.revision,
                    replayed: receipt.replayed,
                    state: self.state(),
                })
                .map_err(|error| self.storage_error(error));
            self.finish(group.pop().unwrap(), result);
            return;
        }
        while let Some(next) = chunk.front() {
            let WorkerAction::Protocol(request) = &next.request.action else {
                break;
            };
            if !matches!(request.action, crate::ProtocolAction::Commit { .. })
                || group.len() >= 32
                || next.request.id <= group.last().unwrap().request.id
                || self.cache.contains_key(&next.request.id)
            {
                break;
            }
            if crate::protocol::push_protocol_candidate(&mut builder, request).is_err() {
                break;
            }
            group.push(chunk.pop_front().unwrap());
        }
        // Consume exactly the validated prefix; no final full-prefix preparation.
        let prepared = builder.finish();
        match self.owner.append_prepared_requests(prepared) {
            Ok(receipts) => {
                if receipts.iter().any(|r| !r.replayed) {
                    self.sync_groups += 1;
                }
                let state = self.state();
                for (message, receipt) in group.into_iter().zip(receipts) {
                    self.finish(
                        message,
                        Ok(WorkerOutcome::Protocol {
                            revision: receipt.revision,
                            replayed: receipt.replayed,
                            state: state.clone(),
                        }),
                    );
                }
            }
            Err(error) => {
                let failure = self.storage_error(error);
                for message in group {
                    self.finish(message, Err(failure.clone()));
                }
            }
        }
    }
    fn group(&mut self, first: Message, chunk: &mut VecDeque<Message>) {
        let base = self.owner.document().revision();
        let mut group = vec![first];
        let WorkerAction::Commit {
            expected_revision,
            commands,
        } = &group[0].request.action
        else {
            unreachable!()
        };
        let mut builder = match self
            .owner
            .document()
            .commit_group_builder(*expected_revision)
        {
            Ok(builder) => builder,
            Err(error) => {
                let failure = self.storage_error(StorageError::Edit(error));
                self.finish(group.pop().unwrap(), Err(failure));
                return;
            }
        };
        if let Err(error) = builder.push(*expected_revision, commands) {
            drop(builder);
            let failure = self.storage_error(StorageError::Edit(error));
            self.finish(group.pop().unwrap(), Err(failure));
            return;
        }
        while let Some(next) = chunk.front() {
            let WorkerAction::Commit {
                expected_revision,
                commands,
            } = &next.request.action
            else {
                break;
            };
            if next.request.id <= group.last().unwrap().request.id
                || self.cache.contains_key(&next.request.id)
            {
                break;
            }
            if builder.push(*expected_revision, commands).is_err() {
                break;
            }
            group.push(chunk.pop_front().unwrap());
        }
        let prepared = builder.finish();
        match self.owner.append_prepared_commits(prepared) {
            Ok(applied) => {
                if *applied.last().unwrap() != base {
                    self.sync_groups += 1
                }
                let state = self.state();
                for (m, revision) in group.into_iter().zip(applied) {
                    self.finish(
                        m,
                        Ok(WorkerOutcome::Changed {
                            revision,
                            state: state.clone(),
                        }),
                    );
                }
            }
            Err(e) => {
                let error = self.storage_error(e);
                for m in group {
                    self.finish(m, Err(error.clone()));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!(
                "threex-worker-{}-{}",
                std::process::id(),
                SERIAL.fetch_add(1, Ordering::Relaxed)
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
    fn command(id: u32) -> Vec<u8> {
        let mut b = vec![0; 64];
        b[..4].copy_from_slice(&1u32.to_le_bytes());
        b[4..8].copy_from_slice(&id.to_le_bytes());
        b
    }
    fn request(id: u64, action: WorkerAction) -> WorkerRequest {
        WorkerRequest { id, action }
    }
    fn commit(id: u64, expected: u64, entity: u32) -> WorkerRequest {
        request(
            id,
            WorkerAction::Commit {
                expected_revision: expected,
                commands: command(entity),
            },
        )
    }
    fn wait(rx: mpsc::Receiver<WorkerReply>) -> WorkerReply {
        rx.recv_timeout(Duration::from_secs(5)).unwrap()
    }
    fn send(c: &WorkerClient, r: WorkerRequest) -> WorkerReply {
        wait(c.try_submit(r).unwrap())
    }
    fn config() -> WorkerConfig {
        WorkerConfig {
            batch_window: Duration::from_millis(20),
            ..Default::default()
        }
    }
    #[test]
    fn window_clients_group_revisions_replay_and_save_barriers() {
        let t = Temp::new();
        let worker = JournalWorker::start(DocumentStore::new(&t.0), config()).unwrap();
        let a = worker.client();
        let b = worker.client();
        assert_eq!(worker.initial_state.revision, 0);
        let mut replies = Vec::new();
        for i in 0..8 {
            replies.push(a.try_submit(commit(i + 1, i, (i + 1) as u32)).unwrap());
        }
        for (i, rx) in replies.into_iter().enumerate() {
            let reply = wait(rx);
            let WorkerOutcome::Changed { revision, state } = reply.result.unwrap() else {
                panic!()
            };
            assert_eq!(revision, i as u64 + 1);
            assert_eq!(state.revision, 8);
            assert_eq!(state.successful_sync_groups, 1);
            assert!(state.dirty);
        }
        let repeat = send(&b, commit(1, 0, 1));
        assert!(repeat.replayed);
        assert!(matches!(
            repeat.result,
            Ok(WorkerOutcome::Changed { revision: 1, .. })
        ));
        let wrong = send(&b, commit(1, 0, 99));
        assert_eq!(wrong.result.unwrap_err().code, WorkerCode::RequestMismatch);
        assert_eq!(
            send(&a, commit(9, 0, 9)).result.unwrap_err().code,
            WorkerCode::RevisionConflict
        );
        let WorkerOutcome::Saved { state, .. } =
            send(&a, request(10, WorkerAction::Save)).result.unwrap()
        else {
            panic!()
        };
        assert!(!state.dirty);
        assert_eq!(state.saved_revision, Some(8));
        send(&a, commit(11, 8, 9)).result.unwrap();
        let WorkerOutcome::Changed { state, .. } = send(
            &b,
            request(
                12,
                WorkerAction::Undo {
                    expected_revision: 9,
                },
            ),
        )
        .result
        .unwrap() else {
            panic!()
        };
        assert_eq!(state.objects, 8);
        assert!(state.dirty);
        send(
            &b,
            request(
                13,
                WorkerAction::Redo {
                    expected_revision: 10,
                },
            ),
        )
        .result
        .unwrap();
        let WorkerOutcome::Object { object, .. } =
            send(&a, request(14, WorkerAction::ReadObject { id: 9 }))
                .result
                .unwrap()
        else {
            panic!()
        };
        assert!(object.is_some());
        worker.shutdown().unwrap();
        assert_eq!(
            a.try_submit(request(15, WorkerAction::Inspect))
                .unwrap_err()
                .code,
            WorkerCode::Stopped
        );
        let loaded = DocumentStore::new(&t.0).load().unwrap();
        assert_eq!(loaded.document.revision(), 11);
        assert_eq!(loaded.document.scene().len(), 9);
    }
    #[test]
    fn queue_backpressure_returns_request_and_limits_before_enqueuing() {
        let (sender, receiver) = mpsc::sync_channel(1);
        let c = WorkerClient {
            sender: Arc::new(Mutex::new(Some(sender))),
            closed: Arc::new(AtomicBool::new(false)),
        };
        let first = c.try_submit(commit(1, 0, 1)).unwrap();
        let rejected = c.try_submit(commit(2, 1, 2)).unwrap_err();
        assert_eq!(rejected.code, WorkerCode::QueueFull);
        assert_eq!(rejected.request, commit(2, 1, 2));
        assert_eq!(
            c.try_submit(request(0, WorkerAction::Inspect))
                .unwrap_err()
                .code,
            WorkerCode::InvalidId
        );
        assert_eq!(
            c.try_submit(request(
                3,
                WorkerAction::Commit {
                    expected_revision: 0,
                    commands: vec![0; MAX_COMMAND + 1]
                }
            ))
            .unwrap_err()
            .code,
            WorkerCode::CommandTooLarge
        );
        drop(receiver);
        assert_eq!(
            c.try_submit(rejected.request).unwrap_err().code,
            WorkerCode::Stopped
        );
        assert!(first.recv().is_err());
    }
    #[test]
    fn pending_duplicates_and_noops_do_not_add_transactions() {
        let t = Temp::new();
        let worker = JournalWorker::start(DocumentStore::new(&t.0), config()).unwrap();
        let c = worker.client();
        let a = c.try_submit(commit(1, 0, 1)).unwrap();
        let duplicate = c.try_submit(commit(1, 0, 1)).unwrap();
        let b = c
            .try_submit(request(
                2,
                WorkerAction::Commit {
                    expected_revision: 1,
                    commands: vec![],
                },
            ))
            .unwrap();
        let d = c.try_submit(commit(3, 1, 2)).unwrap();
        assert!(wait(a).result.is_ok());
        assert!(wait(duplicate).replayed);
        assert!(matches!(
            wait(b).result,
            Ok(WorkerOutcome::Changed { revision: 1, .. })
        ));
        assert!(wait(d).result.is_ok());
        worker.shutdown().unwrap();
        let loaded = DocumentStore::new(&t.0).load().unwrap();
        assert_eq!(loaded.document.revision(), 2);
        assert_eq!(loaded.journal_transactions, 2);
    }
    #[test]
    fn expired_request_is_rejected_and_shutdown_drains_accepted_work() {
        let t = Temp::new();
        let cfg = WorkerConfig {
            result_capacity: 2,
            ..config()
        };
        let worker = JournalWorker::start(DocumentStore::new(&t.0), cfg).unwrap();
        let c = worker.client();
        for id in 1..=3 {
            send(&c, request(id, WorkerAction::Inspect)).result.unwrap();
        }
        assert_eq!(
            send(&c, commit(1, 0, 1)).result.unwrap_err().code,
            WorkerCode::Expired
        );
        let one = c.try_submit(commit(4, 0, 1)).unwrap();
        let two = c.try_submit(commit(5, 1, 2)).unwrap();
        drop(one);
        worker.shutdown().unwrap();
        assert!(wait(two).result.is_ok());
        assert_eq!(
            DocumentStore::new(&t.0).load().unwrap().document.revision(),
            2
        );
    }
    #[test]
    fn invalid_request_does_not_poison_following_valid_edit() {
        let t = Temp::new();
        let worker = JournalWorker::start(DocumentStore::new(&t.0), config()).unwrap();
        let c = worker.client();
        let a = c.try_submit(commit(1, 0, 1)).unwrap();
        let invalid = c.try_submit(commit(2, 1, 1)).unwrap();
        let b = c.try_submit(commit(3, 1, 2)).unwrap();
        assert!(wait(a).result.is_ok());
        assert_eq!(
            wait(invalid).result.unwrap_err().code,
            WorkerCode::InvalidCommand
        );
        assert!(wait(b).result.is_ok());
        worker.shutdown().unwrap();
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
    fn startup_lock_io_failures_and_recovery_are_reported_without_reexecution() {
        let t = Temp::new();
        let existing = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
        assert!(matches!(
            JournalWorker::start(DocumentStore::new(&t.0), config()),
            Err(WorkerStartError::Storage(StorageError::Busy))
        ));
        drop(existing);
        let worker = JournalWorker::start(DocumentStore::new(&t.0), config()).unwrap();
        let c = worker.client();
        let path = t.0.join("autosave.txj");
        let anchor = fs::read(&path).unwrap();
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        let failed = send(&c, commit(1, 0, 1));
        assert_eq!(failed.result.unwrap_err().code, WorkerCode::StorageFailure);
        fs::remove_dir(&path).unwrap();
        fs::write(&path, &anchor).unwrap();
        assert!(send(&c, commit(1, 0, 1)).replayed);
        send(&c, commit(2, 0, 1)).result.unwrap();
        worker.shutdown().unwrap();
        let mut log = fs::read(&path).unwrap();
        log.extend(b"broken tail");
        fs::write(&path, log).unwrap();
        let restored = JournalWorker::start(DocumentStore::new(&t.0), config()).unwrap();
        assert_eq!(restored.initial_state.revision, 1);
        assert!(restored.initial_state.discarded_journal_bytes > 0);
        restored.shutdown().unwrap();
    }
    #[test]
    fn configuration_and_default_localization_are_complete() {
        let t = Temp::new();
        assert!(matches!(
            JournalWorker::start(
                DocumentStore::new(&t.0),
                WorkerConfig {
                    queue_capacity: 0,
                    ..config()
                }
            ),
            Err(WorkerStartError::InvalidConfig)
        ));
        for code in [
            WorkerCode::QueueFull,
            WorkerCode::Stopped,
            WorkerCode::InvalidId,
            WorkerCode::CommandTooLarge,
            WorkerCode::RequestMismatch,
            WorkerCode::Expired,
            WorkerCode::RevisionConflict,
            WorkerCode::InvalidCommand,
            WorkerCode::HistoryCapacity,
            WorkerCode::NoHistory,
            WorkerCode::JournalLimit,
            WorkerCode::StorageFailure,
            WorkerCode::DocumentMismatch,
            WorkerCode::SequenceGap,
            WorkerCode::SessionLimit,
            WorkerCode::SessionClosed,
            WorkerCode::SessionUnknown,
            WorkerCode::UnsupportedProtocol,
        ] {
            for locale in ["en", "ja", "zh-CN"] {
                assert!(!code.message(locale).is_empty())
            }
            assert_eq!(code.message("unknown"), code.message("en"));
        }
    }
    #[test]
    fn protocol_worker_batches_commits_and_replays_without_sync_after_restart() {
        let t = Temp::new();
        let worker = JournalWorker::start(DocumentStore::new(&t.0), config()).unwrap();
        let session = crate::new_session_id().unwrap();
        let requests = (0..8)
            .map(|i| crate::ProtocolRequest {
                protocol_version: 1,
                document_id: worker.initial_state.document_id,
                session_id: session,
                sequence: i + 1,
                action: crate::ProtocolAction::Commit {
                    expected_revision: i,
                    commands: command(i as u32 + 1),
                },
            })
            .collect::<Vec<_>>();
        let client = worker.client();
        let replies = requests
            .iter()
            .enumerate()
            .map(|(i, r)| {
                client
                    .try_submit(request(i as u64 + 1, WorkerAction::Protocol(r.clone())))
                    .unwrap()
            })
            .collect::<Vec<_>>();
        for (i, reply) in replies.into_iter().enumerate() {
            let WorkerOutcome::Protocol {
                revision,
                replayed,
                state,
            } = wait(reply).result.unwrap()
            else {
                panic!()
            };
            assert_eq!(revision, i as u64 + 1);
            assert!(!replayed);
            assert_eq!(state.successful_sync_groups, 1);
            assert_eq!(state.revision, 8);
        }
        let replay = send(
            &client,
            request(9, WorkerAction::Protocol(requests[0].clone())),
        );
        let WorkerOutcome::Protocol {
            replayed, state, ..
        } = replay.result.unwrap()
        else {
            panic!()
        };
        assert!(replayed);
        assert_eq!(state.successful_sync_groups, 1);
        let undo = crate::ProtocolRequest {
            sequence: 9,
            action: crate::ProtocolAction::Undo {
                expected_revision: 8,
            },
            ..requests[0].clone()
        };
        let outcome = send(&client, request(10, WorkerAction::Protocol(undo.clone())));
        let WorkerOutcome::Protocol {
            revision, state, ..
        } = outcome.result.unwrap()
        else {
            panic!()
        };
        assert_eq!(revision, 9);
        assert_eq!(state.objects, 7);
        assert_eq!(state.successful_sync_groups, 2);
        send(&client, request(11, WorkerAction::Save))
            .result
            .unwrap();
        worker.shutdown().unwrap();
        let worker = JournalWorker::start(DocumentStore::new(&t.0), config()).unwrap();
        let client = worker.client();
        let replies = requests
            .iter()
            .chain(std::iter::once(&undo))
            .enumerate()
            .map(|(i, r)| {
                client
                    .try_submit(request(i as u64 + 1, WorkerAction::Protocol(r.clone())))
                    .unwrap()
            })
            .collect::<Vec<_>>();
        for reply in replies {
            let WorkerOutcome::Protocol {
                replayed, state, ..
            } = wait(reply).result.unwrap()
            else {
                panic!()
            };
            assert!(replayed);
            assert_eq!(state.successful_sync_groups, 0);
            assert_eq!(state.objects, 7);
            assert_eq!(state.revision, 9);
        }
        worker.shutdown().unwrap();
    }
    #[test]
    fn protocol_invalid_neighbor_preserves_valid_prefix_and_consumes_durable_error_sequence() {
        let t = Temp::new();
        let worker = JournalWorker::start(DocumentStore::new(&t.0), config()).unwrap();
        let session = crate::new_session_id().unwrap();
        let first = crate::ProtocolRequest {
            protocol_version: 1,
            document_id: worker.initial_state.document_id,
            session_id: session,
            sequence: 1,
            action: crate::ProtocolAction::Commit {
                expected_revision: 0,
                commands: command(1),
            },
        };
        let wrong = crate::ProtocolRequest {
            sequence: 2,
            action: crate::ProtocolAction::Commit {
                expected_revision: 0,
                commands: command(2),
            },
            ..first.clone()
        };
        let good = crate::ProtocolRequest {
            sequence: 3,
            action: crate::ProtocolAction::Commit {
                expected_revision: 1,
                commands: command(2),
            },
            ..wrong.clone()
        };
        let client = worker.client();
        let replies = [first, wrong, good]
            .into_iter()
            .enumerate()
            .map(|(i, r)| {
                client
                    .try_submit(request(i as u64 + 1, WorkerAction::Protocol(r)))
                    .unwrap()
            })
            .collect::<Vec<_>>();
        let mut replies = replies.into_iter();
        assert!(matches!(
            wait(replies.next().unwrap()).result,
            Ok(WorkerOutcome::Protocol { revision: 1, .. })
        ));
        assert_eq!(
            wait(replies.next().unwrap()).result.unwrap_err().code,
            WorkerCode::RevisionConflict
        );
        let WorkerOutcome::Protocol {
            revision, state, ..
        } = wait(replies.next().unwrap()).result.unwrap()
        else {
            panic!()
        };
        assert_eq!(revision, 2);
        assert_eq!(state.successful_sync_groups, 3);
        worker.shutdown().unwrap();
        let d = DocumentStore::new(&t.0).load().unwrap().document;
        assert_eq!(d.session_sequence(session), Some(3));
        assert_eq!(d.scene().len(), 2);
    }
    #[test]
    fn incremental_worker_prefix_handles_in_batch_retries_then_restart_replay() {
        let t = Temp::new();
        let worker = JournalWorker::start(
            DocumentStore::new(&t.0),
            WorkerConfig {
                batch_window: Duration::from_millis(50),
                ..Default::default()
            },
        )
        .unwrap();
        let session = crate::new_session_id().unwrap();
        let requests = (0..16)
            .map(|i| crate::ProtocolRequest {
                protocol_version: 1,
                document_id: worker.initial_state.document_id,
                session_id: session,
                sequence: i + 1,
                action: crate::ProtocolAction::Commit {
                    expected_revision: i,
                    commands: command(i as u32 + 1),
                },
            })
            .collect::<Vec<_>>();
        let client = worker.client();
        let replies = requests
            .iter()
            .flat_map(|r| [r, r])
            .enumerate()
            .map(|(i, r)| {
                client
                    .try_submit(request(i as u64 + 1, WorkerAction::Protocol(r.clone())))
                    .unwrap()
            })
            .collect::<Vec<_>>();
        for (i, reply) in replies.into_iter().enumerate() {
            let WorkerOutcome::Protocol {
                revision,
                replayed,
                state,
            } = wait(reply).result.unwrap()
            else {
                panic!()
            };
            assert_eq!(revision, i as u64 / 2 + 1);
            assert_eq!(replayed, i % 2 == 1);
            assert_eq!(state.successful_sync_groups, 1);
            assert_eq!(state.objects, 16);
        }
        worker.shutdown().unwrap();
        let worker = JournalWorker::start(DocumentStore::new(&t.0), config()).unwrap();
        let client = worker.client();
        let replies = requests
            .iter()
            .enumerate()
            .map(|(i, r)| {
                client
                    .try_submit(request(i as u64 + 1, WorkerAction::Protocol(r.clone())))
                    .unwrap()
            })
            .collect::<Vec<_>>();
        for reply in replies {
            let WorkerOutcome::Protocol {
                replayed, state, ..
            } = wait(reply).result.unwrap()
            else {
                panic!()
            };
            assert!(replayed);
            assert_eq!(state.successful_sync_groups, 0);
            assert_eq!(state.objects, 16);
        }
        worker.shutdown().unwrap();
    }
    #[test]
    fn bare_prefix_keeps_noops_cache_and_invalid_candidate_boundaries() {
        let t = Temp::new();
        let worker = JournalWorker::start(DocumentStore::new(&t.0), config()).unwrap();
        let client = worker.client();
        let first = commit(1, 0, 1);
        let noop = request(
            2,
            WorkerAction::Commit {
                expected_revision: 1,
                commands: vec![],
            },
        );
        let invalid = commit(3, 0, 2);
        let corrected = commit(4, 1, 2);
        let replies = [
            first.clone(),
            noop.clone(),
            first.clone(),
            invalid,
            corrected,
        ]
        .into_iter()
        .map(|r| client.try_submit(r).unwrap())
        .collect::<Vec<_>>();
        let mut replies = replies.into_iter();
        let WorkerOutcome::Changed { revision, state } =
            wait(replies.next().unwrap()).result.unwrap()
        else {
            panic!()
        };
        assert_eq!(revision, 1);
        assert_eq!(state.successful_sync_groups, 1);
        let WorkerOutcome::Changed { revision, .. } = wait(replies.next().unwrap()).result.unwrap()
        else {
            panic!()
        };
        assert_eq!(revision, 1);
        assert!(wait(replies.next().unwrap()).replayed);
        assert_eq!(
            wait(replies.next().unwrap()).result.unwrap_err().code,
            WorkerCode::RevisionConflict
        );
        let WorkerOutcome::Changed { revision, state } =
            wait(replies.next().unwrap()).result.unwrap()
        else {
            panic!()
        };
        assert_eq!(revision, 2);
        assert_eq!(state.successful_sync_groups, 2);
        assert!(send(&client, noop).replayed);
        assert_eq!(
            send(&client, commit(1, 0, 7)).result.unwrap_err().code,
            WorkerCode::RequestMismatch
        );
        worker.shutdown().unwrap();
        let d = DocumentStore::new(&t.0).load().unwrap().document;
        assert_eq!(d.revision(), 2);
        assert_eq!(d.scene().len(), 2);
        let worker = JournalWorker::start(DocumentStore::new(&t.0), config()).unwrap();
        // Bare transport cache is live-session only: stale expected revision prevents reapplying this old edit.
        assert_eq!(
            send(&worker.client(), first).result.unwrap_err().code,
            WorkerCode::RevisionConflict
        );
        worker.shutdown().unwrap();
    }
    #[test]
    fn explicit_content_hash_query_observes_queue_order_and_is_read_only() {
        let t = Temp::new();
        let worker = JournalWorker::start(DocumentStore::new(&t.0), config()).unwrap();
        let client = worker.client();
        let hash = |reply: WorkerReply| {
            let WorkerOutcome::ContentHash { hash, state } = reply.result.unwrap() else {
                panic!()
            };
            (hash, state)
        };
        let (empty, before) = hash(send(&client, request(1, WorkerAction::InspectContentHash)));
        let a = client.try_submit(commit(2, 0, 1)).unwrap();
        let b = client
            .try_submit(request(3, WorkerAction::InspectContentHash))
            .unwrap();
        let c = client
            .try_submit(request(
                4,
                WorkerAction::Undo {
                    expected_revision: 1,
                },
            ))
            .unwrap();
        let d = client
            .try_submit(request(5, WorkerAction::InspectContentHash))
            .unwrap();
        wait(a).result.unwrap();
        let (edited, state) = hash(wait(b));
        assert_ne!(edited, empty);
        assert_eq!(state.revision, 1);
        wait(c).result.unwrap();
        let (undone, state) = hash(wait(d));
        assert_eq!(undone, empty);
        assert_eq!(state.revision, 2);
        assert_eq!(before.successful_sync_groups, 0);
        assert_eq!(state.successful_sync_groups, 2);
        worker.shutdown().unwrap();
        let worker = JournalWorker::start(DocumentStore::new(&t.0), config()).unwrap();
        let (restored, state) = hash(send(
            &worker.client(),
            request(1, WorkerAction::InspectContentHash),
        ));
        assert_eq!(restored, empty);
        assert_eq!(state.revision, 2);
        worker.shutdown().unwrap();
    }
}
