use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use threex_storage::edit_proposal::{MAX_PROPOSAL_TARGETS, ObjectChange, ObjectEdit};
use threex_storage::saved_changes::AttributeChange;
use threex_storage::{ProtocolAction, WorkerCode, WorkerFailure, WorkerState};
#[derive(Clone, Copy, Debug, Default, Deserialize)]
pub enum Locale {
    #[default]
    #[serde(rename = "en")]
    En,
    #[serde(rename = "ja")]
    Ja,
    #[serde(rename = "zh-CN")]
    ZhCn,
}
impl Locale {
    pub fn key(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Ja => "ja",
            Self::ZhCn => "zh-CN",
        }
    }
    pub(crate) fn hint(value: &serde_json::Value) -> Self {
        match value.get("locale").and_then(|v| v.as_str()) {
            Some("ja") => Self::Ja,
            Some("zh-CN") => Self::ZhCn,
            _ => Self::En,
        }
    }
}
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum IpcRequest {
    ProposalSelection {
        document_id: String,
        #[serde(default)]
        locale: Locale,
    },
    ReviewProposal {
        document_id: String,
        base_revision: String,
        #[serde(default, deserialize_with = "proposal_items")]
        selection: Vec<u32>,
        pick_token: Option<String>,
        #[serde(deserialize_with = "proposal_items")]
        edits: Vec<ObjectEdit>,
        #[serde(default)]
        locale: Locale,
    },
    ApproveProposal {
        document_id: String,
        token: String,
        #[serde(default)]
        locale: Locale,
    },
    SavedChanges {
        document_id: String,
        #[serde(default)]
        locale: Locale,
    },
    ClearPick {
        document_id: String,
        #[serde(default)]
        locale: Locale,
    },
    ListAssetBatches {
        document_id: String,
        #[serde(default)]
        locale: Locale,
    },
    AssetBatch {
        document_id: String,
        job: String,
        action: BatchAction,
        #[serde(default)]
        locale: Locale,
    },
    Pick {
        document_id: String,
        origin: [f32; 3],
        direction: [f32; 3],
        #[serde(default)]
        locale: Locale,
    },
    PollPick {
        document_id: String,
        token: String,
        #[serde(default)]
        locale: Locale,
    },
    Draw {
        document_id: String,
        camera: [f32; 16],
        #[serde(default)]
        locale: Locale,
    },
    Hello {
        #[serde(default)]
        locale: Locale,
    },
    Inspect {
        document_id: String,
        #[serde(default)]
        locale: Locale,
    },
    ContentHash {
        document_id: String,
        #[serde(default)]
        locale: Locale,
    },
    Session {
        document_id: String,
        #[serde(default)]
        locale: Locale,
    },
    Save {
        document_id: String,
        #[serde(default)]
        locale: Locale,
    },
    Edit {
        document_id: String,
        session_id: String,
        sequence: String,
        action: EditAction,
        #[serde(default)]
        locale: Locale,
    },
}
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatchAction {
    Inspect,
    Pause,
    Resume,
    Release,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum EditAction {
    Commit {
        expected_revision: String,
        #[serde(deserialize_with = "command_bytes")]
        commands: Vec<u8>,
    },
    Undo {
        expected_revision: String,
    },
    Redo {
        expected_revision: String,
    },
    EndSession {
        expected_revision: String,
    },
}
fn command_bytes<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
    bounded_items::<_, _, { 256 * 1024 }>(d)
}

fn proposal_items<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Vec<T>, D::Error> {
    bounded_items::<_, _, MAX_PROPOSAL_TARGETS>(d)
}

