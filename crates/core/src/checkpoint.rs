//! Portable checkpoint codec, independent of OS and GPU. Limits before allocation.
use crate::{
    Document, Scene,
    document::{Edit, record},
};
#[derive(Debug, PartialEq, Eq)]
pub enum CheckpointError {
    Corrupt,
    UnsupportedVersion(u32),
    TooLarge,
    InvalidScene(String),
}
const MAGIC: &[u8; 8] = b"THREEXD\0";
const VERSION: u32 = 9;
pub const MAX_CHECKPOINT_BYTES: usize = 128 * 1024 * 1024;
const MAX_HISTORY: usize = 8 * 1024 * 1024;
const MAX_COMMAND: usize = 256 * 1024;
const MAX_OBJECTS: usize = 500_000;
fn checksum(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb88320u32 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}
impl Document {
    /// Version 9 supports individual texture edits in history. Older checkpoints remain readable.
    /// No GPU indices, renderer stamps or OS handles are persisted.
    pub fn checkpoint(&self) -> Result<Vec<u8>, CheckpointError> {
        if self.scene.len() > MAX_OBJECTS
            || self.history_bytes > MAX_HISTORY
            || self.command_limit > MAX_COMMAND
            || self.history_limit > MAX_HISTORY
        {
            return Err(CheckpointError::TooLarge);
        }
        let mut b = Vec::new();
        b.extend(MAGIC);
        let command_version = self
            .undo
            .iter()
            .chain(&self.redo)
            .flat_map(|edit| [&edit.forward, &edit.inverse])
            .chain(self.ledger.receipts.iter().map(|receipt| &receipt.commands))
            .map(|command| {
                if command.starts_with(TEXTURE_DELTA) {
                    9u32
                } else if command.starts_with(TEXTURE_COMMAND) {
                    8
                } else {
                    7
                }
            })
            .max()
            .unwrap_or(7);
        let version = command_version.max(if self.textures.materials.is_empty() {
            7
        } else {
            8
        });
        b.extend(version.to_le_bytes());
        for v in [
            self.revision(),
            self.history_limit as u64,
            self.command_limit as u64,
            self.scene.len() as u64,
            self.undo.len() as u64,
            self.redo.len() as u64,
        ] {
            b.extend(v.to_le_bytes());
        }
        for (id, o) in self.scene.objects() {
            b.extend(record(2, id, o));
        }
        for e in self.undo.iter().chain(&self.redo) {
            b.extend((e.forward.len() as u64).to_le_bytes());
            b.extend((e.inverse.len() as u64).to_le_bytes());
            b.extend(&e.forward);
            b.extend(&e.inverse);
        }
        b.extend(self.id.map_or([0; 16], |id| id.bytes()));
        b.extend((self.ledger.sessions.len() as u64).to_le_bytes());
        for (session, highest) in &self.ledger.sessions {
            b.extend(session.bytes());
            b.extend(highest.to_le_bytes());
            b.push(u8::from(self.ledger.closed.contains(session)));
        }
        b.extend((self.ledger.receipts.len() as u64).to_le_bytes());
        for r in &self.ledger.receipts {
            b.extend(r.session.bytes());
            for value in [r.sequence, r.expected, r.revision, r.commands.len() as u64] {
                b.extend(value.to_le_bytes())
            }
            b.push(r.kind);
            let error = match &r.failure {
                None => Vec::new(),
                Some(e) => crate::encode_request_error(e).ok_or(CheckpointError::TooLarge)?,
            };
            b.extend((error.len() as u32).to_le_bytes());
            b.extend(error);
            b.extend(&r.commands);
        }
        let assets: Vec<_> = self
            .scene
            .objects()
            .filter_map(|(id, o)| o.asset.map(|a| (id, a)))
            .collect();
        // Omit the extension for an asset-free document, retaining legacy payload layout.
        if version >= 8 || !assets.is_empty() {
            b.extend((assets.len() as u64).to_le_bytes());
            for (id, asset) in assets {
                b.extend(crate::asset_command(id, Some(asset)));
            }
        }
        if version >= 8 {
            encode_textures(&self.textures, &mut b);
        }
        if b.len() + 4 > MAX_CHECKPOINT_BYTES {
            return Err(CheckpointError::TooLarge);
        }
        b.extend(checksum(&b).to_le_bytes());
        Ok(b)
    }
    /// Restores into a fresh Scene identity. Invalid files never modify a live Document.
    pub fn from_checkpoint(bytes: &[u8]) -> Result<Self, CheckpointError> {
        if bytes.len() > MAX_CHECKPOINT_BYTES {
            return Err(CheckpointError::TooLarge);
        }
        if bytes.len() < 64 || &bytes[..8] != MAGIC {
            return Err(CheckpointError::Corrupt);
        }
        let version = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
        if !(1..=VERSION).contains(&version) {
            return Err(CheckpointError::UnsupportedVersion(version));
        }
        let end = bytes.len() - 4;
        if checksum(&bytes[..end]) != u32::from_le_bytes(bytes[end..].try_into().unwrap()) {
            return Err(CheckpointError::Corrupt);
        }
        let mut r = Reader {
            bytes: &bytes[12..end],
            at: 0,
        };
        let revision = r.u64()?;
        if revision == u64::MAX {
            return Err(CheckpointError::Corrupt);
        }
        let history_limit = r.size(MAX_HISTORY)?;
        let command_limit = r.size(MAX_COMMAND)?;
        let count = r.size(MAX_OBJECTS)?;
        let undo_count = r.size(MAX_HISTORY / 64)?;
        let redo_count = r.size(MAX_HISTORY / 64)?;
        let records = r.take(count.checked_mul(64).ok_or(CheckpointError::TooLarge)?)?;
        let mut initial = Vec::with_capacity(count * 128);
        let mut last = 0;
        for c in records.as_chunks::<64>().0 {
            let id = u32::from_le_bytes(c[4..8].try_into().unwrap());
            if id <= last
                || c[..4] != 2u32.to_le_bytes()
                || (version < 6
                    && u32::from_le_bytes(c[56..60].try_into().unwrap())
                        & (if version < 5 { !3 } else { !15 })
                        != 0)
            {
                return Err(CheckpointError::Corrupt);
            }
            last = id;
            initial.extend(record(1, id, crate::Object::default()));
            initial.extend(c);
        }
        let mut document = Document::new(history_limit, command_limit);
        document
            .scene
            .apply(&initial)
            .map_err(CheckpointError::InvalidScene)?;
        document.scene.revision = revision;
        for i in 0..undo_count + redo_count {
            let f = r.size(command_limit)?;
            let inv = r.size(history_limit)?;
            if f == 0 || !f.is_multiple_of(64) || !inv.is_multiple_of(64) {
                return Err(CheckpointError::Corrupt);
            }
            let size = f.checked_add(inv).ok_or(CheckpointError::TooLarge)?;
            document.history_bytes = document
                .history_bytes
                .checked_add(size)
                .ok_or(CheckpointError::TooLarge)?;
            if document.history_bytes > history_limit {
                return Err(CheckpointError::TooLarge);
            }
            let edit = Edit {
                forward: r.take(f)?.to_vec(),
                inverse: r.take(inv)?.to_vec(),
            };
            if version < 6
                && [&edit.forward, &edit.inverse].iter().any(|commands| {
                    commands.as_chunks::<64>().0.iter().any(|c| {
                        c[..4] == 2u32.to_le_bytes()
                            && u32::from_le_bytes(c[56..60].try_into().unwrap())
                                & if version < 5 { !3 } else { !15 }
                                != 0
                    })
                })
            {
                return Err(CheckpointError::Corrupt);
            }
            if version < 7
                && [&edit.forward, &edit.inverse]
                    .iter()
                    .any(|b| crate::assets::has_commands(b))
            {
                return Err(CheckpointError::Corrupt);
            }
            if i < undo_count {
                document.undo.push(edit)
            } else {
                document.redo.push(edit)
            }
        }
        if version >= 2 {
            document.id = crate::DocumentId::from_bytes(r.take(16)?.try_into().unwrap());
            let sessions = r.size(if version == 2 {
                64
            } else {
                crate::MAX_SESSION_RECORDS
            })?;
            for _ in 0..sessions {
                let id = crate::SessionId::from_bytes(r.take(16)?.try_into().unwrap())
                    .ok_or(CheckpointError::Corrupt)?;
                let high = r.u64()?;
                if version >= 3 {
                    match r.take(1)?[0] {
                        0 => {}
                        1 => {
                            document.ledger.closed.insert(id);
                        }
                        _ => return Err(CheckpointError::Corrupt),
                    }
                }
                if high == 0 || document.ledger.sessions.insert(id, high).is_some() {
                    return Err(CheckpointError::Corrupt);
                }
            }
            if sessions - document.ledger.closed.len() > 64 {
                return Err(CheckpointError::Corrupt);
            }
            let receipts = r.size(64)?;
            let mut keys = std::collections::BTreeSet::new();
            for _ in 0..receipts {
                let session = crate::SessionId::from_bytes(r.take(16)?.try_into().unwrap())
                    .ok_or(CheckpointError::Corrupt)?;
                let sequence = r.u64()?;
                let expected = r.u64()?;
                let revision = r.u64()?;
                let count = r.size(MAX_COMMAND)?;
                let kind = r.take(1)?[0];
                let failure = if version >= 4 {
                    let count = u32::from_le_bytes(r.take(4)?.try_into().unwrap()) as usize;
                    if count > 1025 {
                        return Err(CheckpointError::TooLarge);
                    }
                    if count == 0 {
                        None
                    } else {
                        Some(Box::new(
                            crate::decode_request_error(r.take(count)?)
                                .ok_or(CheckpointError::Corrupt)?,
                        ))
                    }
                } else {
                    None
                };
                if sequence == 0
                    || !keys.insert((session, sequence))
                    || document
                        .ledger
                        .sessions
                        .get(&session)
                        .is_none_or(|&high| sequence > high)
                    || revision > document.revision()
                    || (failure.is_none()
                        && expected != revision
                        && expected.checked_add(1) != Some(revision))
                    || failure.as_deref().is_some_and(|e| match e {
                        crate::DocumentError::RevisionConflict { current } => {
                            *current != revision || expected == revision
                        }
                        _ => expected != revision,
                    })
                    || !(1..=if version >= 3 { 4 } else { 3 }).contains(&kind)
                    || (kind == 4
                        && failure.is_none()
                        && (expected != revision
                            || !document.ledger.closed.contains(&session)
                            || document.ledger.sessions[&session] != sequence))
                    || (document.ledger.closed.contains(&session)
                        && document.ledger.sessions[&session] == sequence
                        && (kind != 4 || failure.is_some()))
                    || (kind != 1 && count != 0)
                    || (failure.is_none() && !count.is_multiple_of(64))
                {
                    return Err(CheckpointError::Corrupt);
                }
                document.ledger.bytes += count;
                if document.ledger.bytes > MAX_HISTORY {
                    return Err(CheckpointError::TooLarge);
                }
                let commands = r.take(count)?.to_vec();
                if version < 7 && failure.is_none() && crate::assets::has_commands(&commands) {
                    return Err(CheckpointError::Corrupt);
                }
                document.ledger.receipts.push_back(crate::request::Receipt {
                    session,
                    sequence,
                    kind,
                    expected,
                    revision,
                    commands,
                    failure,
                });
            }
            if sessions > 0 && document.id.is_none() {
                return Err(CheckpointError::Corrupt);
            }
        }
        if version >= 7 && r.at < r.bytes.len() {
            let count = r.size(MAX_OBJECTS)?;
            if count == 0 && version < 8 {
                return Err(CheckpointError::Corrupt);
            }
            let records = r.take(count.checked_mul(64).ok_or(CheckpointError::TooLarge)?)?;
            let mut last = 0;
            for c in records.as_chunks::<64>().0 {
                let id = u32::from_le_bytes(c[4..8].try_into().unwrap());
                if c[..4] != 4u32.to_le_bytes() || id <= last {
                    return Err(CheckpointError::Corrupt);
                }
                last = id;
            }
            document
                .scene
                .apply(records)
                .map_err(CheckpointError::InvalidScene)?;
            document.scene.revision = revision;
            initial.extend(records);
        }
        if version >= 8 {
            let textures = decode_textures(&mut r)?;
            textures.validate().map_err(|_| CheckpointError::Corrupt)?;
            document.textures = std::sync::Arc::new(textures);
        }
        if r.at != r.bytes.len() {
            return Err(CheckpointError::Corrupt);
        }
        // Validate both stacks against real Scene semantics before accepting history.
        let current = document.snapshot().objects;
        let mut textures = document.textures.clone();
        let mut check = Scene::default();
        check
            .apply(&initial)
            .map_err(CheckpointError::InvalidScene)?;
        for e in document.undo.iter().rev() {
            apply_history_command(version, &mut check, &mut textures, &e.inverse)?;
        }
        for e in &document.undo {
            apply_history_command(version, &mut check, &mut textures, &e.forward)?;
        }
        if check
            .objects()
            .collect::<std::collections::BTreeMap<_, _>>()
            != current
            || textures != document.textures
        {
            return Err(CheckpointError::Corrupt);
        }
        for e in document.redo.iter().rev() {
            apply_history_command(version, &mut check, &mut textures, &e.forward)?;
        }
        for e in &document.redo {
            apply_history_command(version, &mut check, &mut textures, &e.inverse)?;
        }
        if check
            .objects()
            .collect::<std::collections::BTreeMap<_, _>>()
            != current
            || textures != document.textures
        {
            return Err(CheckpointError::Corrupt);
        }
        Ok(document)
    }
}
const TEXTURE_COMMAND: &[u8; 8] = b"TXMIP1\0\0";

