//! Read-only comparison of retained checkpoint generations.
use super::{DocumentStore, StorageError};
use serde::Serialize;
use serde_json::{Value, json};
use std::{cmp::Ordering, collections::BTreeMap};
use threex_core::{AssetRef, GeometryKind, Object};

// Counts cover the whole scene. Only this many object details cross the IPC boundary.
pub const MAX_OBJECT_DETAILS: usize = 64;

#[derive(Clone, Debug, Default, Serialize)]
pub struct Counts {
    pub added: usize,
    pub modified: usize,
    pub removed: usize,
}

impl Counts {
    fn count(&mut self, before: bool, after: bool) -> &'static str {
        if !before {
            self.added += 1;
            "added"
        } else if !after {
            self.removed += 1;
            "removed"
        } else {
            self.modified += 1;
            "modified"
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct AttributeChange {
    pub before: Value,
    pub after: Value,
}

#[derive(Clone, Debug, Serialize)]
pub struct ObjectDelta {
    pub id: u32,
    pub kind: &'static str,
    pub attributes: BTreeMap<&'static str, AttributeChange>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SavedChanges {
    pub document_id: Option<String>,
    // Decimal strings preserve u64 precision for JavaScript consumers.
    pub from_generation: String,
    pub to_generation: String,
    pub from_revision: String,
    pub to_revision: String,
    pub objects: Counts,
    pub materials: Counts,
    pub meshes: Counts,
    pub details: Vec<ObjectDelta>,
    pub omitted_objects: usize,
}

fn asset(reference: AssetRef) -> Value {
    let hash = reference
        .hash()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    json!({"id":reference.id().to_string(), "revision":reference.revision().to_string(), "hash":hash})
}

fn attributes(object: Object) -> BTreeMap<&'static str, Value> {
    let geometry = match object.geometry {
        GeometryKind::Box => "box",
        GeometryKind::Plane => "plane",
        GeometryKind::Sphere => "sphere",
    };
    let mut fields = BTreeMap::from([
        ("position", json!(object.position)),
        ("rotation", json!(object.rotation)),
        ("scale", json!(object.scale)),
        ("color", json!(object.color)),
        ("visible", json!(object.visible)),
        ("parent", json!(object.parent)),
        ("mesh", json!(object.mesh)),
        ("geometry", json!(geometry)),
        ("segments", json!(object.segments)),
    ]);
    if let Some(reference) = object.asset {
        fields.insert("asset", asset(reference));
    }
    fields
}

// Texture commands address materials and UV meshes by slot. Compare the actual data,
// including equal-length edits, but keep geometry and mip payloads out of the report.
fn slot_counts<T: PartialEq>(before: &[T], after: &[T]) -> Counts {
    Counts {
        added: after.len().saturating_sub(before.len()),
        removed: before.len().saturating_sub(after.len()),
        modified: before.iter().zip(after).filter(|(a, b)| a != b).count(),
    }
}

impl SavedChanges {
    fn record(&mut self, id: u32, before: Option<Object>, after: Option<Object>) {
        if before == after {
            return;
        }
        let kind = self.objects.count(before.is_some(), after.is_some());
        if self.details.len() >= MAX_OBJECT_DETAILS {
            self.omitted_objects += 1;
            return;
        }
        let mut old = before.map(attributes).unwrap_or_default();
        let mut changes = BTreeMap::new();
        for (name, value) in after.map(attributes).unwrap_or_default() {
            let prior = old.remove(name);
            if prior.as_ref() != Some(&value) {
                changes.insert(
                    name,
                    AttributeChange {
                        before: prior.unwrap_or(Value::Null),
                        after: value,
                    },
                );
            }
        }
        for (name, value) in old {
            changes.insert(
                name,
                AttributeChange {
                    before: value,
                    after: Value::Null,
                },
            );
        }
        self.details.push(ObjectDelta {
            id,
            kind,
            attributes: changes,
        });
    }
}

impl DocumentStore {
    /// Compare exactly these saved generations, even when newer journal edits exist.
    pub fn compare_generations(&self, from: u64, to: u64) -> Result<SavedChanges, StorageError> {
        let before = self.read(from)?;
        let after = self.read(to)?;
        if before.document_id() != after.document_id() {
            return Err(StorageError::IdentityMismatch);
        }
        let mut changes = SavedChanges {
            document_id: before.document_id().map(|id| id.to_string()),
            from_generation: from.to_string(),
            to_generation: to.to_string(),
            from_revision: before.revision().to_string(),
            to_revision: after.revision().to_string(),
            objects: Counts::default(),
            materials: slot_counts(&before.textures().materials, &after.textures().materials),
            meshes: slot_counts(&before.textures().meshes, &after.textures().meshes),
            details: Vec::new(),
            omitted_objects: 0,
        };
        // Scene::objects yields stable ID order. Merge directly without two extra snapshots.
        let mut left = before.scene().objects().peekable();
        let mut right = after.scene().objects().peekable();
        while left.peek().is_some() || right.peek().is_some() {
            let order = match (left.peek(), right.peek()) {
                (Some((a, _)), Some((b, _))) => a.cmp(b),
                (Some(_), None) => Ordering::Less,
                _ => Ordering::Greater,
            };
            match order {
                Ordering::Less => {
                    let (id, object) = left.next().unwrap();
                    changes.record(id, Some(object), None);
                }
                Ordering::Greater => {
                    let (id, object) = right.next().unwrap();
                    changes.record(id, None, Some(object));
                }
                Ordering::Equal => {
                    let (id, old) = left.next().unwrap();
                    changes.record(id, Some(old), Some(right.next().unwrap().1));
                }
            }
        }
        Ok(changes)
    }

