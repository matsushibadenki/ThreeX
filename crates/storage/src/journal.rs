//! Write-ahead transaction log with an immutable, self-contained checkpoint anchor.
use super::*;
use std::io::{Seek, SeekFrom};
const MAGIC: &[u8; 8] = b"THREEXJ9";
const MAX_LOG: u64 = 256 * 1024 * 1024;
const MAX_RECORD: usize = 256 * 1024 + 21;
fn segment_flags(commands: &[u8]) -> bool {
    commands.as_chunks::<64>().0.iter().any(|c| {
        c[..4] == 2u32.to_le_bytes() && u32::from_le_bytes(c[56..60].try_into().unwrap()) & !15 != 0
    })
}
fn asset_commands(bytes: &[u8]) -> bool {
    bytes
        .as_chunks::<64>()
        .0
        .iter()
        .any(|c| matches!(u32::from_le_bytes(c[..4].try_into().unwrap()), 4 | 5))
}
fn crc(b: &[u8]) -> u32 {
    let mut c = !0u32;
    for &v in b {
        c ^= v as u32;
        for _ in 0..8 {
            c = (c >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(c & 1));
        }
    }
    !c
}
fn frame(payload: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(payload.len() + 12);
    b.extend((payload.len() as u64).to_le_bytes());
    b.extend(payload);
    b.extend(crc(payload).to_le_bytes());
    b
}
/// Rust owner that journals every accepted commit/undo/redo before publishing it.
/// It holds the writer lock for its lifetime; UI/renderers receive read-only Document.
pub struct AutosaveDocument {
    store: DocumentStore,
    document: Document,
    _lock: File,
    valid_bytes: u64,
    pub discarded_bytes: u64,
    append_ready: bool,
}
impl Drop for AutosaveDocument {
    fn drop(&mut self) {
        // Release ownership explicitly even if a fork-before-exec temporarily holds a duplicated descriptor.
        let _ = self._lock.unlock();
    }
}
impl AutosaveDocument {
    pub fn open(store: DocumentStore) -> Result<Self, StorageError> {
        fs::create_dir_all(&store.root)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(store.root.join("writer.lock"))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Err(StorageError::Busy),
            Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
        }
        if !store.root.join("autosave.txj").exists() {
            let mut document = match store.load_checkpoint() {
                Ok(loaded) => loaded.document,
                Err(StorageError::NoValidGeneration) if store.generations()?.is_empty() => {
                    Document::default()
                }
                Err(e) => return Err(e),
            };
            let id = store.ensure_identity(document.document_id())?;
            document
                .bind_document_id(id)
                .map_err(|_| StorageError::IdentityMismatch)?;
            replace_log(&store, &document)?;
        }
        let (mut loaded, mut valid_bytes) = read_log(&store)?;
        let needs_identity = loaded.document.document_id().is_none();
        let id = store.ensure_identity(loaded.document.document_id())?;
        loaded
            .document
            .bind_document_id(id)
            .map_err(|_| StorageError::IdentityMismatch)?;
        let mut header = Vec::new();
        File::open(store.root.join("autosave.txj"))?
            .take(8)
            .read_to_end(&mut header)?;
        let legacy = header == b"THREEXJ1"
            || header == b"THREEXJ2"
            || header == b"THREEXJ3"
            || header == b"THREEXJ4"
            || header == b"THREEXJ5"
            || header == b"THREEXJ6"
            || header == b"THREEXJ7"
            || header == b"THREEXJ8";
        // Only a writer repairs the invalid suffix. Read-only recovery never modifies files.
        if valid_bytes == 0 {
            fs::copy(
                store.root.join("autosave.txj"),
                store.root.join("autosave.damaged"),
            )?;
            valid_bytes = replace_log(&store, &loaded.document)?;
        } else if needs_identity || legacy {
            valid_bytes = replace_log(&store, &loaded.document)?;
        } else if loaded.discarded_journal_bytes > 0 {
            let file = OpenOptions::new()
                .write(true)
                .open(store.root.join("autosave.txj"))?;
            file.set_len(valid_bytes)?;
            file.sync_all()?;
        }
        Ok(Self {
            store,
            document: loaded.document,
            _lock: lock,
            valid_bytes,
            discarded_bytes: loaded.discarded_journal_bytes,
            append_ready: true,
        })
    }
    /// Collect while this owner holds the Document writer lock. Callers provide active jobs
    /// and render targets that are not part of the durable Document state.
    pub fn collect_asset_revisions(
        &mut self,
        additional: impl IntoIterator<Item = threex_core::AssetRef>,
    ) -> Result<crate::asset_gc::AssetGcReport, StorageError> {
        if !self.append_ready {
            return Err(StorageError::JournalCorrupt);
        }
        let mut retained = self.document.retained_asset_revisions();
        retained.extend(additional);
        for generation in self.store.generations()? {
            retained.extend(self.store.read(generation)?.retained_asset_revisions());
        }
        let mut file = File::open(self.store.root.join("autosave.txj"))?;
        let mut prefix = [0; 16];
        file.read_exact(&mut prefix)?;
        if &prefix[..8] != MAGIC {
            return Err(StorageError::UnsupportedJournalVersion);
        }
        let size = u64::from_le_bytes(prefix[8..].try_into().unwrap());
        if size > MAX_BYTES {
            return Err(StorageError::JournalCorrupt);
        }
        let mut bytes = vec![0; size as usize];
        file.read_exact(&mut bytes)?;
        let mut checksum = [0; 4];
        file.read_exact(&mut checksum)?;
        if u32::from_le_bytes(checksum) != crc(&bytes) {
            return Err(StorageError::JournalCorrupt);
        }
        retained.extend(Document::from_checkpoint(&bytes)?.retained_asset_revisions());
        crate::asset_revision::AssetRevisionStore::for_document(&self.store.root)
            .collect(&retained)
            .map_err(|error| match error {
                crate::asset_pages::PageReadError::Io(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock =>
                {
                    StorageError::Busy
                }
                crate::asset_pages::PageReadError::Io(error) => StorageError::Io(error),
                crate::asset_pages::PageReadError::Format(_) => {
                    StorageError::AssetRevisionUnavailable
                }
            })
    }

    pub fn document(&self) -> &Document {
        &self.document
    }
    pub fn commit(&mut self, expected: u64, commands: &[u8]) -> Result<u64, StorageError> {
        self.edit(expected, 1, commands)
    }
    /// Bounded synchronous group: one journal sync, separate transaction/Undo boundaries.
    /// No edits become visible before synchronization. Callers choose the batching policy.
    pub fn commit_group(
        &mut self,
        expected: u64,
        commands: &[&[u8]],
    ) -> Result<Vec<u64>, StorageError> {
        self.group_with(expected, commands, |_| Ok(()))
    }
    fn group_with(
        &mut self,
        expected: u64,
        commands: &[&[u8]],
        hook: impl FnMut(u8) -> std::io::Result<()>,
    ) -> Result<Vec<u64>, StorageError> {
        if !self.append_ready {
            return Err(StorageError::JournalCorrupt);
        }
        let group = self
            .document
            .prepare_group(expected, commands)
            .map_err(StorageError::Edit)?;
        self.append_prepared_commits_with(group, hook)
    }
    pub(crate) fn append_prepared_commits(
        &mut self,
        group: threex_core::PreparedGroup,
    ) -> Result<Vec<u64>, StorageError> {
        self.append_prepared_commits_with(group, |_| Ok(()))
    }
    fn append_prepared_commits_with(
        &mut self,
        group: threex_core::PreparedGroup,
        mut hook: impl FnMut(u8) -> std::io::Result<()>,
    ) -> Result<Vec<u64>, StorageError> {
        if !self.append_ready {
            return Err(StorageError::JournalCorrupt);
        }
        self.document
            .check_group(&group)
            .map_err(StorageError::Edit)?;
        let mut bytes = Vec::new();
        for (expected, revision, command) in group.commits() {
            if revision == expected {
                continue;
            }
            let mut payload = vec![1];
            payload.extend(expected.to_le_bytes());
            payload.extend(revision.to_le_bytes());
            payload.extend(command);
            if payload.len() > MAX_RECORD {
                return Err(StorageError::JournalLimit);
            }
            bytes.extend(frame(&payload));
        }
        if self.valid_bytes + bytes.len() as u64 > MAX_LOG {
            return Err(StorageError::JournalLimit);
        }
        if !bytes.is_empty() {
            let mut file = OpenOptions::new()
                .write(true)
                .open(self.store.root.join("autosave.txj"))?;
            file.set_len(self.valid_bytes)?;
            file.seek(SeekFrom::Start(self.valid_bytes))?;
            file.write_all(&bytes[..bytes.len() / 2])?;
            hook(0)?;
            file.write_all(&bytes[bytes.len() / 2..])?;
            hook(1)?;
            file.sync_all()?;
            hook(2)?;
            self.valid_bytes += bytes.len() as u64;
        }
        self.document.apply_group(group).map_err(StorageError::Edit)
    }
    pub fn undo(&mut self, expected: u64) -> Result<u64, StorageError> {
        self.edit(expected, 2, &[])
    }
    pub fn redo(&mut self, expected: u64) -> Result<u64, StorageError> {
        self.edit(expected, 3, &[])
    }
    fn edit(&mut self, expected: u64, op: u8, commands: &[u8]) -> Result<u64, StorageError> {
        self.edit_with(expected, op, commands, |_| Ok(()))
    }
    fn edit_with(
        &mut self,
        expected: u64,
        op: u8,
        commands: &[u8],
        mut hook: impl FnMut(u8) -> std::io::Result<()>,
    ) -> Result<u64, StorageError> {
        if !self.append_ready {
            return Err(StorageError::JournalCorrupt);
        }
        let prepared = match op {
            1 => self.document.prepare_commit(expected, commands),
            2 => self.document.prepare_undo(expected),
            3 => self.document.prepare_redo(expected),
            _ => unreachable!(),
        }
        .map_err(StorageError::Edit)?;
        let revision = prepared.revision();
        if revision == self.document.revision() {
            return Ok(revision);
        }
        let mut payload = vec![op];
        payload.extend(expected.to_le_bytes());
        payload.extend(revision.to_le_bytes());
        payload.extend(commands);
        let bytes = frame(&payload);
        if payload.len() > MAX_RECORD || self.valid_bytes + bytes.len() as u64 > MAX_LOG {
            return Err(StorageError::JournalLimit);
        }
        let mut file = OpenOptions::new()
            .write(true)
            .open(self.store.root.join("autosave.txj"))?;
        // Retry after any uncertain write: replace the unacknowledged suffix at the known boundary.
        file.set_len(self.valid_bytes)?;
        file.seek(SeekFrom::Start(self.valid_bytes))?;
        let half = bytes.len() / 2;
        file.write_all(&bytes[..half])?;
        hook(0)?;
        file.write_all(&bytes[half..])?;
        hook(1)?;
        file.sync_all()?;
        hook(2)?;
        self.valid_bytes += bytes.len() as u64;
        self.document
            .apply_prepared(prepared)
            .map_err(StorageError::Edit)
    }
    /// The default native asset-revision store belongs to this Document directory.
    pub fn request_asset_revision(
        &mut self,
        request: &crate::AssetRevisionRequest,
    ) -> Result<ProtocolReceipt, StorageError> {
        let store = crate::asset_revision::AssetRevisionStore::for_document(&self.store.root);
        self.request_checked(
            &request.protocol(),
            |_| Ok(()),
            |document| {
                let current = document
                    .scene()
                    .object(request.entity)
                    .and_then(|object| object.asset);
                if !current.is_some_and(|old| {
                    old.id() == request.revision.id()
                        && old.revision() < request.revision.revision()
                }) {
                    return Err(StorageError::Edit(
                        threex_core::DocumentError::InvalidCommand(
                            "asset revision must advance the entity's current asset".into(),
                        ),
                    ));
                }
                store
                    .verify_published(request.revision)
                    .map_err(|_| StorageError::AssetRevisionUnavailable)
            },
        )
    }

    pub(super) fn request_with(
        &mut self,
        request: &ProtocolRequest,
        hook: impl FnMut(u8) -> std::io::Result<()>,
    ) -> Result<ProtocolReceipt, StorageError> {
        self.request_checked(request, hook, |_| Ok(()))
    }

    fn request_checked(
        &mut self,
        request: &ProtocolRequest,
        mut hook: impl FnMut(u8) -> std::io::Result<()>,
        verify: impl FnOnce(&Document) -> Result<(), StorageError>,
    ) -> Result<ProtocolReceipt, StorageError> {
        if !self.append_ready {
            return Err(StorageError::JournalCorrupt);
        }
        if request.protocol_version != REQUEST_PROTOCOL_VERSION {
            return Err(StorageError::UnsupportedRequestProtocol);
        }
        let (kind, expected, commands) = request.action.parts();
        if let Some(result) = self
            .document
            .replay_rejection(
                request.document_id,
                request.session_id,
                request.sequence,
                kind,
                expected,
                commands,
            )
            .map_err(StorageError::Request)?
        {
            return Err(StorageError::Rejected(ProtocolFailure {
                error: result.error,
                revision: result.revision,
                replayed: true,
            }));
        }
        let prepared = match self.document.prepare_request(
            request.document_id,
            request.session_id,
            request.sequence,
            kind,
            expected,
            commands,
        ) {
            Err(threex_core::RequestError::Edit(_)) => {
                return self.request_rejection_with(request, hook);
            }
            Err(error) => return Err(StorageError::Request(error)),
            Ok(threex_core::RequestPreparation::Replay(revision)) => {
                return Ok(ProtocolReceipt {
                    revision,
                    replayed: true,
                });
            }
            Ok(threex_core::RequestPreparation::Pending(prepared)) => prepared,
        };
        verify(&self.document)?;
        let revision = prepared.revision();
        let mut payload = vec![4];
        payload.extend(expected.to_le_bytes());
        payload.extend(revision.to_le_bytes());
        payload.extend(request.document_id.bytes());
        payload.extend(request.session_id.bytes());
        payload.extend(request.sequence.to_le_bytes());
        payload.push(kind);
        payload.extend(commands);
        let bytes = frame(&payload);
        if payload.len() > MAX_RECORD + 64 || self.valid_bytes + bytes.len() as u64 > MAX_LOG {
            return Err(StorageError::JournalLimit);
        }
        let mut file = OpenOptions::new()
            .write(true)
            .open(self.store.root.join("autosave.txj"))?;
        file.set_len(self.valid_bytes)?;
        file.seek(SeekFrom::Start(self.valid_bytes))?;
        file.write_all(&bytes[..bytes.len() / 2])?;
        hook(0)?;
        file.write_all(&bytes[bytes.len() / 2..])?;
        hook(1)?;
        file.sync_all()?;
        hook(2)?;
        self.valid_bytes += bytes.len() as u64;
        self.document
            .apply_request(prepared)
            .map_err(StorageError::Request)?;
        Ok(ProtocolReceipt {
            revision,
            replayed: false,
        })
    }
    pub(super) fn request_rejection_with(
        &mut self,
        request: &ProtocolRequest,
        mut hook: impl FnMut(u8) -> std::io::Result<()>,
    ) -> Result<ProtocolReceipt, StorageError> {
        let (kind, expected, commands) = request.action.parts();
        let prepared = self
            .document
            .prepare_rejection(
                request.document_id,
                request.session_id,
                request.sequence,
                kind,
                expected,
                commands,
            )
            .map_err(StorageError::Request)?;
        let result = prepared.result();
        let error = threex_core::encode_request_error(&result.error).unwrap();
        let mut payload = vec![5];
        payload.extend(expected.to_le_bytes());
        payload.extend(result.revision.to_le_bytes());
        payload.extend(request.document_id.bytes());
        payload.extend(request.session_id.bytes());
        payload.extend(request.sequence.to_le_bytes());
        payload.push(kind);
        payload.extend((error.len() as u32).to_le_bytes());
        payload.extend(error);
        payload.extend(commands);
        let bytes = frame(&payload);
        if !self.append_ready {
            return Err(StorageError::JournalCorrupt);
        }
        if payload.len() > MAX_RECORD + 2048 || self.valid_bytes + bytes.len() as u64 > MAX_LOG {
            return Err(StorageError::JournalLimit);
        }
        let mut file = OpenOptions::new()
            .write(true)
            .open(self.store.root.join("autosave.txj"))?;
        file.set_len(self.valid_bytes)?;
        file.seek(SeekFrom::Start(self.valid_bytes))?;
        file.write_all(&bytes[..bytes.len() / 2])?;
        hook(0)?;
        file.write_all(&bytes[bytes.len() / 2..])?;
        hook(1)?;
        file.sync_all()?;
        hook(2)?;
        self.valid_bytes += bytes.len() as u64;
        let result = self
            .document
            .apply_rejection(prepared)
            .map_err(StorageError::Request)?;
        Err(StorageError::Rejected(ProtocolFailure {
            error: result.error,
            revision: result.revision,
            replayed: false,
        }))
    }
    pub(super) fn request_group_with(
        &mut self,
        requests: &[&ProtocolRequest],
        hook: impl FnMut(u8) -> std::io::Result<()>,
    ) -> Result<Vec<ProtocolReceipt>, StorageError> {
        if !self.append_ready {
            return Err(StorageError::JournalCorrupt);
        }
        let prepared = crate::protocol::prepare_protocol_group(&self.document, requests)?;
        self.append_prepared_requests_with(prepared, hook)
    }
    pub(crate) fn append_prepared_requests(
        &mut self,
        prepared: threex_core::PreparedRequestGroup,
    ) -> Result<Vec<ProtocolReceipt>, StorageError> {
        self.append_prepared_requests_with(prepared, |_| Ok(()))
    }
    fn append_prepared_requests_with(
        &mut self,
        prepared: threex_core::PreparedRequestGroup,
        mut hook: impl FnMut(u8) -> std::io::Result<()>,
    ) -> Result<Vec<ProtocolReceipt>, StorageError> {
        if !self.append_ready {
            return Err(StorageError::JournalCorrupt);
        }
        self.document
            .check_request_group(&prepared)
            .map_err(StorageError::Request)?;
        let mut bytes = Vec::new();
        for (request, revision) in prepared.pending_commits() {
            let expected = request.expected;
            let commands = request.commands;
            let mut payload = vec![4];
            payload.extend(expected.to_le_bytes());
            payload.extend(revision.to_le_bytes());
            payload.extend(request.document.bytes());
            payload.extend(request.session.bytes());
            payload.extend(request.sequence.to_le_bytes());
            payload.push(1);
            payload.extend(commands);
            if payload.len() > MAX_RECORD + 64 {
                return Err(StorageError::JournalLimit);
            }
            bytes.extend(frame(&payload));
        }
        if self.valid_bytes + bytes.len() as u64 > MAX_LOG {
            return Err(StorageError::JournalLimit);
        }
        if !bytes.is_empty() {
            let mut file = OpenOptions::new()
                .write(true)
                .open(self.store.root.join("autosave.txj"))?;
            // Same-owner retries overwrite the uncertain suffix; reopening recovers complete frames.
            file.set_len(self.valid_bytes)?;
            file.seek(SeekFrom::Start(self.valid_bytes))?;
            file.write_all(&bytes[..bytes.len() / 2])?;
            hook(0)?;
            file.write_all(&bytes[bytes.len() / 2..])?;
            hook(1)?;
            file.sync_all()?;
            hook(2)?;
            self.valid_bytes += bytes.len() as u64;
        }
        self.document
            .apply_request_group(prepared)
            .map(|results| {
                results
                    .into_iter()
                    .map(|(revision, replayed)| ProtocolReceipt { revision, replayed })
                    .collect()
            })
            .map_err(StorageError::Request)
    }
    /// Save a generation, then atomically compact the log to a checkpoint anchor.
    pub fn save(&mut self) -> Result<SaveReceipt, StorageError> {
        self.save_compact(|_| Ok(()))
    }
    fn save_compact(
        &mut self,
        hook: impl FnMut(u8) -> std::io::Result<()>,
    ) -> Result<SaveReceipt, StorageError> {
        let receipt = self
            .store
            .save_locked(PreparedSave::capture(&self.document)?, |_| Ok(()))?;
        self.append_ready = false;
        match replace_with(&self.store, &self.document, hook) {
            Ok(bytes) => {
                self.valid_bytes = bytes;
                self.append_ready = true;
            }
            Err(error) => {
                // Rename can commit despite a later error. Refresh the append boundary before retry.
                let boundary = read_log(&self.store)?.1;
                self.valid_bytes = if boundary == 0 {
                    replace_log(&self.store, &self.document)?
                } else {
                    boundary
                };
                self.append_ready = true;
                return Err(error);
            }
        }
        Ok(receipt)
    }
}
fn replace_log(store: &DocumentStore, document: &Document) -> Result<u64, StorageError> {
    replace_with(store, document, |_| Ok(()))
}
fn replace_with(
    store: &DocumentStore,
    document: &Document,
    mut hook: impl FnMut(u8) -> std::io::Result<()>,
) -> Result<u64, StorageError> {
    let checkpoint = document.checkpoint()?;
    let mut bytes = MAGIC.to_vec();
    bytes.extend(frame(&checkpoint));
    let tmp = store.root.join("autosave.tmp");
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&tmp)?;
    f.write_all(&bytes[..bytes.len() / 2])?;
    hook(0)?;
    f.write_all(&bytes[bytes.len() / 2..])?;
    f.sync_all()?;
    hook(1)?;
    drop(f);
    fs::rename(tmp, store.root.join("autosave.txj"))?;
    hook(2)?;
    sync_directory(&store.root)?;
    Ok(bytes.len() as u64)
}
pub(super) fn recover(store: &DocumentStore) -> Result<LoadedDocument, StorageError> {
    Ok(read_log(store)?.0)
}
fn read_log(store: &DocumentStore) -> Result<(LoadedDocument, u64), StorageError> {
    let f = File::open(store.root.join("autosave.txj"))?;
    if f.metadata()?.len() > MAX_LOG {
        return Err(StorageError::JournalLimit);
    }
    let mut bytes = Vec::new();
    f.take(MAX_LOG + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_LOG {
        return Err(StorageError::JournalLimit);
    }
    let legacy = bytes.get(..8) == Some(b"THREEXJ1".as_slice());
    let v2 = bytes.get(..8) == Some(b"THREEXJ2".as_slice());
    let v3 = bytes.get(..8) == Some(b"THREEXJ3".as_slice());
    let v4 = bytes.get(..8) == Some(b"THREEXJ4".as_slice());
    let v5 = bytes.get(..8) == Some(b"THREEXJ5".as_slice());
    let v6 = bytes.get(..8) == Some(b"THREEXJ6".as_slice());
    let v7 = bytes.get(..8) == Some(b"THREEXJ7".as_slice());
    let v8 = bytes.get(..8) == Some(b"THREEXJ8".as_slice());
    if bytes.get(..7) == Some(&MAGIC[..7])
        && bytes.get(..8) != Some(MAGIC.as_slice())
        && !legacy
        && !v2
        && !v3
        && !v4
        && !v5
        && !v6
        && !v7
        && !v8
    {
        return Err(StorageError::UnsupportedJournalVersion);
    }
    if bytes.get(..8) != Some(MAGIC.as_slice())
        && !legacy
        && !v2
        && !v3
        && !v4
        && !v5
        && !v6
        && !v7
        && !v8
    {
        return fallback(store, bytes.len() as u64);
    }
    let Some((base, mut at)) = decode(&bytes, 8, MAX_BYTES as usize) else {
        return fallback(store, bytes.len() as u64);
    };
    let mut document = match Document::from_checkpoint(base) {
        Ok(document) => document,
        Err(CheckpointError::UnsupportedVersion(v)) => {
            return Err(StorageError::Format(CheckpointError::UnsupportedVersion(v)));
        }
        Err(_) => return fallback(store, bytes.len() as u64),
    };
    if (legacy || v2 || v3 || v4 || v5 || v6)
        && document.scene().objects().any(|(_, o)| o.asset.is_some())
    {
        return Err(StorageError::UnsupportedJournalVersion);
    }
    if let Some(id) = store.read_identity()? {
        document
            .bind_document_id(id)
            .map_err(|_| StorageError::IdentityMismatch)?;
    }
    let mut transactions = 0;
    while at < bytes.len() {
        let Some((payload, end)) = decode(&bytes, at, MAX_RECORD + 2048) else {
            break;
        };
        if payload.first() == Some(&5) && !legacy && !v2 && !v3 {
            if payload.len() < 63 {
                break;
            }
            let expected = u64::from_le_bytes(payload[1..9].try_into().unwrap());
            let revision = u64::from_le_bytes(payload[9..17].try_into().unwrap());
            let Some(id) = threex_core::DocumentId::from_bytes(payload[17..33].try_into().unwrap())
            else {
                break;
            };
            let Some(session) =
                threex_core::SessionId::from_bytes(payload[33..49].try_into().unwrap())
            else {
                break;
            };
            let sequence = u64::from_le_bytes(payload[49..57].try_into().unwrap());
            let kind = payload[57];
            let length = u32::from_le_bytes(payload[58..62].try_into().unwrap()) as usize;
            if length == 0 || length > 1025 || length > payload.len() - 62 {
                break;
            }
            let Some(error) = threex_core::decode_request_error(&payload[62..62 + length]) else {
                break;
            };
            let Ok(prepared) =
                document.prepare_recorded_rejection(threex_core::RecordedRejection {
                    document: id,
                    session,
                    sequence,
                    kind,
                    expected,
                    commands: &payload[62 + length..],
                    result: threex_core::RequestRejection { error, revision },
                })
            else {
                break;
            };
            if document.apply_rejection(prepared).is_err() {
                break;
            }
            transactions += 1;
            at = end;
            continue;
        }
        if payload.first() == Some(&4) && !legacy {
            if payload.len() < 58 {
                break;
            }
            let expected = u64::from_le_bytes(payload[1..9].try_into().unwrap());
            let revision = u64::from_le_bytes(payload[9..17].try_into().unwrap());
            let Some(id) = threex_core::DocumentId::from_bytes(payload[17..33].try_into().unwrap())
            else {
                break;
            };
            let Some(session) =
                threex_core::SessionId::from_bytes(payload[33..49].try_into().unwrap())
            else {
                break;
            };
            let sequence = u64::from_le_bytes(payload[49..57].try_into().unwrap());
            let kind = payload[57];
            if v2 && kind > 3 {
                break;
            }
            if (legacy || v2 || v3 || v4 || v5) && kind == 1 && segment_flags(&payload[58..]) {
                break;
            }
            if (legacy || v2 || v3 || v4 || v5 || v6) && kind == 1 && asset_commands(&payload[58..])
            {
                break;
            }
            let Ok(threex_core::RequestPreparation::Pending(prepared)) =
                document.prepare_request(id, session, sequence, kind, expected, &payload[58..])
            else {
                break;
            };
            if prepared.revision() != revision {
                break;
            }
            if document.apply_request(prepared).is_err() {
                break;
            }
            transactions += 1;
            at = end;
            continue;
        }
        if payload.len() < 17 {
            break;
        }
        let expected = u64::from_le_bytes(payload[1..9].try_into().unwrap());
        let revision = u64::from_le_bytes(payload[9..17].try_into().unwrap());
        if expected != document.revision() || expected.checked_add(1) != Some(revision) {
            break;
        }
        // Document methods reject failures atomically, so replay needs no full Scene clone.
        if (legacy || v2 || v3 || v4 || v5) && payload[0] == 1 && segment_flags(&payload[17..]) {
            break;
        }
        if (legacy || v2 || v3 || v4 || v5 || v6)
            && payload[0] == 1
            && asset_commands(&payload[17..])
        {
            break;
        }
        let result = match payload[0] {
            1 => document.commit(expected, &payload[17..]),
            2 if payload.len() == 17 => document.undo(expected),
            3 if payload.len() == 17 => document.redo(expected),
            _ => break,
        };
        if result != Ok(revision) {
            break;
        }
        transactions += 1;
        at = end;
    }
    // A saved generation must never be silently superseded by an older/corrupt journal.
    let generation = match store.load_checkpoint() {
        Ok(saved) => {
            if saved.document.revision() > document.revision()
                || saved.document.request_generation() > document.request_generation()
            {
                return fallback(store, bytes.len() as u64);
            }
            saved.generation
        }
        Err(StorageError::NoValidGeneration) => 0,
        Err(e) => return Err(e),
    };
    let discarded = (bytes.len() - at) as u64;
    Ok((
        LoadedDocument {
            document,
            generation,
            recovered: discarded > 0 || transactions > 0,
            journal_transactions: transactions,
            discarded_journal_bytes: discarded,
        },
        at as u64,
    ))
}
fn fallback(store: &DocumentStore, discarded: u64) -> Result<(LoadedDocument, u64), StorageError> {
    let mut loaded = match store.load_checkpoint() {
        Ok(loaded) => loaded,
        Err(StorageError::NoValidGeneration) => return Err(StorageError::JournalCorrupt),
        Err(error) => return Err(error),
    };
    loaded.recovered = true;
    loaded.discarded_journal_bytes = discarded;
    Ok((loaded, 0)) // writer must replace the invalid anchor, not append to it
}
fn decode(bytes: &[u8], at: usize, max: usize) -> Option<(&[u8], usize)> {
    let header = bytes.get(at..at.checked_add(8)?)?;
    let len = u64::from_le_bytes(header.try_into().ok()?);
    if len > max as u64 {
        return None;
    }
    let start = at + 8;
    let end = start.checked_add(len as usize)?;
    let payload = bytes.get(start..end)?;
    let sum = bytes.get(end..end.checked_add(4)?)?;
    if crc(payload) != u32::from_le_bytes(sum.try_into().ok()?) {
        return None;
    }
    Some((payload, end + 4))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!(
                "threex-journal-{}-{}",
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
    fn command(id: u32) -> [u8; 64] {
        let mut b = [0; 64];
        b[..4].copy_from_slice(&1u32.to_le_bytes());
        b[4..8].copy_from_slice(&id.to_le_bytes());
        b
    }
    fn add(owner: &mut AutosaveDocument, id: u32) {
        owner
            .commit(owner.document().revision(), &command(id))
            .unwrap();
    }
    #[test]
    fn dropping_owner_unlocks_even_when_a_duplicate_descriptor_survives() {
        let t = Temp::new();
        let owner = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
        let inherited = owner._lock.try_clone().unwrap();
        drop(owner);
        let next = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
        drop(inherited);
        assert!(matches!(
            AutosaveDocument::open(DocumentStore::new(&t.0)),
            Err(StorageError::Busy)
        ));
        drop(next);
        AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
    }
    #[test]
    fn v5_migration_custom_segments_recovery_and_restart_replay() {
        use threex_core::{GeometryKind, GeometrySpec};
        let t = Temp::new();
        let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
        let id = a.document().document_id().unwrap();
        let session = crate::new_session_id().unwrap();
        let request = |sequence, revision, spec: GeometrySpec, create| {
            let mut commands = if create {
                command(1).to_vec()
            } else {
                Vec::new()
            };
            let mut c = [0u8; 64];
            c[..4].copy_from_slice(&2u32.to_le_bytes());
            c[4..8].copy_from_slice(&1u32.to_le_bytes());
            for at in [32, 36, 40, 44, 48, 52] {
                c[at..at + 4].copy_from_slice(&1f32.to_le_bytes());
            }
            c[56..60].copy_from_slice(&(spec.flags() | 3).to_le_bytes());
            commands.extend(c);
            crate::ProtocolRequest {
                protocol_version: 1,
                document_id: id,
                session_id: session,
                sequence,
                action: crate::ProtocolAction::Commit {
                    expected_revision: revision,
                    commands,
                },
            }
        };
        let first = request(
            1,
            0,
            GeometrySpec::new(GeometryKind::Plane, [0, 0]).unwrap(),
            true,
        );
        a.request(&first).unwrap();
        let mut old = a.document().checkpoint().unwrap();
        drop(a);
        old[8..12].copy_from_slice(&5u32.to_le_bytes());
        let n = old.len() - 4;
        let sum = crc(&old[..n]);
        old[n..].copy_from_slice(&sum.to_le_bytes());
        let path = t.0.join("autosave.txj");
        let mut legacy = b"THREEXJ5".to_vec();
        legacy.extend(frame(&old));
        fs::write(&path, legacy).unwrap();
        let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
        assert_eq!(&fs::read(&path).unwrap()[..8], b"THREEXJ9");
        assert!(a.request(&first).unwrap().replayed);
        let plane = request(
            2,
            1,
            GeometrySpec::new(GeometryKind::Plane, [7, 9]).unwrap(),
            false,
        );
        a.request(&plane).unwrap();
        let boundary = fs::metadata(&path).unwrap().len() as usize;
        let sphere = request(
            3,
            2,
            GeometrySpec::new(GeometryKind::Sphere, [256, 256]).unwrap(),
            false,
        );
        a.request(&sphere).unwrap();
        let bytes = fs::read(&path).unwrap();
        drop(a);
        for end in boundary..bytes.len() {
            fs::write(&path, &bytes[..end]).unwrap();
            let loaded = DocumentStore::new(&t.0).load().unwrap();
            assert_eq!(loaded.document.revision(), 2);
            assert_eq!(loaded.document.scene().object(1).unwrap().segments, [7, 9]);
        }
        let mut broken = bytes.clone();
        *broken.last_mut().unwrap() ^= 1;
        fs::write(&path, broken).unwrap();
        assert_eq!(
            DocumentStore::new(&t.0).load().unwrap().document.revision(),
            2
        );
        fs::write(&path, bytes).unwrap();
        let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
        assert!(a.request(&sphere).unwrap().replayed);
        assert_eq!(a.document().revision(), 3);
        a.undo(3).unwrap();
        assert_eq!(a.document().scene().object(1).unwrap().segments, [7, 9]);
        a.redo(4).unwrap();
        assert_eq!(a.document().scene().object(1).unwrap().segments, [256, 256]);
        a.save().unwrap();
        drop(a);
        let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
        assert!(a.request(&sphere).unwrap().replayed);
        assert_eq!(a.document().revision(), 5);
        assert_eq!(a.document().scene().object(1).unwrap().segments, [256, 256]);
    }
    #[test]
    fn v4_box_migration_and_geometry_tail_recovery_preserve_replay_history() {
        use threex_core::GeometryKind;
        fn shaped(kind: GeometryKind, create: bool) -> Vec<u8> {
            let mut data = if create {
                command(1).to_vec()
            } else {
                Vec::new()
            };
            let mut update = [0u8; 64];
            update[..4].copy_from_slice(&2u32.to_le_bytes());
            update[4..8].copy_from_slice(&1u32.to_le_bytes());
            for at in [32, 36, 40, 44, 48, 52] {
                update[at..at + 4].copy_from_slice(&1f32.to_le_bytes());
            }
            update[56..60].copy_from_slice(&(3 | ((kind as u32) << 2)).to_le_bytes());
            data.extend(update);
            data
        }
        let t = Temp::new();
        let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
        let session = crate::new_session_id().unwrap();
        let id = a.document().document_id().unwrap();
        let request = |sequence, revision, kind, create| crate::ProtocolRequest {
            protocol_version: 1,
            document_id: id,
            session_id: session,
            sequence,
            action: crate::ProtocolAction::Commit {
                expected_revision: revision,
                commands: shaped(kind, create),
            },
        };
        let box_request = request(1, 0, GeometryKind::Box, true);
        a.request(&box_request).unwrap();
        let mut checkpoint = a.document().checkpoint().unwrap();
        checkpoint[8..12].copy_from_slice(&4u32.to_le_bytes());
        let n = checkpoint.len();
        let sum = crc(&checkpoint[..n - 4]);
        checkpoint[n - 4..].copy_from_slice(&sum.to_le_bytes());
        drop(a);
        let path = t.0.join("autosave.txj");
        let mut legacy = b"THREEXJ4".to_vec();
        legacy.extend(frame(&checkpoint));
        fs::write(&path, legacy).unwrap();
        let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
        assert_eq!(&fs::read(&path).unwrap()[..8], b"THREEXJ9");
        assert!(a.request(&box_request).unwrap().replayed);
        let plane = request(2, 1, GeometryKind::Plane, false);
        a.request(&plane).unwrap();
        let boundary = fs::metadata(&path).unwrap().len() as usize;
        let sphere = request(3, 2, GeometryKind::Sphere, false);
        a.request(&sphere).unwrap();
        drop(a);
        let complete = fs::read(&path).unwrap();
        for cut in boundary..complete.len() {
            fs::write(&path, &complete[..cut]).unwrap();
            let loaded = DocumentStore::new(&t.0).load().unwrap();
            assert_eq!(
                loaded.document.scene().object(1).unwrap().geometry,
                GeometryKind::Plane
            );
            assert_eq!(loaded.document.revision(), 2);
        }
        let mut corrupt = complete.clone();
        *corrupt.last_mut().unwrap() ^= 1;
        fs::write(&path, corrupt).unwrap();
        assert_eq!(
            DocumentStore::new(&t.0)
                .load()
                .unwrap()
                .document
                .scene()
                .object(1)
                .unwrap()
                .geometry,
            GeometryKind::Plane
        );
        fs::write(&path, complete).unwrap();
        let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
        assert!(a.request(&sphere).unwrap().replayed);
        a.undo(3).unwrap();
        assert_eq!(
            a.document().scene().object(1).unwrap().geometry,
            GeometryKind::Plane
        );
        a.redo(4).unwrap();
        a.save().unwrap();
        drop(a);
        let a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
        assert_eq!(
            a.document().scene().object(1).unwrap().geometry,
            GeometryKind::Sphere
        );
        assert_eq!(a.document().revision(), 5);
    }
    #[test]
    fn autosave_recovers_unsaved_edits_undo_redo_and_compacts() {
        let t = Temp::new();
        let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
        add(&mut a, 1);
        a.save().unwrap();
        add(&mut a, 2);
        a.undo(2).unwrap();
        a.redo(3).unwrap();
        let expected = a.document().snapshot();
        let stamp = a.document().scene().stamp();
        add(&mut a, 3);
        assert!(
            a.document()
                .scene()
                .instance_updates_since(Some(&stamp), false)
                .ranges
                .is_empty()
        );
        a.undo(5).unwrap();
        drop(a);
        let loaded = DocumentStore::new(&t.0).load().unwrap();
        assert_eq!(loaded.document.snapshot().objects, expected.objects);
        assert_eq!(loaded.document.revision(), 6);
        assert_eq!(loaded.journal_transactions, 5);
        let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
        a.redo(6).unwrap();
        assert!(a.document().scene().object(3).is_some());
        let before = fs::metadata(t.0.join("autosave.txj")).unwrap().len();
        a.save().unwrap();
        let loaded = DocumentStore::new(&t.0).load().unwrap();
        assert_eq!(loaded.journal_transactions, 0);
        assert_eq!(loaded.document.snapshot(), a.document().snapshot());
        // Compaction keeps history even though the transaction log itself is reset.
        a.undo(7).unwrap();
        assert!(a.document().scene().object(3).is_none());
        assert!(before > 0);
    }
    #[test]
    fn every_truncated_or_corrupt_tail_recovers_last_complete_transaction() {
        let t = Temp::new();
        let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
        add(&mut a, 1);
        let boundary = a.valid_bytes as usize;
        add(&mut a, 2);
        drop(a);
        let path = t.0.join("autosave.txj");
        let complete = fs::read(&path).unwrap();
        for end in boundary..complete.len() {
            fs::write(&path, &complete[..end]).unwrap();
            let loaded = DocumentStore::new(&t.0).load().unwrap();
            assert_eq!(loaded.document.revision(), 1);
            assert_eq!(loaded.discarded_journal_bytes, (end - boundary) as u64);
        }
        for i in boundary..complete.len() {
            let mut b = complete.clone();
            b[i] ^= 0x80;
            fs::write(&path, b).unwrap();
            assert_eq!(
                DocumentStore::new(&t.0).load().unwrap().document.revision(),
                1
            );
        }
        let mut b = complete.clone();
        b.extend(b"garbage after complete transaction");
        fs::write(&path, b).unwrap();
        let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
        assert!(a.discarded_bytes > 0);
        assert_eq!(a.document().revision(), 2);
        add(&mut a, 3);
        drop(a);
        assert_eq!(
            DocumentStore::new(&t.0).load().unwrap().document.revision(),
            3
        );
    }
    #[test]
    fn failed_append_does_not_publish_and_retry_does_not_duplicate() {
        for stage in 0..3 {
            let t = Temp::new();
            let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
            add(&mut a, 1);
            let before = a.document().snapshot();
            let cmd = command(2);
            let result = a.edit_with(1, 1, &cmd, |at| {
                if at == stage {
                    Err(std::io::Error::other("injected disk failure"))
                } else {
                    Ok(())
                }
            });
            assert!(result.is_err());
            assert_eq!(a.document().snapshot(), before);
            a.commit(1, &cmd).unwrap();
            drop(a);
            let loaded = DocumentStore::new(&t.0).load().unwrap();
            assert_eq!(loaded.document.revision(), 2);
            assert_eq!(loaded.document.scene().len(), 2);
        }
    }
    #[test]
    fn process_exit_during_append_or_compaction_preserves_transactions() {
        if let Ok(path) = std::env::var("THREEX_JOURNAL_CRASH") {
            let stage = std::env::var("THREEX_JOURNAL_STAGE")
                .unwrap()
                .parse::<u8>()
                .unwrap();
            let mut a = AutosaveDocument::open(DocumentStore::new(&path)).unwrap();
            add(&mut a, 1);
            if stage < 3 {
                let c = command(2);
                a.edit_with(1, 1, &c, |at| {
                    if at == stage {
                        std::process::exit(78)
                    }
                    Ok(())
                })
                .unwrap();
            } else {
                add(&mut a, 2);
                replace_with(&a.store, &a.document, |at| {
                    if at == stage - 3 {
                        std::process::exit(78)
                    }
                    Ok(())
                })
                .unwrap();
            }
            panic!("crash not reached");
        }
        for stage in 0..6 {
            let t = Temp::new();
            let status=std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact","journal::tests::process_exit_during_append_or_compaction_preserves_transactions"])
                .env("THREEX_JOURNAL_CRASH",&t.0).env("THREEX_JOURNAL_STAGE",stage.to_string()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().unwrap();
            assert_eq!(status.code(), Some(78));
            let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
            assert_eq!(a.document().revision(), if stage == 0 { 1 } else { 2 });
            add(&mut a, 3);
            drop(a);
            assert!(
                DocumentStore::new(&t.0)
                    .load()
                    .unwrap()
                    .document
                    .scene()
                    .object(3)
                    .is_some()
            );
        }
    }
    #[test]
    fn group_preserves_dependent_edits_undo_boundaries_and_single_sync() {
        let t = Temp::new();
        let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
        let create = command(1);
        let mut update = [0; 64];
        update[..4].copy_from_slice(&2u32.to_le_bytes());
        update[4..8].copy_from_slice(&1u32.to_le_bytes());
        update[8..12].copy_from_slice(&7f32.to_le_bytes());
        update[56..60].copy_from_slice(&1u32.to_le_bytes());
        let mut delete = create;
        delete[..4].copy_from_slice(&3u32.to_le_bytes());
        let mut syncs = 0;
        assert_eq!(
            a.group_with(0, &[&create, &update, &[], &delete], |stage| {
                if stage == 2 {
                    syncs += 1
                }
                Ok(())
            })
            .unwrap(),
            vec![1, 2, 2, 3]
        );
        assert_eq!(syncs, 1);
        assert!(a.document().scene().is_empty());
        a.undo(3).unwrap();
        assert_eq!(a.document().scene().object(1).unwrap().position[0], 7.);
        a.undo(4).unwrap();
        assert_eq!(a.document().scene().object(1).unwrap().position[0], 0.);
        a.undo(5).unwrap();
        assert!(a.document().scene().is_empty());
        a.redo(6).unwrap();
        let expected = a.document().snapshot();
        drop(a);
        assert_eq!(
            DocumentStore::new(&t.0).load().unwrap().document.snapshot(),
            expected
        );
        let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
        let size = a.valid_bytes;
        let mut syncs = 0;
        a.group_with(7, &[&[], &[]], |_| {
            syncs += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(syncs, 0);
        assert_eq!(a.valid_bytes, size);
        assert!(a.commit_group(7, &[&command(2), &command(1)]).is_err());
        assert_eq!(a.valid_bytes, size);
        assert!(a.document().scene().object(2).is_none());
        assert!(a.commit_group(7, &vec![&[][..]; 33]).is_err());
    }
    #[test]
    fn structural_group_tail_recovery_keeps_atomic_reparent_and_deleted_parent() {
        let t = Temp::new();
        let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
        let parent = command(90);
        let root = command(2);
        let child = command(1);
        let update = |id: u32, parent: u32| {
            let mut b = command(id);
            b[..4].copy_from_slice(&2u32.to_le_bytes());
            b[56..60].copy_from_slice(&1u32.to_le_bytes());
            b[60..64].copy_from_slice(&parent.to_le_bytes());
            b
        };
        let child_batch = [child, update(1, 90)].concat();
        a.commit_group(0, &[&parent, &root, &child_batch]).unwrap();
        a.save().unwrap();
        let boundary = a.valid_bytes as usize;
        let mut delete = parent;
        delete[..4].copy_from_slice(&3u32.to_le_bytes());
        let reparent = [delete, update(1, 2)].concat();
        let new_child = [command(3), update(3, 1)].concat();
        a.commit_group(3, &[&reparent, &new_child]).unwrap();
        drop(a);
        let store = DocumentStore::new(&t.0);
        let full = store.load().unwrap();
        assert_eq!(full.document.revision(), 5);
        assert_eq!(full.document.scene().object(3).unwrap().parent, 1);
        assert!(full.document.scene().object(90).is_none());
        let path = t.0.join("autosave.txj");
        let bytes = fs::read(&path).unwrap();
        let end = decode(&bytes, boundary, MAX_RECORD).unwrap().1;
        fs::write(&path, &bytes[..end + 3]).unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.document.revision(), 4);
        assert_eq!(loaded.document.scene().object(1).unwrap().parent, 2);
        assert!(loaded.document.scene().object(3).is_none());
        assert!(loaded.document.scene().object(90).is_none());
        let mut resumed = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
        resumed.undo(4).unwrap();
        assert_eq!(resumed.document().scene().object(1).unwrap().parent, 90);
        assert!(resumed.document().scene().object(90).is_some());
    }
    #[test]
    fn group_failed_sync_retry_and_every_truncation_keep_valid_prefix() {
        for stage in 0..3 {
            let t = Temp::new();
            let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
            let cmds = [command(1), command(2), command(3)];
            let refs = cmds.iter().map(|c| c.as_slice()).collect::<Vec<_>>();
            assert!(
                a.group_with(0, &refs, |at| if at == stage {
                    Err(std::io::Error::other("group IO failure"))
                } else {
                    Ok(())
                })
                .is_err()
            );
            assert_eq!(a.document().revision(), 0);
            assert!(a.document().scene().is_empty());
            a.commit_group(0, &refs).unwrap();
            drop(a);
            assert_eq!(
                DocumentStore::new(&t.0).load().unwrap().document.revision(),
                3
            );
        }
        let t = Temp::new();
        let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
        let base = a.valid_bytes as usize;
        let cmds = [command(1), command(2), command(3)];
        let refs = cmds.iter().map(|c| c.as_slice()).collect::<Vec<_>>();
        a.commit_group(0, &refs).unwrap();
        drop(a);
        let path = t.0.join("autosave.txj");
        let bytes = fs::read(&path).unwrap();
        let length = (bytes.len() - base) / 3;
        for end in base..=bytes.len() {
            fs::write(&path, &bytes[..end]).unwrap();
            let loaded = DocumentStore::new(&t.0).load().unwrap();
            assert_eq!(loaded.document.revision(), ((end - base) / length) as u64);
        }
        for record in 0..3 {
            let mut corrupt = bytes.clone();
            corrupt[base + record * length + 20] ^= 1;
            fs::write(&path, &corrupt).unwrap();
            let loaded = DocumentStore::new(&t.0).load().unwrap();
            assert_eq!(loaded.document.revision(), record as u64);
        }
    }
    #[test]
    fn group_process_exit_recovers_complete_prefix_and_releases_writer() {
        if let Ok(path) = std::env::var("THREEX_GROUP_CRASH") {
            let stage = std::env::var("THREEX_GROUP_STAGE")
                .unwrap()
                .parse::<u8>()
                .unwrap();
            let mut a = AutosaveDocument::open(DocumentStore::new(path)).unwrap();
            let cmds = [command(1), command(2), command(3), command(4)];
            let refs = cmds.iter().map(|c| c.as_slice()).collect::<Vec<_>>();
            a.group_with(0, &refs, |at| {
                if at == stage {
                    std::process::exit(79)
                }
                Ok(())
            })
            .unwrap();
            panic!("hook missed");
        }
        for stage in 0..3 {
            let t = Temp::new();
            let status=std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact","journal::tests::group_process_exit_recovers_complete_prefix_and_releases_writer"])
                .env("THREEX_GROUP_CRASH",&t.0).env("THREEX_GROUP_STAGE",stage.to_string()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().unwrap();
            assert_eq!(status.code(), Some(79));
            let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
            assert_eq!(a.document().revision(), if stage == 0 { 2 } else { 4 });
            add(&mut a, 5);
            drop(a);
            assert!(
                DocumentStore::new(&t.0)
                    .load()
                    .unwrap()
                    .document
                    .scene()
                    .object(5)
                    .is_some()
            );
        }
    }
    #[test]
    fn failed_compaction_refreshes_boundary_for_same_owner_retry() {
        for stage in 0..3 {
            let t = Temp::new();
            let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
            add(&mut a, 1);
            add(&mut a, 2);
            assert!(
                a.save_compact(|at| if at == stage {
                    Err(std::io::Error::other("injected compact failure"))
                } else {
                    Ok(())
                })
                .is_err()
            );
            add(&mut a, 3);
            let expected = a.document().snapshot();
            drop(a);
            assert_eq!(
                DocumentStore::new(&t.0).load().unwrap().document.snapshot(),
                expected
            );
        }
    }
    #[test]
    fn bounded_journal_and_checksummed_invalid_commands_preserve_document() {
        let t = Temp::new();
        let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
        add(&mut a, 1);
        let before = a.document().snapshot();
        let size = a.valid_bytes;
        a.valid_bytes = MAX_LOG;
        assert!(matches!(
            a.commit(1, &command(2)),
            Err(StorageError::JournalLimit)
        ));
        assert_eq!(a.document().snapshot(), before);
        a.valid_bytes = size;
        drop(a);
        let path = t.0.join("autosave.txj");
        let original = fs::read(&path).unwrap();
        let mut payload = vec![1];
        payload.extend(1u64.to_le_bytes());
        payload.extend(2u64.to_le_bytes());
        payload.extend(command(1));
        let mut bytes = original;
        bytes.extend(frame(&payload));
        fs::write(&path, bytes).unwrap();
        let loaded = DocumentStore::new(&t.0).load().unwrap();
        assert_eq!(loaded.document.snapshot(), before);
        assert!(loaded.discarded_journal_bytes > 0);
    }
    #[test]
    fn corrupt_anchor_falls_back_to_saved_generation_and_writer_restarts_safely() {
        let t = Temp::new();
        let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
        add(&mut a, 1);
        a.save().unwrap();
        add(&mut a, 2);
        drop(a);
        let path = t.0.join("autosave.txj");
        let mut b = fs::read(&path).unwrap();
        b[20] ^= 1;
        fs::write(&path, b).unwrap();
        let loaded = DocumentStore::new(&t.0).load().unwrap();
        assert_eq!(loaded.document.revision(), 1);
        assert!(loaded.recovered);
        let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
        add(&mut a, 3);
        drop(a);
        assert_eq!(
            DocumentStore::new(&t.0)
                .load()
                .unwrap()
                .document
                .scene()
                .len(),
            2
        );
        assert!(t.0.join("autosave.damaged").exists());
        let mut b = fs::read(&path).unwrap();
        b[7] = b'X';
        fs::write(&path, b).unwrap();
        assert!(matches!(
            DocumentStore::new(&t.0).load(),
            Err(StorageError::UnsupportedJournalVersion)
        ));
        assert!(matches!(
            AutosaveDocument::open(DocumentStore::new(&t.0)),
            Err(StorageError::UnsupportedJournalVersion)
        ));
    }
    #[test]
    fn conflicts_invalid_records_noops_and_writer_ownership_are_safe() {
        let t = Temp::new();
        let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
        add(&mut a, 1);
        let size = a.valid_bytes;
        assert!(matches!(
            a.commit(0, &command(2)),
            Err(StorageError::Edit(_))
        ));
        assert!(a.commit(1, &command(1)).is_err());
        a.commit(1, &[]).unwrap();
        assert_eq!(a.valid_bytes, size);
        assert!(matches!(
            AutosaveDocument::open(DocumentStore::new(&t.0)),
            Err(StorageError::Busy)
        ));
        assert!(matches!(
            DocumentStore::new(&t.0).save(a.document()),
            Err(StorageError::Busy)
        ));
        drop(a);
        assert!(matches!(
            DocumentStore::new(&t.0).save(&Document::default()),
            Err(StorageError::JournalActive)
        ));
        // Correct CRC with a revision gap must still stop at the valid prefix.
        let mut payload = vec![1];
        payload.extend(99u64.to_le_bytes());
        payload.extend(100u64.to_le_bytes());
        payload.extend(command(2));
        OpenOptions::new()
            .append(true)
            .open(t.0.join("autosave.txj"))
            .unwrap()
            .write_all(&frame(&payload))
            .unwrap();
        let loaded = DocumentStore::new(&t.0).load().unwrap();
        assert_eq!(loaded.document.revision(), 1);
        assert!(loaded.discarded_journal_bytes > 0);
    }
    #[test]
    fn retained_bare_prefix_retries_after_write_failure_and_rejects_stale_before_io() {
        fn prepare(a: &AutosaveDocument) -> threex_core::PreparedGroup {
            let mut builder = a.document().commit_group_builder(0).unwrap();
            for i in 0..4 {
                builder.push(i, &command(i as u32 + 1)).unwrap();
            }
            builder.finish()
        }
        for stage in 0..3 {
            let t = Temp::new();
            let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
            let group = prepare(&a);
            assert!(
                a.append_prepared_commits_with(group, |at| if at == stage {
                    Err(std::io::Error::other("injected append failure"))
                } else {
                    Ok(())
                })
                .is_err()
            );
            assert_eq!(a.document().revision(), 0);
            assert!(a.document().scene().is_empty());
            let group = prepare(&a);
            a.append_prepared_commits(group).unwrap();
            drop(a);
            let loaded = DocumentStore::new(&t.0).load().unwrap();
            assert_eq!(loaded.document.revision(), 4);
            assert_eq!(loaded.journal_transactions, 4);
        }
        let t = Temp::new();
        let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
        let stale = prepare(&a);
        add(&mut a, 99);
        let before = fs::read(t.0.join("autosave.txj")).unwrap();
        assert!(matches!(
            a.append_prepared_commits_with(stale, |_| panic!("stale prefix performed IO")),
            Err(StorageError::Edit(
                threex_core::DocumentError::RevisionConflict { .. }
            ))
        ));
        assert_eq!(fs::read(t.0.join("autosave.txj")).unwrap(), before);
    }
    #[test]
    fn content_hash_survives_journal_compaction_and_corrupt_tail_recovery() {
        let t = Temp::new();
        let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
        add(&mut a, 1);
        let saved = a.save().unwrap();
        let original = a.document().content_hash();
        assert_eq!(saved.content_hash, original);
        add(&mut a, 2);
        let unsaved = a.document().content_hash();
        assert_ne!(unsaved, original);
        drop(a);
        assert_eq!(
            DocumentStore::new(&t.0)
                .load()
                .unwrap()
                .document
                .content_hash(),
            unsaved
        );
        let path = t.0.join("autosave.txj");
        let mut bytes = fs::read(&path).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        fs::write(&path, bytes).unwrap();
        let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
        assert_eq!(a.document().content_hash(), original);
        add(&mut a, 3);
        let repaired = a.document().content_hash();
        assert_eq!(a.save().unwrap().content_hash, repaired);
        drop(a);
        assert_eq!(
            DocumentStore::new(&t.0)
                .load()
                .unwrap()
                .document
                .content_hash(),
            repaired
        );
    }
    #[test]
    fn closed_session_survives_failed_compaction_and_append_resume() {
        for stage in 0..3 {
            let t = Temp::new();
            let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
            let session = threex_core::SessionId::from_bytes([94; 16]).unwrap();
            let first = ProtocolRequest {
                protocol_version: 1,
                document_id: a.document().document_id().unwrap(),
                session_id: session,
                sequence: 1,
                action: ProtocolAction::Commit {
                    expected_revision: 0,
                    commands: command(1).to_vec(),
                },
            };
            a.request(&first).unwrap();
            let close = ProtocolRequest {
                sequence: 2,
                action: ProtocolAction::EndSession {
                    expected_revision: 1,
                },
                ..first.clone()
            };
            assert!(
                a.request_with(&close, |at| if at == stage {
                    Err(std::io::Error::other("close append failure"))
                } else {
                    Ok(())
                })
                .is_err()
            );
            assert_eq!(
                a.document().session_status(session),
                Some(threex_core::SessionStatus::Active { sequence: 1 })
            );
            a.request(&close).unwrap();
            assert!(
                a.save_compact(|at| if at == stage {
                    Err(std::io::Error::other("close compaction failure"))
                } else {
                    Ok(())
                })
                .is_err()
            );
            add(&mut a, 2);
            drop(a);
            let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
            assert_eq!(
                a.document().session_status(session),
                Some(threex_core::SessionStatus::Closed { sequence: 2 })
            );
            assert!(a.request(&first).unwrap().replayed);
            assert!(a.request(&close).unwrap().replayed);
            assert_eq!(a.document().scene().len(), 2);
        }
    }
    #[test]
    fn rejected_outcomes_survive_failed_sync_compaction_and_saved_metadata_fallback() {
        for stage in 0..3 {
            let t = Temp::new();
            let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
            let bad = ProtocolRequest {
                protocol_version: 1,
                document_id: a.document().document_id().unwrap(),
                session_id: threex_core::SessionId::from_bytes([115; 16]).unwrap(),
                sequence: 1,
                action: ProtocolAction::Undo {
                    expected_revision: 0,
                },
            };
            assert!(matches!(
                a.request_with(&bad, |at| if at == stage {
                    Err(std::io::Error::other("injected rejection IO failure"))
                } else {
                    Ok(())
                }),
                Err(StorageError::Io(_))
            ));
            assert_eq!(a.document().session_sequence(bad.session_id), None);
            assert!(matches!(
                a.request(&bad),
                Err(StorageError::Rejected(ProtocolFailure {
                    replayed: false,
                    ..
                }))
            ));
            assert!(
                a.save_compact(|at| if at == stage {
                    Err(std::io::Error::other("injected rejection compact failure"))
                } else {
                    Ok(())
                })
                .is_err()
            );
            add(&mut a, 1);
            drop(a);
            let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
            assert!(matches!(
                a.request(&bad),
                Err(StorageError::Rejected(ProtocolFailure {
                    error: threex_core::DocumentError::NothingToUndo,
                    revision: 0,
                    replayed: true
                }))
            ));
            assert_eq!(a.document().scene().len(), 1);
        }
        let t = Temp::new();
        let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
        let base = a.valid_bytes;
        let bad = ProtocolRequest {
            protocol_version: 1,
            document_id: a.document().document_id().unwrap(),
            session_id: threex_core::SessionId::from_bytes([116; 16]).unwrap(),
            sequence: 1,
            action: ProtocolAction::Undo {
                expected_revision: 0,
            },
        };
        assert!(matches!(a.request(&bad), Err(StorageError::Rejected(_))));
        a.store
            .save_locked(PreparedSave::capture(a.document()).unwrap(), |_| Ok(()))
            .unwrap();
        drop(a);
        OpenOptions::new()
            .write(true)
            .open(t.0.join("autosave.txj"))
            .unwrap()
            .set_len(base)
            .unwrap();
        let mut a = AutosaveDocument::open(DocumentStore::new(&t.0)).unwrap();
        assert!(matches!(
            a.request(&bad),
            Err(StorageError::Rejected(ProtocolFailure {
                replayed: true,
                ..
            }))
        ));
    }
}

#[cfg(test)]
mod request_fault_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    fn command() -> Vec<u8> {
        let mut b = vec![0; 64];
        b[..4].copy_from_slice(&1u32.to_le_bytes());
        b[4..8].copy_from_slice(&1u32.to_le_bytes());
        b
    }
    #[test]
    fn partial_texture_edits_recover_large_scene_and_replay_once() {
        use std::sync::Arc;
        use threex_core::texture_mips::{
            MipDescriptor, MipLayout, TextureEdit, TextureMaterial, TextureScene, TexturedMesh,
            TexturedVertex, texture_scene_command,
        };
        let material = |color: [u8; 4]| {
            Arc::new(TextureMaterial {
                source: [color[0]; 32],
                layout: MipLayout::new(
                    [1, 1],
                    &[MipDescriptor {
                        offset: 0,
                        hash: threex_core::asset_pages::page_hash(&color),
                    }],
                    4,
                )
                .unwrap(),
                coarse: color.to_vec(),
            })
        };
        let vertex = TexturedVertex {
            position: [0., 0., 0.5],
            uv: [0., 0.],
        };
        let mesh = Arc::new(TexturedMesh {
            material: 0,
            vertices: [vertex; 3].into(),
            indices: [0, 1, 2].into(),
        });
        let large_mesh = Arc::new(TexturedMesh {
            vertices: vec![vertex; 16_384].into(),
            ..(*mesh).clone()
        });
        let initial = TextureScene {
            materials: vec![material([1, 2, 3, 255]), material([4, 5, 6, 255])],
            meshes: vec![large_mesh, mesh.clone()],
        };
        let replacement = texture_scene_command(&initial).unwrap();
        assert!(replacement.len() > 256 * 1024);
        let mut doc = threex_core::Document::default();
        doc.set_textures(initial.clone()).unwrap();
        assert_eq!(
            doc.commit(1, &replacement),
            Err(threex_core::DocumentError::CommandTooLarge)
        );
        assert!(
            doc.commit(1, &TextureEdit::RemoveMaterial(0).command())
                .is_err()
        );
        assert_eq!(doc.revision(), 1);

        let temp = crate::tests::Temp::new();
        let store = || DocumentStore::new(&temp.0);
        store().save(&doc).unwrap();
        let mut owner = AutosaveDocument::open(store()).unwrap();
        let document_id = owner.document().document_id().unwrap();
        let request = |sequence, action| ProtocolRequest {
            protocol_version: 1,
            document_id,
            session_id: threex_core::SessionId::from_bytes([63; 16]).unwrap(),
            sequence,
            action,
        };
        let change_color = material([9, 8, 7, 255]);
        let change_uv = Arc::new(TexturedMesh {
            material: 1,
            vertices: [TexturedVertex {
                uv: [0.25, 0.75],
                ..vertex
            }; 3]
                .into(),
            ..(*mesh).clone()
        });
        let commands = [
            TextureEdit::ReplaceMaterial(1, change_color.clone()).command(),
            TextureEdit::ReplaceMesh(1, change_uv.clone()).command(),
        ];
        assert!(commands.iter().all(|cmd| cmd.len() < 256));
        let [first, second]: [ProtocolRequest; 2] = commands
            .into_iter()
            .enumerate()
            .map(|(i, commands)| {
                request(
                    i as u64 + 1,
                    ProtocolAction::Commit {
                        expected_revision: i as u64 + 1,
                        commands,
                    },
                )
            })
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        let preserved = owner.document().textures().meshes[0].clone();
        owner
            .request_group_with(&[&first, &second], |_| Ok(()))
            .unwrap();
        assert!(Arc::ptr_eq(
            &preserved,
            &owner.document().textures().meshes[0]
        ));
        let expected = owner.document().textures().clone();
        drop(owner);
        OpenOptions::new()
            .append(true)
            .open(temp.0.join("autosave.txj"))
            .unwrap()
            .write_all(&[3, 0])
            .unwrap();
        assert_eq!(store().load().unwrap().discarded_journal_bytes, 2);
        let mut owner = AutosaveDocument::open(store()).unwrap();
        assert_eq!(owner.document().textures(), &expected);
        assert!(owner.request(&first).unwrap().replayed);
        assert!(owner.request(&second).unwrap().replayed);
        assert_eq!(owner.document().revision(), 3);
        owner
            .request(&request(
                3,
                ProtocolAction::Undo {
                    expected_revision: 3,
                },
            ))
            .unwrap();
        owner
            .request(&request(
                4,
                ProtocolAction::Undo {
                    expected_revision: 4,
                },
            ))
            .unwrap();
        assert_eq!(**owner.document().textures(), initial);
        owner.save().unwrap();
        drop(owner);

        let mut owner = AutosaveDocument::open(store()).unwrap();
        assert!(owner.request(&second).unwrap().replayed);
        owner
            .request(&request(
                5,
                ProtocolAction::Redo {
                    expected_revision: 5,
                },
            ))
            .unwrap();
        owner
            .request(&request(
                6,
                ProtocolAction::Redo {
                    expected_revision: 6,
                },
            ))
            .unwrap();
        assert_eq!(owner.document().textures(), &expected);

        let remove_mesh = TextureEdit::RemoveMesh(1).command();
        let remove_material = TextureEdit::RemoveMaterial(1).command();
        owner
            .commit_group(7, &[&remove_mesh, &remove_material])
            .unwrap();
        assert_eq!(owner.document().textures().meshes.len(), 1);
        assert_eq!(owner.document().textures().materials.len(), 1);
        owner.undo(9).unwrap();
        owner.undo(10).unwrap();
        assert_eq!(owner.document().textures(), &expected);
    }

    #[test]
    fn texture_import_survives_process_exit_before_save_and_replay() {
        use threex_core::texture_mips::{
            MipDescriptor, MipLayout, TextureMaterial, TextureScene, TexturedMesh, TexturedVertex,
            texture_scene_command,
        };
        let scene = |u| {
            let coarse = vec![21, 87, 44, 255];
            TextureScene {
                materials: vec![
                    TextureMaterial {
                        source: [1; 32],
                        layout: MipLayout::new(
                            [1, 1],
                            &[MipDescriptor {
                                offset: 0,
                                hash: threex_core::asset_pages::page_hash(&coarse),
                            }],
                            4,
                        )
                        .unwrap(),
                        coarse,
                    }
                    .into(),
                ],
                meshes: vec![
                    TexturedMesh {
                        material: 0,
                        vertices: [[0., 0.], [1., 0.], [0., 1.]]
                            .map(|[x, y]| TexturedVertex {
                                position: [x, y, 0.5],
                                uv: [u * x, y],
                            })
                            .into(),
                        indices: [0, 1, 2].into(),
                    }
                    .into(),
                ],
            }
        };
        let request = |owner: &AutosaveDocument, sequence, action| ProtocolRequest {
            protocol_version: 1,
            document_id: owner.document().document_id().unwrap(),
            session_id: threex_core::SessionId::from_bytes([62; 16]).unwrap(),
            sequence,
            action,
        };
        let import = || ProtocolAction::Commit {
            expected_revision: 0,
            commands: texture_scene_command(&scene(1.)).unwrap(),
        };
        let edit = || ProtocolAction::Commit {
            expected_revision: 1,
            commands: texture_scene_command(&scene(0.5)).unwrap(),
        };
        if let Ok(path) = std::env::var("THREEX_MIP_IMPORT_CRASH") {
            let mut owner = AutosaveDocument::open(DocumentStore::new(path)).unwrap();
            owner.request(&request(&owner, 1, import())).unwrap();
            let edit = request(&owner, 2, edit());
            owner
                .request_with(&edit, |stage| {
                    if stage == 1 {
                        std::process::exit(81);
                    }
                    Ok(())
                })
                .unwrap();
            panic!("journal crash hook was not called");
        }

        let temp = crate::tests::Temp::new();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "journal::request_fault_tests::texture_import_survives_process_exit_before_save_and_replay"])
            .env("THREEX_MIP_IMPORT_CRASH", &temp.0)
            .stdout(std::process::Stdio::null())
            .status().unwrap();
        assert_eq!(status.code(), Some(81));
        let store = || DocumentStore::new(&temp.0);
        // Append an incomplete frame after the flushed edit.
        OpenOptions::new()
            .append(true)
            .open(temp.0.join("autosave.txj"))
            .unwrap()
            .write_all(&[2, 0, 0])
            .unwrap();
        let recovered = store().load().unwrap();
        assert_eq!(recovered.discarded_journal_bytes, 3);
        assert_eq!(recovered.document.revision(), 2);
        assert_eq!(**recovered.document.textures(), scene(0.5));

        let mut owner = AutosaveDocument::open(store()).unwrap();
        let resend = request(&owner, 2, edit());
        assert!(
            owner
                .request(&request(&owner, 1, import()))
                .unwrap()
                .replayed
        );
        assert!(owner.request(&resend).unwrap().replayed);
        assert_eq!(owner.document().revision(), 2);
        owner
            .request(&request(
                &owner,
                3,
                ProtocolAction::Undo {
                    expected_revision: 2,
                },
            ))
            .unwrap();
        assert_eq!(**owner.document().textures(), scene(1.));
        owner
            .request(&request(
                &owner,
                4,
                ProtocolAction::Undo {
                    expected_revision: 3,
                },
            ))
            .unwrap();
        assert!(owner.document().textures().materials.is_empty());
        owner.save().unwrap();
        drop(owner);

        let mut owner = AutosaveDocument::open(store()).unwrap();
        assert!(owner.request(&resend).unwrap().replayed);
        assert_eq!(owner.document().revision(), 4);
        assert!(owner.document().textures().materials.is_empty());
        owner
            .request(&request(
                &owner,
                5,
                ProtocolAction::Redo {
                    expected_revision: 4,
                },
            ))
            .unwrap();
        assert_eq!(**owner.document().textures(), scene(1.));
        owner
            .request(&request(
                &owner,
                6,
                ProtocolAction::Redo {
                    expected_revision: 5,
                },
            ))
            .unwrap();
        assert_eq!(**owner.document().textures(), scene(0.5));
        assert_eq!(owner.document().revision(), 6);
        let remove = request(
            &owner,
            7,
            ProtocolAction::Commit {
                expected_revision: 6,
                commands: texture_scene_command(&TextureScene::default()).unwrap(),
            },
        );
        let restore = request(
            &owner,
            8,
            ProtocolAction::Commit {
                expected_revision: 7,
                commands: texture_scene_command(&scene(1.)).unwrap(),
            },
        );
        let receipts = owner
            .request_group_with(&[&remove, &restore], |_| Ok(()))
            .unwrap();
        assert_eq!(
            receipts.iter().map(|r| r.revision).collect::<Vec<_>>(),
            [7, 8]
        );
        drop(owner);
        let mut owner = AutosaveDocument::open(store()).unwrap();
        assert!(owner.request(&restore).unwrap().replayed);
        assert_eq!(owner.document().revision(), 8);
        assert_eq!(**owner.document().textures(), scene(1.));
    }

    #[test]
    fn request_process_exit_and_every_truncated_suffix_are_atomic() {
        if let Ok(path) = std::env::var("THREEX_REQUEST_CRASH") {
            let stage = std::env::var("THREEX_REQUEST_STAGE")
                .unwrap()
                .parse::<u8>()
                .unwrap();
            let mut a = AutosaveDocument::open(DocumentStore::new(&path)).unwrap();
            let request = ProtocolRequest {
                protocol_version: 1,
                document_id: a.document().document_id().unwrap(),
                session_id: threex_core::SessionId::from_bytes([1; 16]).unwrap(),
                sequence: 1,
                action: ProtocolAction::Commit {
                    expected_revision: 0,
                    commands: command(),
                },
            };
            a.request_with(&request, |at| {
                if at == stage {
                    std::process::exit(80)
                }
                Ok(())
            })
            .unwrap();
            panic!("missed crash");
        }
        for stage in 0..3 {
            let p = std::env::temp_dir().join(format!(
                "threex-request-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let status=std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact","journal::request_fault_tests::request_process_exit_and_every_truncated_suffix_are_atomic"])
                .env("THREEX_REQUEST_CRASH",&p).env("THREEX_REQUEST_STAGE",stage.to_string()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().unwrap();
            assert_eq!(status.code(), Some(80));
            let mut a = AutosaveDocument::open(DocumentStore::new(&p)).unwrap();
            let r = ProtocolRequest {
                protocol_version: 1,
                document_id: a.document().document_id().unwrap(),
                session_id: threex_core::SessionId::from_bytes([1; 16]).unwrap(),
                sequence: 1,
                action: ProtocolAction::Commit {
                    expected_revision: 0,
                    commands: command(),
                },
            };
            let receipt = a.request(&r).unwrap();
            assert_eq!(receipt.replayed, stage != 0);
            assert_eq!(a.document().revision(), 1);
            a.save().unwrap();
            drop(a);
            let mut a = AutosaveDocument::open(DocumentStore::new(&p)).unwrap();
            assert!(a.request(&r).unwrap().replayed);
            drop(a);
            fs::remove_dir_all(p).unwrap();
        }
        let p = std::env::temp_dir().join(format!("threex-request-tail-{}", std::process::id()));
        let mut a = AutosaveDocument::open(DocumentStore::new(&p)).unwrap();
        let boundary = a.valid_bytes as usize;
        let r = ProtocolRequest {
            protocol_version: 1,
            document_id: a.document().document_id().unwrap(),
            session_id: threex_core::SessionId::from_bytes([2; 16]).unwrap(),
            sequence: 1,
            action: ProtocolAction::Commit {
                expected_revision: 0,
                commands: command(),
            },
        };
        a.request(&r).unwrap();
        drop(a);
        let path = p.join("autosave.txj");
        let bytes = fs::read(&path).unwrap();
        for end in boundary..bytes.len() {
            fs::write(&path, &bytes[..end]).unwrap();
            let d = DocumentStore::new(&p).load().unwrap().document;
            assert_eq!(d.revision(), 0);
            assert_eq!(d.request_generation(), 0);
        }
        fs::write(&path, &bytes).unwrap();
        let mut a = AutosaveDocument::open(DocumentStore::new(&p)).unwrap();
        assert!(a.request(&r).unwrap().replayed);
        drop(a);
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn noop_receipt_saved_before_interrupted_compaction_is_not_lost() {
        let p = std::env::temp_dir().join(format!("threex-noop-receipt-{}", std::process::id()));
        let mut a = AutosaveDocument::open(DocumentStore::new(&p)).unwrap();
        let base = a.valid_bytes;
        let r = ProtocolRequest {
            protocol_version: 1,
            document_id: a.document().document_id().unwrap(),
            session_id: threex_core::SessionId::from_bytes([3; 16]).unwrap(),
            sequence: 1,
            action: ProtocolAction::Commit {
                expected_revision: 0,
                commands: vec![],
            },
        };
        a.request(&r).unwrap();
        a.store
            .save_locked(PreparedSave::capture(a.document()).unwrap(), |_| Ok(()))
            .unwrap();
        drop(a);
        let f = OpenOptions::new()
            .write(true)
            .open(p.join("autosave.txj"))
            .unwrap();
        f.set_len(base).unwrap();
        drop(f);
        let mut a = AutosaveDocument::open(DocumentStore::new(&p)).unwrap();
        assert!(a.request(&r).unwrap().replayed);
        assert_eq!(a.document().revision(), 0);
        drop(a);
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn noop_group_receipts_survive_compaction_failure_and_append_retry() {
        for stage in 0..3 {
            let p = std::env::temp_dir().join(format!(
                "threex-noop-group-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let mut a = AutosaveDocument::open(DocumentStore::new(&p)).unwrap();
            let requests = (1..=4)
                .map(|sequence| ProtocolRequest {
                    protocol_version: 1,
                    document_id: a.document().document_id().unwrap(),
                    session_id: threex_core::SessionId::from_bytes([31; 16]).unwrap(),
                    sequence,
                    action: ProtocolAction::Commit {
                        expected_revision: 0,
                        commands: vec![],
                    },
                })
                .collect::<Vec<_>>();
            a.request_group(&requests.iter().collect::<Vec<_>>())
                .unwrap();
            assert!(
                a.save_compact(|at| if at == stage {
                    Err(std::io::Error::other("injected compaction failure"))
                } else {
                    Ok(())
                })
                .is_err()
            );
            let extra = ProtocolRequest {
                sequence: 5,
                ..requests[0].clone()
            };
            a.request_group(&[&extra]).unwrap();
            drop(a);
            let mut a = AutosaveDocument::open(DocumentStore::new(&p)).unwrap();
            assert!(
                a.request_group(
                    &requests
                        .iter()
                        .chain(std::iter::once(&extra))
                        .collect::<Vec<_>>()
                )
                .unwrap()
                .iter()
                .all(|r| r.replayed)
            );
            assert_eq!(a.document().revision(), 0);
            assert_eq!(a.document().session_sequence(extra.session_id), Some(5));
            drop(a);
            fs::remove_dir_all(p).unwrap();
        }
    }
    #[test]
    fn stale_prepared_worker_prefix_is_rejected_before_journal_io() {
        let p = std::env::temp_dir().join(format!(
            "threex-stale-prefix-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut a = AutosaveDocument::open(DocumentStore::new(&p)).unwrap();
        let first = ProtocolRequest {
            protocol_version: 1,
            document_id: a.document().document_id().unwrap(),
            session_id: threex_core::SessionId::from_bytes([53; 16]).unwrap(),
            sequence: 1,
            action: ProtocolAction::Commit {
                expected_revision: 0,
                commands: command(),
            },
        };
        let mut builder = a.document().request_group_builder().unwrap();
        crate::protocol::push_protocol_candidate(&mut builder, &first).unwrap();
        let prepared = builder.finish();
        let noop = ProtocolRequest {
            session_id: threex_core::SessionId::from_bytes([54; 16]).unwrap(),
            action: ProtocolAction::Commit {
                expected_revision: 0,
                commands: vec![],
            },
            ..first
        };
        a.request(&noop).unwrap();
        let before = fs::read(p.join("autosave.txj")).unwrap();
        assert!(matches!(
            a.append_prepared_requests_with(prepared, |_| panic!("stale prefix wrote journal")),
            Err(StorageError::Request(threex_core::RequestError::Expired))
        ));
        assert_eq!(fs::read(p.join("autosave.txj")).unwrap(), before);
        assert_eq!(a.document().revision(), 0);
        drop(a);
        fs::remove_dir_all(p).unwrap();
    }
}