pub(crate) fn is_texture_command(bytes: &[u8]) -> bool {
    bytes.starts_with(TEXTURE_COMMAND) || bytes.starts_with(TEXTURE_DELTA)
}

const TEXTURE_DELTA: &[u8; 8] = b"TXMIP2\0\0";

pub(crate) fn resolve_texture_edit(
    command: &[u8],
    current: &crate::texture_mips::TextureScene,
    inverse: bool,
) -> Result<(crate::texture_mips::TextureScene, Vec<u8>), CheckpointError> {
    if !command.starts_with(TEXTURE_DELTA) {
        let next = decode_texture_command(command)?;
        return Ok((
            next,
            if inverse {
                encode_texture_command(current)
            } else {
                Vec::new()
            },
        ));
    }
    use crate::texture_mips::TextureEdit::*;
    if !command.len().is_multiple_of(64) {
        return Err(CheckpointError::Corrupt);
    }
    let mut r = Reader {
        bytes: command,
        at: TEXTURE_DELTA.len(),
    };
    let op = r.take(1)?[0];
    let index = r.size(4096)?;
    let mut payload = decode_textures(&mut r)?;
    let edit = match (op, payload.materials.len(), payload.meshes.len()) {
        (1, 1, 0) => InsertMaterial(index, payload.materials.pop().unwrap()),
        (2, 1, 0) => ReplaceMaterial(index, payload.materials.pop().unwrap()),
        (3, 0, 0) => RemoveMaterial(index),
        (4, 0, 1) => InsertMesh(index, payload.meshes.pop().unwrap()),
        (5, 0, 1) => ReplaceMesh(index, payload.meshes.pop().unwrap()),
        (6, 0, 0) => RemoveMesh(index),
        _ => return Err(CheckpointError::Corrupt),
    };
    validate_texture_padding(&r)?;
    let mut next = current.clone();
    let undo = edit
        .apply(&mut next)
        .map_err(|_| CheckpointError::Corrupt)?;
    Ok((next, if inverse { undo.command() } else { Vec::new() }))
}