    /// No fallback to another generation on corruption. Retry discovery once if a
    /// concurrent save pruned a generation between directory enumeration and open.
    pub fn latest_saved_changes(&self) -> Result<Option<SavedChanges>, StorageError> {
        let latest = || {
            let generations = self.generations()?;
            let [.., from, to] = generations.as_slice() else {
                return Ok(None);
            };
            self.compare_generations(*from, *to).map(Some)
        };
        match latest() {
            Err(StorageError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => latest(),
            result => result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AutosaveDocument, tests::Temp};
    use threex_core::{AssetId, asset_command, object_update_command};

    fn cmd(op: u32, id: u32) -> [u8; 64] {
        let mut data = [0; 64];
        data[..4].copy_from_slice(&op.to_le_bytes());
        data[4..8].copy_from_slice(&id.to_le_bytes());
        data
    }

    #[test]
    fn exact_generations_ignore_journal_only_changes_and_undo_restores_content() {
        let dir = Temp::new();
        let store = DocumentStore::new(&dir.0);
        let mut owner = AutosaveDocument::open(DocumentStore::new(&dir.0)).unwrap();
        let asset_id = AssetId::from_bytes([7; 16]).unwrap();
        let reference = |revision, hash| AssetRef::new(asset_id, revision, [hash; 32]);
        owner
            .commit(
                0,
                &[cmd(1, 12), cmd(1, 3), asset_command(3, reference(1, 1))].concat(),
            )
            .unwrap();
        let first = owner.save().unwrap().generation;
        assert!(store.latest_saved_changes().unwrap().is_none());
        let moved = Object {
            position: [1., 2., 3.],
            ..owner.document().scene().object(3).unwrap()
        };
        owner
            .commit(
                1,
                &[
                    cmd(3, 12),
                    cmd(1, 5),
                    object_update_command(3, moved),
                    asset_command(3, reference(2, 4)),
                ]
                .concat(),
            )
            .unwrap();
        let second = owner.save().unwrap().generation;
        owner.undo(2).unwrap();
        let journal = std::fs::read(dir.0.join("autosave.txj")).unwrap();
        let diff = store.latest_saved_changes().unwrap().unwrap();
        assert_eq!(
            (
                diff.objects.added,
                diff.objects.modified,
                diff.objects.removed
            ),
            (1, 1, 1)
        );
        assert_eq!(
            diff.details.iter().map(|d| d.id).collect::<Vec<_>>(),
            [3, 5, 12]
        );
        let attributes = &diff.details[0].attributes;
        assert_eq!(attributes.len(), 2);
        assert_eq!(attributes["position"].after, json!([1., 2., 3.]));
        assert_eq!(attributes["asset"].before["revision"], "1");
        assert_eq!(attributes["asset"].after["revision"], "2");
        assert_eq!(attributes["asset"].after["hash"], "04".repeat(32));
        assert_eq!(std::fs::read(dir.0.join("autosave.txj")).unwrap(), journal);
        assert_eq!(owner.document().revision(), 3);
        let third = owner.save().unwrap().generation;
        let inverse = store.compare_generations(second, third).unwrap();
        assert_eq!(
            inverse.details[0].attributes["asset"].after["revision"],
            "1"
        );
        assert!(store.compare_generations(first, third).is_err()); // old generation pruned
        owner.save().unwrap();
        assert!(
            store
                .latest_saved_changes()
                .unwrap()
                .unwrap()
                .details
                .is_empty()
        );
    }

    #[test]
    fn details_are_bounded_and_corrupt_generation_is_reported() {
        let dir = Temp::new();
        let store = DocumentStore::new(&dir.0);
        let mut owner = AutosaveDocument::open(DocumentStore::new(&dir.0)).unwrap();
        owner.save().unwrap();
        let ids = 1..=(MAX_OBJECT_DETAILS as u32 + 7);
        let commands: Vec<_> = ids.rev().flat_map(|id| cmd(1, id)).collect();
        owner.commit(0, &commands).unwrap();
        let last = owner.save().unwrap();
        let diff = store.latest_saved_changes().unwrap().unwrap();
        assert_eq!(diff.objects.added, MAX_OBJECT_DETAILS + 7);
        assert_eq!(diff.details.len(), MAX_OBJECT_DETAILS);
        assert_eq!(diff.details[0].id, 1);
        assert_eq!(diff.omitted_objects, 7);
        std::fs::write(store.path(last.generation), b"truncated").unwrap();
        assert!(matches!(
            store.latest_saved_changes(),
            Err(StorageError::Format(_))
        ));
    }
}
