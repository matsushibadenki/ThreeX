//! Local review of bounded edits before submitting them to the durable protocol.
use crate::{
    ProtocolAction, ProtocolRequest, REQUEST_PROTOCOL_VERSION, WorkerAction, WorkerRequest,
};
use std::collections::BTreeSet;
use std::sync::{Arc, Weak};
use threex_core::{Document, DocumentError, DocumentId, Object, SessionId, object_update_command};
use threex_renderer::native::SurfaceHandle;

pub const MAX_PROPOSAL_TARGETS: usize = 256;

/// A host-owned selection remains current while the viewport holds its lease.
#[derive(Clone, Debug)]
pub struct ViewportSelectionGuard {
    lease: Weak<()>,
    pub(crate) surface: SurfaceHandle,
}

impl ViewportSelectionGuard {
    pub fn new(lease: &Arc<()>, surface: SurfaceHandle) -> Self {
        Self {
            lease: Arc::downgrade(lease),
            surface,
        }
    }

    pub(crate) fn is_current(&self) -> bool {
        self.lease.strong_count() != 0
    }
}

impl PartialEq for ViewportSelectionGuard {
    fn eq(&self, other: &Self) -> bool {
        self.surface == other.surface && self.lease.ptr_eq(&other.lease)
    }
}

impl Eq for ViewportSelectionGuard {}

#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObjectEdit {
    pub target: u32,
    pub position: Option<[f32; 3]>,
    pub rotation: Option<[f32; 3]>,
    pub scale: Option<[f32; 3]>,
    pub color: Option<[f32; 3]>,
    pub visible: Option<bool>,
}

/// Float bits keep worker request replay comparisons exact.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProposalInput {
    target: u32,
    position: Option<[u32; 3]>,
    rotation: Option<[u32; 3]>,
    scale: Option<[u32; 3]>,
    color: Option<[u32; 3]>,
    visible: Option<bool>,
}

impl From<ObjectEdit> for ProposalInput {
    fn from(edit: ObjectEdit) -> Self {
        Self {
            target: edit.target,
            position: edit.position.map(|value| value.map(f32::to_bits)),
            rotation: edit.rotation.map(|value| value.map(f32::to_bits)),
            scale: edit.scale.map(|value| value.map(f32::to_bits)),
            color: edit.color.map(|value| value.map(f32::to_bits)),
            visible: edit.visible,
        }
    }
}