pub(crate) fn encode_texture_delta(edit: &crate::texture_mips::TextureEdit) -> Vec<u8> {
    use crate::texture_mips::{TextureEdit::*, TextureScene};
    let mut payload = TextureScene::default();
    let (op, index) = match edit {
        InsertMaterial(i, m) | ReplaceMaterial(i, m) => {
            payload.materials.push(m.clone());
            (
                if matches!(edit, InsertMaterial(..)) {
                    1
                } else {
                    2
                },
                *i,
            )
        }
        RemoveMaterial(i) => (3, *i),
        InsertMesh(i, mesh) | ReplaceMesh(i, mesh) => {
            payload.meshes.push(mesh.clone());
            (if matches!(edit, InsertMesh(..)) { 4 } else { 5 }, *i)
        }
        RemoveMesh(i) => (6, *i),
    };
    let mut bytes = TEXTURE_DELTA.to_vec();
    bytes.push(op);
    bytes.extend((index as u64).to_le_bytes());
    encode_textures(&payload, &mut bytes);
    bytes.resize(bytes.len().next_multiple_of(64), 0);
    bytes
}

fn validate_texture_padding(r: &Reader<'_>) -> Result<(), CheckpointError> {
    let padding = &r.bytes[r.at..];
    if padding.len() >= 64 || padding.iter().any(|&byte| byte != 0) {
        return Err(CheckpointError::Corrupt);
    }
    Ok(())
}