fn bounded_items<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>, const MAX: usize>(
    d: D,
) -> Result<Vec<T>, D::Error> {
    struct Items<T, const MAX: usize>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>, const MAX: usize> serde::de::Visitor<'de> for Items<T, MAX> {
        type Value = Vec<T>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            write!(f, "an array with at most {MAX} items")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> Result<Self::Value, A::Error> {
            if seq.size_hint().is_some_and(|n| n > MAX) {
                return Err(serde::de::Error::custom("array limit"));
            }
            let mut items = Vec::with_capacity(seq.size_hint().unwrap_or(0));
            while let Some(value) = seq.next_element()? {
                if items.len() == MAX {
                    return Err(serde::de::Error::custom("array limit"));
                }
                items.push(value);
            }
            Ok(items)
        }
    }
    d.deserialize_seq(Items::<T, MAX>(std::marker::PhantomData))
}
pub(crate) fn number(value: &str) -> Option<u64> {
    if value.len() > 20 || value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n = value.parse::<u64>().ok()?;
    (n.to_string() == value).then_some(n)
}
impl EditAction {
    pub(crate) fn protocol(self, locale: Locale) -> Result<ProtocolAction, ErrorDto> {
        let parse = |s: &str| number(s).ok_or_else(|| ErrorDto::host("invalid_request", locale));
        Ok(match self {
            Self::Commit {
                expected_revision,
                commands,
            } => ProtocolAction::Commit {
                expected_revision: parse(&expected_revision)?,
                commands,
            },
            Self::Undo { expected_revision } => ProtocolAction::Undo {
                expected_revision: parse(&expected_revision)?,
            },
            Self::Redo { expected_revision } => ProtocolAction::Redo {
                expected_revision: parse(&expected_revision)?,
            },
            Self::EndSession { expected_revision } => ProtocolAction::EndSession {
                expected_revision: parse(&expected_revision)?,
            },
        })
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RetryAdvice {
    SameRequest,
    Resynchronize,
    NewRequest,
    None,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ErrorDto {
    pub code: String,
    pub message: String,
    pub observed_revision: Option<String>,
    pub retry: RetryAdvice,
}
impl ErrorDto {
    pub(crate) fn host(code: &str, locale: Locale) -> Self {
        let (en, ja, zh) = match code {
            "proposal_selection_changed" => (
                "Select an object again in the viewport and preview the proposal.",
                "ビューポートで対象を選び直し、提案を確認してください。",
                "请在视口中重新选择对象并预览提案。",
            ),
            "saved_changes_unavailable" => (
                "Could not read the saved generations",
                "保存世代を読み込めませんでした",
                "无法读取保存的版本",
            ),
            "surface_stale" => (
                "Surface is detached or replaced",
                "描画面は切断または再接続されています",
                "绘图表面已断开或更换",
            ),
            "surface_capacity" => (
                "Surface limit reached",
                "描画面の上限に達しました",
                "绘图表面达到上限",
            ),
            "surface_size" => (
                "Unsupported surface size",
                "描画面のサイズに対応していません",
                "不支持的绘图表面尺寸",
            ),
            "surface_unavailable" => (
                "Surface is unavailable",
                "描画面を利用できません",
                "绘图表面不可用",
            ),
            "panel_unavailable" => (
                "Panel is unavailable",
                "パネルを利用できません",
                "面板不可用",
            ),
            "device_lost" => (
                "GPU device lost; reconnect the surface",
                "GPU接続が失われました。描画面を再接続してください",
                "GPU设备已丢失，请重新连接绘图表面",
            ),
            "gpu_out_of_memory" => (
                "GPU memory exhausted; reconnect the surface",
                "GPUメモリが不足しています。描画面を再接続してください",
                "GPU内存不足，请重新连接绘图表面",
            ),
            "asset_selection_unavailable" => (
                "Select an asset first",
                "アセットを選択してください",
                "请先选择资产",
            ),
            "asset_selection_changed" => (
                "The selected asset changed",
                "選択中のアセットが変わりました",
                "所选资产已更改",
            ),
            "output_unavailable" => (
                "The output folder is unavailable",
                "出力先のフォルダを利用できません",
                "输出文件夹不可用",
            ),
            "forbidden" => (
                "Access denied",
                "アクセスが許可されていません",
                "访问被拒绝",
            ),
            "session_forbidden" => (
                "Session is not assigned to this window",
                "このウインドウに割り当てられたsessionではありません",
                "会话未分配给此窗口",
            ),
            "document_mismatch" => ("Wrong document", "文書IDが一致しません", "文档 ID 不匹配"),
            "stopped" => (
                "Document host has stopped",
                "文書ホストは停止しています",
                "文档服务已停止",
            ),
            "queue_full" => (
                "Too many pending requests",
                "処理待ちの要求が上限に達しました",
                "待处理请求已满",
            ),
            _ => ("Invalid request", "無効な要求です", "无效请求"),
        };
        Self {
            code: code.into(),
            message: match locale {
                Locale::En => en,
                Locale::Ja => ja,
                Locale::ZhCn => zh,
            }
            .into(),
            observed_revision: None,
            retry: if code == "queue_full" {
                RetryAdvice::SameRequest
            } else {
                RetryAdvice::None
            },
        }
    }
    pub(crate) fn worker(failure: WorkerFailure, locale: Locale) -> Self {
        use WorkerCode::*;
        let code = match failure.code {
            QueueFull => "queue_full",
            Stopped => "stopped",
            InvalidId => "invalid_id",
            CommandTooLarge => "command_too_large",
            RequestMismatch => "request_mismatch",
            Expired => "expired",
            RevisionConflict => "revision_conflict",
            InvalidCommand => "invalid_command",
            HistoryCapacity => "history_capacity",
            NoHistory => "no_history",
            JournalLimit => "journal_limit",
            StorageFailure => "storage_failure",
            DocumentMismatch => "document_mismatch",
            SequenceGap => "sequence_gap",
            SessionLimit => "session_limit",
            SessionClosed => "session_closed",
            SessionUnknown => "session_unknown",
            UnsupportedProtocol => "unsupported_protocol",
            ProposalUnavailable => "proposal_unavailable",
            ProposalOutsideSelection => "proposal_outside_selection",
            ProposalEmpty => "proposal_empty",
            ProposalSelectionChanged => "proposal_selection_changed",
        };
        Self {
            code: code.into(),
            message: failure.code.message(locale.key()).into(),
            observed_revision: Some(failure.current_revision.to_string()),
            retry: match failure.code {
                QueueFull | StorageFailure => RetryAdvice::SameRequest,
                RevisionConflict
                | InvalidCommand
                | HistoryCapacity
                | NoHistory
                | ProposalUnavailable
                | ProposalOutsideSelection
                | ProposalEmpty
                | ProposalSelectionChanged => RetryAdvice::NewRequest,
                Expired | SequenceGap | RequestMismatch | JournalLimit | SessionClosed
                | SessionUnknown => RetryAdvice::Resynchronize,
                _ => RetryAdvice::None,
            },
        }
    }
}
#[derive(Debug, Clone, Serialize)]
pub struct StateDto {
    pub document_id: String,
    pub revision: String,
    pub objects: usize,
    pub saved_revision: Option<String>,
    pub dirty: bool,
    pub discarded_journal_bytes: String,
    pub successful_sync_groups: String,
}
impl From<WorkerState> for StateDto {
    fn from(s: WorkerState) -> Self {
        Self {
            document_id: s.document_id.to_string(),
            revision: s.revision.to_string(),
            objects: s.objects,
            saved_revision: s.saved_revision.map(|v| v.to_string()),
            dirty: s.dirty,
            discarded_journal_bytes: s.discarded_journal_bytes.to_string(),
            successful_sync_groups: s.successful_sync_groups.to_string(),
        }
    }
}
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum IpcReply {
    ProposalSelection {
        linked: bool,
        selection: Option<ProposalSelectionDto>,
    },
    ProposalReviewed {
        token: String,
        revision: String,
        changes: Vec<ProposalChangeDto>,
    },
    SavedChanges {
        changes: Option<Box<threex_storage::saved_changes::SavedChanges>>,
    },
    AssetBatches {
        jobs: Vec<super::AssetBatchStatus>,
        selection: Option<String>,
    },
    AssetBatch {
        job: super::AssetBatchStatus,
    },
    PickCleared,
    Picking {
        token: String,
        status: &'static str,
        hit: Option<PickHitDto>,
        unresolved_distance: Option<f64>,
        state: StateDto,
    },

    Frame {
        status: &'static str,
        state: StateDto,
    },
    Hello {
        state: StateDto,
        session_id: Option<String>,
    },
    State {
        state: StateDto,
    },
    Edited {
        revision: String,
        replayed: bool,
        state: StateDto,
    },
    Saved {
        generation: String,
        state: StateDto,
    },
    Session {
        sequence: Option<String>,
        status: Option<&'static str>,
        state: StateDto,
    },
    ContentHash {
        hash: String,
        version: u32,
        state: StateDto,
    },
}

#[derive(Debug, Clone, Serialize)]
pub struct ProposalSelectionDto {
    pub entity: u32,
    pub token: String,
    pub revision: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProposalChangeDto {
    pub id: u32,
    pub attributes: BTreeMap<&'static str, AttributeChange>,
}

impl From<ObjectChange> for ProposalChangeDto {
    fn from(change: ObjectChange) -> Self {
        let mut attributes = BTreeMap::new();
        fn add<T: PartialEq + Serialize>(
            attributes: &mut BTreeMap<&'static str, AttributeChange>,
            name: &'static str,
            before: T,
            after: T,
        ) {
            if before != after {
                attributes.insert(
                    name,
                    AttributeChange {
                        before: serde_json::json!(before),
                        after: serde_json::json!(after),
                    },
                );
            }
        }
        let (before, after) = (change.before, change.after);
        add(&mut attributes, "position", before.position, after.position);
        add(&mut attributes, "rotation", before.rotation, after.rotation);
        add(&mut attributes, "scale", before.scale, after.scale);
        add(&mut attributes, "color", before.color, after.color);
        add(&mut attributes, "visible", before.visible, after.visible);
        Self {
            id: change.target,
            attributes,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PickHitDto {
    pub entity: u32,
    pub page: u32,
    pub triangle: usize,
    pub distance: f64,
}
