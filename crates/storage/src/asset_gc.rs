//! Mark complete revisions before sweeping unreferenced content-addressed pages.
use crate::{
    asset_pages::PageReadError,
    asset_revision::{AssetRevisionStore, MANIFEST, TOMBSTONE, hex},
};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{self, Read},
    path::Path,
};
use threex_core::{
    AssetId, AssetRef,
    asset_pages::{AssetPageError, page_hash},
    hierarchy_asset::{HEADER_BYTES, HierarchyManifest},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AssetGcReport {
    pub revisions: usize,
    pub pages: usize,
}

/// A shared lock held by a reader or an external job that still needs this revision.
pub struct AssetRevisionLease {
    _lock: File,
}

fn lock(path: &Path, shared: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    match if shared {
        file.try_lock_shared()
    } else {
        file.try_lock()
    } {
        Ok(()) => Ok(file),
        Err(fs::TryLockError::WouldBlock) => Err(io::ErrorKind::WouldBlock.into()),
        Err(fs::TryLockError::Error(error)) => Err(error),
    }
}

pub(crate) fn publication_lock(root: &Path) -> io::Result<File> {
    fs::create_dir_all(root)?;
    lock(&root.join(".revision-lock"), true)
}

fn lease_path(root: &Path, revision: &str) -> io::Result<std::path::PathBuf> {
    let leases = root.join(".leases");
    fs::create_dir_all(&leases)?;
    Ok(leases.join(revision))
}

pub(crate) fn lease_revision_path(path: &Path) -> io::Result<AssetRevisionLease> {
    let root = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or(io::ErrorKind::InvalidInput)?;
    let _gate = lock(&root.join(".revision-lock"), true)?;
    Ok(AssetRevisionLease {
        _lock: lock(&lease_path(root, name)?, true)?,
    })
}

fn is_hash(name: &str, length: usize) -> bool {
    name.len() == length
        && name
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl AssetRevisionStore {
    /// Pin a revision while an external job can refer to it. Readers pin automatically.
    pub fn lease(&self, reference: AssetRef) -> io::Result<AssetRevisionLease> {
        fs::create_dir_all(&self.root)?;
        lease_revision_path(&self.path(reference))
    }

    pub(crate) fn collect(
        &self,
        retained: &BTreeSet<AssetRef>,
    ) -> Result<AssetGcReport, PageReadError> {
        if !self.root.exists() {
            return Ok(AssetGcReport::default());
        }
        let _gate = lock(&self.root.join(".revision-lock"), false)?;
        let protected_paths: std::collections::BTreeMap<_, _> = retained
            .iter()
            .map(|&reference| (self.path(reference), reference))
            .collect();
        let mut live_pages = BTreeSet::new();
        let mut dead = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some((id, revision)) = name.split_once('-') else {
                continue;
            };
            if !is_hash(id, 32) || revision.parse::<u64>().is_err() {
                continue;
            }
            let path = entry.path();
            let marker = path.join(MANIFEST);
            let mut file = match File::open(&marker) {
                Ok(file) => file,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            let mut header = [0; HEADER_BYTES];
            file.read_exact(&mut header)?;
            let len = HierarchyManifest::encoded_len(&header)?;
            if file.metadata()?.len() != len as u64 {
                return Err(AssetPageError::Length.into());
            }
            let mut bytes = vec![0; len];
            bytes[..HEADER_BYTES].copy_from_slice(&header);
            file.read_exact(&mut bytes[HEADER_BYTES..])?;
            let id = AssetId::from_bytes(header[8..24].try_into().unwrap())
                .ok_or(AssetPageError::Format)?;
            let revision = u64::from_le_bytes(header[24..32].try_into().unwrap());
            let reference =
                AssetRef::new(id, revision, page_hash(&bytes)).ok_or(AssetPageError::Format)?;
            if self.path(reference) != path
                || protected_paths
                    .get(&path)
                    .is_some_and(|&expected| expected != reference)
            {
                return Err(AssetPageError::Format.into());
            }
            let manifest = HierarchyManifest::decode(&bytes, reference)?;
            if !retained.contains(&reference) {
                match lock(&lease_path(&self.root, name)?, false) {
                    Ok(lease) => {
                        dead.push((path, marker, lease));
                        continue;
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                    Err(error) => return Err(error.into()),
                }
            }
            for id in 0..manifest.hierarchy().nodes().len() as u32 {
                live_pages.insert(hex(&manifest.page(id).unwrap().hash));
            }
        }
        let mut report = AssetGcReport::default();
        for (path, marker, _lease) in dead {
            fs::rename(marker, path.join(TOMBSTONE))?;
            File::open(&path)?.sync_all()?;
            report.revisions += 1;
        }
        let pages = self.root.join("pages");
        if pages.exists() {
            for entry in fs::read_dir(&pages)? {
                let entry = entry?;
                let name = entry.file_name();
                if entry.file_type()?.is_file()
                    && name
                        .to_str()
                        .is_some_and(|name| is_hash(name, 64) && !live_pages.contains(name))
                {
                    fs::remove_file(entry.path())?;
                    report.pages += 1;
                }
            }
            File::open(pages)?.sync_all()?;
        }
        Ok(report)
    }
}