pub(crate) fn decode_texture_command(
    bytes: &[u8],
) -> Result<crate::texture_mips::TextureScene, CheckpointError> {
    if !bytes.len().is_multiple_of(64) {
        return Err(CheckpointError::Corrupt);
    }
    let mut r = Reader {
        bytes,
        at: TEXTURE_COMMAND.len(),
    };
    let scene = decode_textures(&mut r)?;
    scene.validate().map_err(|_| CheckpointError::Corrupt)?;
    validate_texture_padding(&r)?;
    Ok(scene)
}

pub(crate) fn encode_texture_command(scene: &crate::texture_mips::TextureScene) -> Vec<u8> {
    let mut bytes = TEXTURE_COMMAND.to_vec();
    encode_textures(scene, &mut bytes);
    bytes.resize(bytes.len().next_multiple_of(64), 0);
    bytes
}

fn apply_history_command(
    version: u32,
    scene: &mut Scene,
    textures: &mut std::sync::Arc<crate::texture_mips::TextureScene>,
    command: &[u8],
) -> Result<(), CheckpointError> {
    if version >= 8 && is_texture_command(command) {
        if version < 9 && command.starts_with(TEXTURE_DELTA) {
            return Err(CheckpointError::Corrupt);
        }
        *textures = std::sync::Arc::new(resolve_texture_edit(command, textures, false)?.0);
        Ok(())
    } else {
        scene.apply(command).map_err(CheckpointError::InvalidScene)
    }
}