impl From<ProposalInput> for ObjectEdit {
    fn from(edit: ProposalInput) -> Self {
        Self {
            target: edit.target,
            position: edit.position.map(|value| value.map(f32::from_bits)),
            rotation: edit.rotation.map(|value| value.map(f32::from_bits)),
            scale: edit.scale.map(|value| value.map(f32::from_bits)),
            color: edit.color.map(|value| value.map(f32::from_bits)),
            visible: edit.visible,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct EditProposal {
    pub document_id: DocumentId,
    pub base_revision: u64,
    pub edits: Vec<ObjectEdit>,
}

#[derive(Debug, PartialEq)]
pub enum ProposalError {
    WrongDocument,
    Empty,
    Limit,
    DuplicateTarget(u32),
    OutsideSelection(u32),
    UnknownTarget(u32),
    Edit(DocumentError),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ObjectChange {
    pub target: u32,
    pub before: Object,
    pub after: Object,
}

#[derive(Debug)]
pub struct ReviewedProposal {
    document_id: DocumentId,
    base_revision: u64,
    changes: Vec<ObjectChange>,
    commands: Vec<u8>,
}

impl EditProposal {
    /// Validate against Rust-owned state. This leaves the scene, history and journal untouched.
    pub fn review(
        self,
        document: &Document,
        selection: &BTreeSet<u32>,
    ) -> Result<ReviewedProposal, ProposalError> {
        if document.document_id() != Some(self.document_id) {
            return Err(ProposalError::WrongDocument);
        }
        if self.base_revision != document.revision() {
            return Err(ProposalError::Edit(DocumentError::RevisionConflict {
                current: document.revision(),
            }));
        }
        if self.edits.is_empty() {
            return Err(ProposalError::Empty);
        }
        if self.edits.len() > MAX_PROPOSAL_TARGETS || selection.len() > MAX_PROPOSAL_TARGETS {
            return Err(ProposalError::Limit);
        }
        for &id in selection {
            if document.scene().object(id).is_none() {
                return Err(ProposalError::UnknownTarget(id));
            }
        }
        let mut targets = BTreeSet::new();
        let mut changes = Vec::with_capacity(self.edits.len());
        let mut commands = Vec::with_capacity(self.edits.len() * 64);
        for edit in self.edits {
            let target = edit.target;
            if !selection.contains(&target) {
                return Err(ProposalError::OutsideSelection(target));
            }
            if !targets.insert(target) {
                return Err(ProposalError::DuplicateTarget(target));
            }
            let before = document
                .scene()
                .object(target)
                .ok_or(ProposalError::UnknownTarget(target))?;
            let after = Object {
                position: edit.position.unwrap_or(before.position),
                rotation: edit.rotation.unwrap_or(before.rotation),
                scale: edit.scale.unwrap_or(before.scale),
                color: edit.color.unwrap_or(before.color),
                visible: edit.visible.unwrap_or(before.visible),
                ..before
            };
            // Validate even commands that compare equal, using the existing scene decoder.
            commands.extend(object_update_command(target, after));
            if before != after {
                changes.push(ObjectChange {
                    target,
                    before,
                    after,
                });
            }
        }
        let prepared = document
            .prepare_commit(self.base_revision, &commands)
            .map_err(ProposalError::Edit)?;
        if prepared.revision() == self.base_revision {
            return Err(ProposalError::Empty);
        }
        Ok(ReviewedProposal {
            document_id: self.document_id,
            base_revision: self.base_revision,
            changes,
            commands,
        })
    }
}

impl ReviewedProposal {
    pub fn base_revision(&self) -> u64 {
        self.base_revision
    }

    pub fn changes(&self) -> &[ObjectChange] {
        &self.changes
    }

    /// Approve exactly the reviewed bytes. Retain the envelope for retries, including after restart.
    /// The worker rechecks the revision when processing new requests.
    pub fn approve(self, session_id: SessionId, sequence: u64) -> ProtocolRequest {
        ProtocolRequest {
            protocol_version: REQUEST_PROTOCOL_VERSION,
            document_id: self.document_id,
            session_id,
            sequence,
            action: ProtocolAction::Commit {
                expected_revision: self.base_revision,
                commands: self.commands,
            },
        }
    }
}

/// Submit the same approved envelope through the existing worker queue on each retry.
pub fn worker_request(id: u64, approved: ProtocolRequest) -> WorkerRequest {
    WorkerRequest {
        id,
        action: WorkerAction::Protocol(approved),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AutosaveDocument, DocumentStore, new_session_id};
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn scoped_review_commit_replay_and_undo() {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "threex-proposal-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(path.clone());
        let store = || DocumentStore::new(&path);
        let mut autosave = AutosaveDocument::open(store()).unwrap();
        let mut commands = Vec::new();
        for id in [1, 2] {
            let mut record = object_update_command(id, Object::default());
            record[..4].copy_from_slice(&1u32.to_le_bytes());
            commands.extend(record);
        }
        let revision = autosave.commit(0, &commands).unwrap();
        let other = autosave.document().scene().object(2).unwrap();
        let proposal = EditProposal {
            document_id: autosave.document().document_id().unwrap(),
            base_revision: revision,
            edits: vec![ObjectEdit {
                target: 1,
                position: Some([3., 1., 2.]),
                ..Default::default()
            }],
        };
        let selection = BTreeSet::from([1]);
        assert!(matches!(
            proposal
                .clone()
                .review(autosave.document(), &BTreeSet::from([2])),
            Err(ProposalError::OutsideSelection(1))
        ));
        let reviewed = proposal
            .clone()
            .review(autosave.document(), &selection)
            .unwrap();
        assert_eq!(reviewed.changes()[0].before.position, [0.; 3]);
        assert_eq!(reviewed.changes()[0].after.position, [3., 1., 2.]);
        assert_eq!(autosave.document().revision(), revision);
        let approved = reviewed.approve(new_session_id().unwrap(), 1);
        let stale = proposal
            .clone()
            .review(autosave.document(), &selection)
            .unwrap()
            .approve(new_session_id().unwrap(), 1);
        let receipt = autosave.request(&approved).unwrap();
        assert!(!receipt.replayed);
        assert!(autosave.request(&stale).is_err());
        assert!(matches!(
            proposal.review(autosave.document(), &selection),
            Err(ProposalError::Edit(DocumentError::RevisionConflict { .. }))
        ));
        assert_eq!(autosave.document().scene().object(2), Some(other));

        drop(autosave);
        let mut autosave = AutosaveDocument::open(store()).unwrap();
        assert!(autosave.request(&approved).unwrap().replayed);
        assert_eq!(autosave.document().revision(), receipt.revision);
        assert_eq!(
            autosave.document().scene().object(1).unwrap().position,
            [3., 1., 2.]
        );
        let undone = autosave.undo(receipt.revision).unwrap();
        assert_eq!(
            autosave.document().scene().object(1).unwrap().position,
            [0.; 3]
        );
        autosave.redo(undone).unwrap();
        assert_eq!(
            autosave.document().scene().object(1).unwrap().position,
            [3., 1., 2.]
        );
        assert_eq!(autosave.document().scene().object(2), Some(other));
    }
}