fn encode_textures(scene: &crate::texture_mips::TextureScene, out: &mut Vec<u8>) {
    write_texture_bytes(scene, |bytes| out.extend_from_slice(bytes));
}

/// Canonical checkpoint and content-hash payload, independent of host endianness.
pub(crate) fn write_texture_bytes(
    scene: &crate::texture_mips::TextureScene,
    mut write: impl FnMut(&[u8]),
) {
    write(&(scene.materials.len() as u64).to_le_bytes());
    for material in &scene.materials {
        write(&material.source);
        for dimension in material.layout.size(0).unwrap() {
            write(&dimension.to_le_bytes());
        }
        write(&(material.layout.count() as u64).to_le_bytes());
        for level in 0..material.layout.count() {
            let entry = material.layout.descriptor(level).unwrap();
            write(&entry.offset.to_le_bytes());
            write(&entry.hash);
        }
        write(&(material.coarse.len() as u64).to_le_bytes());
        write(&material.coarse);
    }
    write(&(scene.meshes.len() as u64).to_le_bytes());
    let mut buffer = [0u8; 128 * 20];
    for mesh in &scene.meshes {
        for n in [mesh.material, mesh.vertices.len(), mesh.indices.len()] {
            write(&(n as u64).to_le_bytes());
        }
        for chunk in mesh.vertices.chunks(128) {
            for (vertex, row) in chunk.iter().zip(buffer.chunks_exact_mut(20)) {
                for (component, bytes) in vertex
                    .position
                    .into_iter()
                    .chain(vertex.uv)
                    .zip(row.chunks_exact_mut(4))
                {
                    let normalized = if component == 0.0 { 0.0 } else { component };
                    bytes.copy_from_slice(&normalized.to_le_bytes());
                }
            }
            write(&buffer[..chunk.len() * 20]);
        }
        #[cfg(target_endian = "little")]
        write(bytemuck::cast_slice(&mesh.indices));
        #[cfg(target_endian = "big")]
        for index in mesh.indices.iter() {
            write(&index.to_le_bytes());
        }
    }
}

fn decode_textures(
    r: &mut Reader<'_>,
) -> Result<crate::texture_mips::TextureScene, CheckpointError> {
    use crate::texture_mips::*;
    let start = r.at;
    let count = r.size(256)?;
    let mut scene = TextureScene::default();
    for _ in 0..count {
        let source = r.take(32)?.try_into().unwrap();
        let size = [r.u32()?, r.u32()?];
        let levels = r.size(MAX_MIPS)?;
        let mut entries = Vec::with_capacity(levels);
        for _ in 0..levels {
            entries.push(MipDescriptor {
                offset: r.u64()?,
                hash: r.take(32)?.try_into().unwrap(),
            });
        }
        let layout =
            MipLayout::new(size, &entries, u64::MAX).map_err(|_| CheckpointError::Corrupt)?;
        let bytes = r.size(MAX_MIP_BYTES as usize)?;
        let coarse = r.take(bytes)?;
        if r.at - start > 17 << 20 {
            return Err(CheckpointError::TooLarge);
        }
        scene.materials.push(std::sync::Arc::new(TextureMaterial {
            source,
            layout,
            coarse: coarse.to_vec(),
        }));
    }
    let meshes = r.size(4096)?;
    for _ in 0..meshes {
        let material = r.size(256)?;
        let vertices = r.size((16 << 20) / 20)?;
        let indices = r.size((16 << 20) / 4)?;
        let verts = r.take(vertices * 20)?;
        let inds = r.take(indices * 4)?;
        if r.at - start > 17 << 20 {
            return Err(CheckpointError::TooLarge);
        }
        let vertices = verts
            .as_chunks::<20>()
            .0
            .iter()
            .map(|v| {
                let a: [f32; 5] = std::array::from_fn(|i| {
                    f32::from_le_bytes(v[i * 4..i * 4 + 4].try_into().unwrap())
                });
                TexturedVertex {
                    position: [a[0], a[1], a[2]],
                    uv: [a[3], a[4]],
                }
            })
            .collect();
        let indices = inds
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(u32::from_le_bytes)
            .collect();
        scene.meshes.push(std::sync::Arc::new(TexturedMesh {
            material,
            vertices,
            indices,
        }));
    }
    Ok(scene)
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], CheckpointError> {
        let end = self.at.checked_add(n).ok_or(CheckpointError::Corrupt)?;
        let b = self
            .bytes
            .get(self.at..end)
            .ok_or(CheckpointError::Corrupt)?;
        self.at = end;
        Ok(b)
    }
    fn u32(&mut self) -> Result<u32, CheckpointError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64, CheckpointError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn size(&mut self, max: usize) -> Result<usize, CheckpointError> {
        let v = self.u64()?;
        if v > max as u64 {
            return Err(CheckpointError::TooLarge);
        }
        Ok(v as usize)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_v1_import_and_v2_identity_binding_roundtrip() {
        let mut d = Document::default();
        d.commit(0, &record(1, 42, crate::Object::default()))
            .unwrap();
        let mut bytes = d.checkpoint().unwrap();
        bytes.truncate(bytes.len() - 36);
        bytes[8..12].copy_from_slice(&1u32.to_le_bytes());
        bytes.extend(checksum(&bytes).to_le_bytes());
        let mut old = Document::from_checkpoint(&bytes).unwrap();
        assert_eq!(old.document_id(), None);
        assert_eq!(old.snapshot(), d.snapshot());
        let id = crate::DocumentId::from_bytes([8; 16]).unwrap();
        old.bind_document_id(id).unwrap();
        assert!(
            old.bind_document_id(crate::DocumentId::from_bytes([7; 16]).unwrap())
                .is_err()
        );
        let new = Document::from_checkpoint(&old.checkpoint().unwrap()).unwrap();
        assert_eq!(new.document_id(), Some(id));
        assert_eq!(new.snapshot(), d.snapshot());
        assert_eq!(id.to_string().parse::<crate::DocumentId>(), Ok(id));
        assert!(
            "00000000000000000000000000000000"
                .parse::<crate::DocumentId>()
                .is_err()
        );
    }
    #[test]
    fn roundtrip_history_and_fresh_scene_identity() {
        let mut d = Document::default();
        let a = record(1, 1, crate::Object::default());
        d.commit(0, &a).unwrap();
        let o = crate::Object {
            mesh: true,
            position: [3., 2., 1.],
            rotation: [0.1, 0.2, 0.3],
            scale: [-1., 2., 0.5],
            color: [0.2, 0.3, 0.4],
            ..Default::default()
        };
        d.commit(1, &record(2, 1, o)).unwrap();
        d.undo(2).unwrap();
        let mut loaded = Document::from_checkpoint(&d.checkpoint().unwrap()).unwrap();
        assert_eq!(loaded.snapshot(), d.snapshot());
        assert_eq!(loaded.history_bytes(), d.history_bytes());
        assert!(!loaded.scene().is_current(Some(&d.scene().stamp())));
        loaded.redo(3).unwrap();
        assert_eq!(loaded.scene().object(1), Some(o));
        loaded.undo(4).unwrap();
        loaded.undo(5).unwrap();
        assert!(loaded.scene().is_empty());
    }
    #[test]
    fn checksummed_invalid_scene_and_history_are_rejected() {
        let mut d = Document::default();
        d.commit(0, &record(1, 1, crate::Object::default()))
            .unwrap();
        let original = d.checkpoint().unwrap();
        let seal = |bytes: &mut Vec<u8>| {
            let end = bytes.len() - 4;
            let crc = checksum(&bytes[..end]);
            bytes[end..].copy_from_slice(&crc.to_le_bytes());
        };
        // Header is 60 bytes. A checksum is integrity detection, not a substitute for validation.
        let mut b = original.clone();
        b[68..72].copy_from_slice(&f32::NAN.to_le_bytes());
        seal(&mut b);
        assert!(matches!(
            Document::from_checkpoint(&b),
            Err(CheckpointError::InvalidScene(_))
        ));
        let mut b = original.clone();
        b[120..124].copy_from_slice(&1u32.to_le_bytes());
        seal(&mut b);
        assert!(matches!(
            Document::from_checkpoint(&b),
            Err(CheckpointError::InvalidScene(_))
        ));
        // Inverse starts after header + object + two lengths + forward (64 bytes).
        let mut b = original;
        b[204..208].copy_from_slice(&910u32.to_le_bytes());
        seal(&mut b);
        assert!(matches!(
            Document::from_checkpoint(&b),
            Err(CheckpointError::InvalidScene(_))
        ));
    }
    #[test]
    fn corrupt_unknown_version_and_unbounded_fields_rejected() {
        let d = Document::default();
        let bytes = d.checkpoint().unwrap();
        for end in 0..bytes.len() {
            assert!(Document::from_checkpoint(&bytes[..end]).is_err());
        }
        let mut b = bytes.clone();
        b[12] ^= 1;
        assert!(matches!(
            Document::from_checkpoint(&b),
            Err(CheckpointError::Corrupt)
        ));
        let mut b = bytes.clone();
        b[8..12].copy_from_slice(&10u32.to_le_bytes());
        assert!(matches!(
            Document::from_checkpoint(&b),
            Err(CheckpointError::UnsupportedVersion(10))
        ));
        let mut b = bytes.clone();
        b[36..44].copy_from_slice(&u64::MAX.to_le_bytes());
        let n = b.len() - 4;
        let c = checksum(&b[..n]);
        b[n..].copy_from_slice(&c.to_le_bytes());
        assert!(matches!(
            Document::from_checkpoint(&b),
            Err(CheckpointError::TooLarge)
        ));
    }
    #[test]
    fn v2_sessions_migrate_active_and_v3_closed_flags_are_validated() {
        let mut d = Document::default();
        let id = crate::DocumentId::from_bytes([81; 16]).unwrap();
        d.bind_document_id(id).unwrap();
        let s = crate::SessionId::from_bytes([82; 16]).unwrap();
        let crate::RequestPreparation::Pending(p) = d.prepare_request(id, s, 1, 1, 0, &[]).unwrap()
        else {
            panic!()
        };
        d.apply_request(p).unwrap();
        let original = d.checkpoint().unwrap();
        // Empty scene/history: session flag offset = header60 + ID16 + count8 + session16 + high8.
        let flag = 108;
        assert_eq!(original[flag], 0);
        let mut legacy = original[..original.len() - 4].to_vec();
        legacy.drain(166..170);
        legacy.remove(flag);
        legacy[8..12].copy_from_slice(&2u32.to_le_bytes());
        legacy.extend(checksum(&legacy).to_le_bytes());
        let mut restored = Document::from_checkpoint(&legacy).unwrap();
        assert_eq!(
            restored.session_status(s),
            Some(crate::SessionStatus::Active { sequence: 1 })
        );
        let crate::RequestPreparation::Pending(p) =
            restored.prepare_request(id, s, 2, 4, 0, &[]).unwrap()
        else {
            panic!()
        };
        restored.apply_request(p).unwrap();
        let closed = restored.checkpoint().unwrap();
        assert_eq!(
            Document::from_checkpoint(&closed)
                .unwrap()
                .session_status(s),
            Some(crate::SessionStatus::Closed { sequence: 2 })
        );
        for value in [2, 255] {
            let mut corrupt = original[..original.len() - 4].to_vec();
            corrupt[flag] = value;
            corrupt.extend(checksum(&corrupt).to_le_bytes());
            assert!(Document::from_checkpoint(&corrupt).is_err());
        }
        let mut corrupt = closed[..closed.len() - 4].to_vec();
        corrupt[flag] = 0;
        corrupt.extend(checksum(&corrupt).to_le_bytes());
        assert!(Document::from_checkpoint(&corrupt).is_err());
    }
    #[test]
    fn v3_session_tombstones_migrate_with_success_receipts() {
        let mut d = Document::default();
        let id = crate::DocumentId::from_bytes([104; 16]).unwrap();
        d.bind_document_id(id).unwrap();
        let session = crate::SessionId::from_bytes([105; 16]).unwrap();
        for (sequence, kind) in [(1, 1), (2, 4)] {
            let crate::RequestPreparation::Pending(p) = d
                .prepare_request(id, session, sequence, kind, 0, &[])
                .unwrap()
            else {
                panic!()
            };
            d.apply_request(p).unwrap();
        }
        let mut old = d.checkpoint().unwrap();
        old.truncate(old.len() - 4);
        old.drain(219..223);
        old.drain(166..170);
        old[8..12].copy_from_slice(&3u32.to_le_bytes());
        old.extend(checksum(&old).to_le_bytes());
        let restored = Document::from_checkpoint(&old).unwrap();
        assert_eq!(
            restored.session_status(session),
            Some(crate::SessionStatus::Closed { sequence: 2 })
        );
        assert!(matches!(
            restored.prepare_request(id, session, 1, 1, 0, &[]),
            Ok(crate::RequestPreparation::Replay(0))
        ));
    }
}
