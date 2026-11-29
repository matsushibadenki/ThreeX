//! Resumable per-page analysis and OBJ export for immutable geometry assets.
use crate::asset_pages::{AssetReader, PageReadError};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};
use threex_core::{AssetRef, asset_pages::ValidatedPage};

/// Checkpoints for the native process-crash smoke test.
#[cfg(feature = "batch-crash-smoke")]
#[doc(hidden)]
pub mod crash_smoke {
    use std::{path::Path, sync::OnceLock};

    type Observer = fn(&str, u32, &Path);
    static OBSERVER: OnceLock<Observer> = OnceLock::new();

    pub fn install(observer: Observer) {
        assert!(OBSERVER.set(observer).is_ok());
    }

    pub(super) fn observer() -> Option<Observer> {
        OBSERVER.get().copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BatchMode {
    Analyze,
    ExportObj,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BatchProgress {
    pub completed_pages: usize,
    pub total_pages: usize,
    pub vertices: u64,
    pub triangles: u64,
    pub area: f64,
    pub complete: bool,
}

#[derive(Debug)]
pub enum BatchError {
    Io(io::Error),
    Source(PageReadError),
    IncompatibleOutput,
    MemoryBudget { required: u64 },
    Busy,
}

impl From<io::Error> for BatchError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

enum Restore {
    Restored,
    Missing,
    Corrupt,
}

pub struct AssetBatch {
    source: AssetReader,
    output: PathBuf,
    mode: BatchMode,
    memory_limit: u64,
    cursor: usize,
    progress: BatchProgress,
    _lock: File,
}

impl AssetBatch {
    /// Admit bounded metadata before allocation, then enforce the per-page limit.
    pub fn open_path(
        path: &Path,
        reference: AssetRef,
        output: impl Into<PathBuf>,
        mode: BatchMode,
        memory_limit: u64,
    ) -> Result<Self, BatchError> {
        let mut rejected = None;
        let reader = AssetReader::open_checked(path, reference, |size| {
            // Decoding may hold encoded metadata and multiple tree/descriptor
            // representations at once, including allocator capacity.
            let required = size as u64 * 8 + SCRATCH;
            if required > memory_limit {
                rejected = Some(required);
                return Err(threex_core::asset_pages::AssetPageError::Limit.into());
            }
            Ok(())
        })
        .map_err(|error| {
            rejected.map_or(BatchError::Source(error), |required| {
                BatchError::MemoryBudget { required }
            })
        })?;
        Self::open(reader, output, mode, memory_limit)
    }

    /// Bind an existing bounded reader, including its immutable revision lease.
    /// The budget accounts for retained metadata, page decode and export scratch.
    pub fn open(
        source: AssetReader,
        output: impl Into<PathBuf>,
        mode: BatchMode,
        memory_limit: u64,
    ) -> Result<Self, BatchError> {
        if source.manifest().decoded_bytes() + SCRATCH > memory_limit {
            return Err(BatchError::MemoryBudget {
                required: source.manifest().decoded_bytes() + SCRATCH,
            });
        }
        let output = output.into();
        fs::create_dir_all(&output)?;
        // Persist the new output directory before creating commit points inside it.
        let parent = output
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        File::open(parent)?.sync_all()?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(output.join(".batch-lock"))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => return Err(BatchError::Busy),
            Err(fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        let mut batch = Self {
            source,
            output,
            mode,
            memory_limit,
            cursor: 0,
            progress: BatchProgress::default(),
            _lock: lock,
        };
        batch.bind_output()?;
        batch.reclaim_staged_files()?;
        batch.progress.total_pages = (0..batch.source.manifest().page_count())
            .filter(|&i| batch.is_leaf(i))
            .count();
        while matches!(batch.restore_next(false)?, Restore::Restored) {}
        File::open(&batch.output)?.sync_all()?;
        batch.progress.complete = batch.progress.completed_pages == batch.progress.total_pages;
        Ok(batch)
    }

    pub fn progress(&self) -> BatchProgress {
        self.progress
    }

    /// Process at most `max_pages` new pages, checking cancellation between pages.
    /// Each committed page is immediately reflected in progress and durable on disk.
    pub fn run(
        &mut self,
        max_pages: usize,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<BatchProgress, BatchError> {
        let mut processed = 0;
        while processed < max_pages && !cancelled() {
            let replace = match self.restore_next(true)? {
                Restore::Restored => continue,
                Restore::Missing => false,
                Restore::Corrupt => true,
            };
            let Some(id) = self.next_leaf() else { break };
            let descriptor = self.source.manifest().page(id).unwrap();
            let decoded = descriptor
                .decoded_size()
                .map_err(|e| BatchError::Source(e.into()))? as u64;
            // Allow input plus decoded storage, buffer conversions and decoder scratch.
            let required = self.source.manifest().decoded_bytes()
                + 2 * descriptor.length
                + 2 * decoded
                + SCRATCH;
            if required > self.memory_limit {
                return Err(BatchError::MemoryBudget { required });
            }
            let page = self.source.read_page(id).map_err(BatchError::Source)?;
            let area = page_area(&page);
            let mut file = stage(&self.output)?;
            let header = page_header(id, page.vertices(), page.indices() / 3, area, 0, "");
            {
                let mut writer = BufWriter::new(&mut file.0);
                writer.write_all(header.as_bytes())?;
                #[cfg(feature = "batch-crash-smoke")]
                if let Some(observer) = crash_smoke::observer() {
                    writer.flush()?;
                    observer("writing", id, &file.1);
                }
                if self.mode == BatchMode::ExportObj {
                    write_obj(&mut writer, &page)?;
                }
                writer.flush()?;
            }
            let length = file.0.stream_position()?;
            let header_len = header.len() as u64;
            let header =
                |hash| page_header(id, page.vertices(), page.indices() / 3, area, length, hash);
            file.0.seek(SeekFrom::Start(header_len))?;
            let hash = checksum(header("").as_bytes(), &mut file.0)?;
            file.0.seek(SeekFrom::Start(0))?;
            file.0.write_all(header(&hash).as_bytes())?;
            file.0.sync_all()?;
            if replace {
                #[cfg(feature = "batch-crash-smoke")]
                if let Some(observer) = crash_smoke::observer() {
                    observer("before_replace", id, &file.1);
                }
                fs::rename(&file.1, self.page_path(id))?;
            } else {
                fs::hard_link(&file.1, self.page_path(id))?;
            }
            #[cfg(feature = "batch-crash-smoke")]
            if let Some(observer) = crash_smoke::observer() {
                observer(
                    if replace {
                        "after_replace"
                    } else {
                        "published"
                    },
                    id,
                    &file.1,
                );
            }
            File::open(&self.output)?.sync_all()?;
            #[cfg(feature = "batch-crash-smoke")]
            if let Some(observer) = crash_smoke::observer() {
                observer("committed", id, &file.1);
            }
            self.advance(id, page.vertices(), page.indices() / 3, area);
            processed += 1;
        }
        Ok(self.progress)
    }

    // The batch lock excludes a live writer. Only remove regular files in
    // the reserved staging namespace. A published hard link survives unlink.
    fn reclaim_staged_files(&self) -> Result<(), BatchError> {
        for entry in fs::read_dir(&self.output)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some((pid, sequence)) = name
                .to_str()
                .and_then(|name| name.strip_prefix(STAGE_PREFIX))
                .and_then(|suffix| suffix.split_once('-'))
            else {
                continue;
            };
            if pid.bytes().all(|byte| byte.is_ascii_digit())
                && sequence.bytes().all(|byte| byte.is_ascii_digit())
                && pid.parse::<u32>().is_ok_and(|pid| pid != 0)
                && sequence.parse::<u64>().is_ok()
                && entry.file_type()?.is_file()
            {
                fs::remove_file(entry.path())?;
            }
        }
        // The directory sync in open also persists these unlinks.
        Ok(())
    }

    fn bind_output(&self) -> Result<(), BatchError> {
        use std::fmt::Write;
        let reference: AssetRef = self.source.manifest().reference();
        let mut identity = format!("THREEX-BATCH1 {:?} {} ", self.mode, reference.revision());
        for b in reference.id().bytes().into_iter().chain(reference.hash()) {
            write!(&mut identity, "{b:02x}").unwrap();
        }
        let metadata = self.output.join(".batch");
        match File::open(&metadata) {
            Ok(mut file) => {
                let mut bytes = vec![0; identity.len()];
                if file.metadata()?.len() != bytes.len() as u64
                    || file.read_exact(&mut bytes).is_err()
                    || bytes != identity.as_bytes()
                {
                    return Err(BatchError::IncompatibleOutput);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                for entry in fs::read_dir(&self.output)? {
                    let name = entry?.file_name();
                    if name.to_str().is_some_and(|name| name.starts_with("page-")) {
                        return Err(BatchError::IncompatibleOutput);
                    }
                }
                let staged = stage(&self.output)?;
                (&staged.0).write_all(identity.as_bytes())?;
                staged.0.sync_all()?;
                fs::hard_link(&staged.1, metadata)?;
                File::open(&self.output)?.sync_all()?;
            }
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    fn is_leaf(&self, index: usize) -> bool {
        let manifest = self.source.manifest();
        manifest
            .hierarchy()
            .map_or(index + 1 == manifest.page_count(), |tree| {
                tree.nodes()[index].children.is_empty()
            })
    }

    fn next_leaf(&mut self) -> Option<u32> {
        while self.cursor < self.source.manifest().page_count() && !self.is_leaf(self.cursor) {
            self.cursor += 1;
        }
        (self.cursor < self.source.manifest().page_count()).then_some(self.cursor as u32)
    }

    fn page_path(&self, id: u32) -> PathBuf {
        let ext = if self.mode == BatchMode::ExportObj {
            "obj"
        } else {
            "stat"
        };
        self.output.join(format!("page-{id:08x}.{ext}"))
    }

    fn restore_next(&mut self, sync: bool) -> Result<Restore, BatchError> {
        let Some(id) = self.next_leaf() else {
            return Ok(Restore::Missing);
        };
        let path = self.page_path(id);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => return Err(BatchError::IncompatibleOutput),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Restore::Missing),
            Err(error) => return Err(error.into()),
        }
        let descriptor = self.source.manifest().page(id).unwrap();
        let triangles = descriptor.indices / 3;
        let area = match read_output(
            File::open(path)?,
            id,
            descriptor.vertices,
            triangles,
            self.mode,
        ) {
            Ok(area) => area,
            Err(BatchError::IncompatibleOutput) => return Ok(Restore::Corrupt),
            Err(error) => return Err(error),
        };
        // A prior call may have linked the page before its directory sync failed.
        if sync {
            File::open(&self.output)?.sync_all()?;
        }
        self.advance(id, descriptor.vertices, triangles, area);
        Ok(Restore::Restored)
    }

    fn advance(&mut self, id: u32, vertices: u32, triangles: u32, area: f64) {
        self.cursor = id as usize + 1;
        self.progress.completed_pages += 1;
        self.progress.vertices += u64::from(vertices);
        self.progress.triangles += u64::from(triangles);
        self.progress.area += area;
        self.progress.complete = self.progress.completed_pages == self.progress.total_pages;
    }
}

const STAGE_PREFIX: &str = ".stage-";
const SCRATCH: u64 = 128 << 10;
static NEXT: AtomicU64 = AtomicU64::new(0);

struct Stage(File, PathBuf);
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.1);
    }
}
fn stage(directory: &Path) -> io::Result<Stage> {
    for _ in 0..32 {
        let path = directory.join(format!(
            "{STAGE_PREFIX}{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        match OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(&path)
        {
            Ok(file) => return Ok(Stage(file, path)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

fn page_header(
    id: u32,
    vertices: u32,
    triangles: u32,
    area: f64,
    length: u64,
    hash: &str,
) -> String {
    format!(
        "# THREEX-OBJ2 {id:08x} {vertices:08x} {triangles:08x} {:016x} {length:016x} {hash:0>64}\n",
        area.to_bits()
    )
}

fn checksum(header: &[u8], body: &mut impl Read) -> io::Result<String> {
    let mut digest = Sha256::new();
    digest.update(header);
    io::copy(body, &mut digest)?;
    Ok(format!("{:x}", digest.finalize()))
}

fn read_output(
    file: File,
    id: u32,
    vertices: u32,
    triangles: u32,
    mode: BatchMode,
) -> Result<f64, BatchError> {
    let len = file.metadata()?.len();
    let mut reader = BufReader::new(file);
    const MAX_HEADER: u64 = 160;
    let mut bytes = Vec::new();
    (&mut reader)
        .take(MAX_HEADER)
        .read_until(b'\n', &mut bytes)?;
    if !bytes.ends_with(b"\n") {
        return Err(BatchError::IncompatibleOutput);
    }
    let header = std::str::from_utf8(&bytes).map_err(|_| BatchError::IncompatibleOutput)?;
    let fields: Vec<_> = header.split_whitespace().collect();
    let (page, vertex_count, triangle_count, area, size, hash) = match fields.as_slice() {
        ["#", "THREEX-OBJ1", p, v, t, a, s] => (p, v, t, a, s, None),
        ["#", "THREEX-OBJ2", p, v, t, a, s, h] => (p, v, t, a, s, Some(*h)),
        _ => return Err(BatchError::IncompatibleOutput),
    };
    let number = |value| u64::from_str_radix(value, 16).map_err(|_| BatchError::IncompatibleOutput);
    let area = f64::from_bits(number(area)?);
    let max_body = match mode {
        BatchMode::Analyze => 0,
        BatchMode::ExportObj => u64::from(vertices) * 256 + u64::from(triangles) * 40,
    };
    if number(page)? != u64::from(id)
        || number(vertex_count)? != u64::from(vertices)
        || number(triangle_count)? != u64::from(triangles)
        || number(size)? != len
        || len > header.len() as u64 + max_body
        || !area.is_finite()
        || area < 0.
    {
        return Err(BatchError::IncompatibleOutput);
    }
    if let Some(hash) = hash {
        if hash.len() != 64
            || !hash
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(BatchError::IncompatibleOutput);
        }
        let unsigned = page_header(id, vertices, triangles, area, len, "");
        if header != page_header(id, vertices, triangles, area, len, hash)
            || checksum(unsigned.as_bytes(), &mut reader.take(max_body + 1))? != hash
        {
            return Err(BatchError::IncompatibleOutput);
        }
    }
    Ok(area)
}

fn vertex(bytes: &[u8; 12]) -> [f64; 3] {
    std::array::from_fn(|i| {
        f64::from(f32::from_le_bytes(
            bytes[4 * i..4 * i + 4].try_into().unwrap(),
        ))
    })
}
fn triangle(bytes: &[u8; 12]) -> [usize; 3] {
    std::array::from_fn(|i| {
        u32::from_le_bytes(bytes[4 * i..4 * i + 4].try_into().unwrap()) as usize
    })
}
fn page_area(page: &ValidatedPage) -> f64 {
    let vertices = page.vertex_bytes().as_chunks::<12>().0;
    page.index_bytes()
        .as_chunks::<12>()
        .0
        .iter()
        .map(|bytes| {
            let [a, b, c] = triangle(bytes).map(|i| vertex(&vertices[i]));
            let ab: [f64; 3] = std::array::from_fn(|i| b[i] - a[i]);
            let ac: [f64; 3] = std::array::from_fn(|i| c[i] - a[i]);
            let normal: [f64; 3] = std::array::from_fn(|i| {
                ab[(i + 1) % 3] * ac[(i + 2) % 3] - ab[(i + 2) % 3] * ac[(i + 1) % 3]
            });
            normal.into_iter().map(|x| x * x).sum::<f64>().sqrt() * 0.5
        })
        .sum()
}
fn write_obj(output: &mut impl Write, page: &ValidatedPage) -> io::Result<()> {
    for bytes in page.vertex_bytes().as_chunks::<12>().0 {
        let [x, y, z] = vertex(bytes);
        writeln!(output, "v {x} {y} {z}")?;
    }
    for bytes in page.index_bytes().as_chunks::<12>().0 {
        let [a, b, c] = triangle(bytes).map(|i| i + 1);
        writeln!(output, "f {a} {b} {c}")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hierarchy_asset::write_hierarchy_asset;
    use threex_core::{
        AssetId,
        cluster_builder::SimplifiedClusters,
        lod_hierarchy::{LodHierarchy, LodNode},
        simplify::{SimplifiedMesh, SimplifyStop},
    };

    #[test]
    fn obj_output_rejects_noncanonical_headers_with_matching_size_and_checksum() {
        let temp = crate::tests::Temp::new();
        let path = temp.0.join("page.obj");
        let body = b"v 0 0 0\n";
        for (name, extra_bytes) in [
            ("canonical", 0),
            ("leading space", 1),
            ("trailing space", 1),
            ("CRLF", 1),
            ("tab separator", 0),
            ("signed page", 0),
            ("uppercase page", 0),
            ("invalid checksum digit", 0),
        ] {
            let len = (page_header(10, 1, 0, 0., 0, "").len() + body.len() + extra_bytes) as u64;
            let unsigned = page_header(10, 1, 0, 0., len, "");
            let hash = checksum(unsigned.as_bytes(), &mut body.as_slice()).unwrap();
            let mut header = page_header(10, 1, 0, 0., len, &hash);
            match name {
                "canonical" => {}
                "leading space" => header.insert(0, ' '),
                "trailing space" => header.insert(header.len() - 1, ' '),
                "CRLF" => header.insert(header.len() - 1, '\r'),
                "tab separator" => header = header.replacen(" 0000000a", "\t0000000a", 1),
                "signed page" => header = header.replacen("0000000a", "+000000a", 1),
                "uppercase page" => header = header.replacen("0000000a", "0000000A", 1),
                "invalid checksum digit" => {
                    let last_digit = header.len() - 2;
                    header.replace_range(last_digit..last_digit + 1, "g");
                }
                _ => unreachable!(),
            }
            let mut bytes = header.into_bytes();
            bytes.extend_from_slice(body);
            assert_eq!(bytes.len() as u64, len, "{name}");
            fs::write(&path, bytes).unwrap();
            let result = read_output(File::open(&path).unwrap(), 10, 1, 0, BatchMode::ExportObj);
            if name == "canonical" {
                assert_eq!(result.unwrap(), 0.);
            } else {
                assert!(
                    matches!(result, Err(BatchError::IncompatibleOutput)),
                    "{name}"
                );
            }
        }
    }

    #[test]
    fn page_batches_resume_without_reading_committed_pages() {
        let temp = crate::tests::Temp::new();
        let source_path = temp.0.join("source");
        let output = temp.0.join("obj");
        let bounds = [0., 0., 0., 4., 1., 0.];
        let source = SimplifiedClusters {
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
                        bounds,
                        error: 0.,
                        page: 0,
                        children: vec![1, 2],
                    },
                    LodNode {
                        bounds: [0., 0., 0., 1., 1., 0.],
                        error: 0.,
                        page: 1,
                        children: vec![],
                    },
                    LodNode {
                        bounds: [3., 0., 0., 4., 1., 0.],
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
            &source_path,
            AssetId::from_bytes([65; 16]).unwrap(),
            1,
            &source,
            1 << 20,
        )
        .unwrap();
        let reader = || AssetReader::open(&source_path, reference).unwrap();
        let manifest_bytes = reader().manifest().decoded_bytes();
        let cheap = manifest_bytes + SCRATCH;
        let mut budgeted =
            AssetBatch::open(reader(), &output, BatchMode::ExportObj, cheap).unwrap();
        assert!(
            matches!(budgeted.run(1, || false), Err(BatchError::MemoryBudget { required }) if required > cheap)
        );
        assert_eq!(budgeted.progress().completed_pages, 0);
        assert!(!output.join("page-00000001.obj").exists());
        drop(budgeted);

        let mut first = AssetBatch::open(reader(), &output, BatchMode::ExportObj, 1 << 20).unwrap();
        let abandoned = output.join(".stage-123-0");
        fs::write(&abandoned, b"incomplete").unwrap();
        assert!(matches!(
            AssetBatch::open(reader(), &output, BatchMode::ExportObj, 1 << 20),
            Err(BatchError::Busy)
        ));
        assert!(abandoned.is_file());
        assert_eq!(first.progress().total_pages, 2);
        let mut checkpoints = 0;
        let progress = first
            .run(10, || {
                checkpoints += 1;
                checkpoints > 1
            })
            .unwrap();
        assert_eq!(progress.completed_pages, 1);
        assert_eq!(progress.triangles, 1);
        assert_eq!(progress.area, 0.5);
        let first_page = output.join("page-00000001.obj");
        let page = fs::read(&first_page).unwrap();
        let body = &page[page.iter().position(|byte| *byte == b'\n').unwrap() + 1..];
        let legacy = |length| {
            format!(
                "# THREEX-OBJ1 00000001 00000003 00000001 {:016x} {length:016x}\n",
                0.5f64.to_bits(),
            )
        };
        let mut unchanged = legacy(legacy(0).len() + body.len()).into_bytes();
        unchanged.extend(body);
        fs::write(first_page, &unchanged).unwrap();
        drop(first);

        // Simulate a terminated process with a partial staging file and make
        // rereading the committed source page fail deterministically.
        assert!(matches!(
            AssetBatch::open(reader(), &output, BatchMode::Analyze, 1 << 20),
            Err(BatchError::IncompatibleOutput)
        ));
        assert!(abandoned.is_file());
        let offset = reader().manifest().page(1).unwrap().offset;
        let mut file = OpenOptions::new().write(true).open(&source_path).unwrap();
        file.seek(SeekFrom::Start(offset)).unwrap();
        file.write_all(&[0xff]).unwrap();
        assert!(reader().read_page(1).is_err());
        let mut resumed =
            AssetBatch::open(reader(), &output, BatchMode::ExportObj, 1 << 20).unwrap();
        assert!(!abandoned.exists());
        assert_eq!(resumed.progress(), progress);
        let complete = resumed.run(1, || false).unwrap();
        assert_eq!(
            complete,
            BatchProgress {
                completed_pages: 2,
                total_pages: 2,
                vertices: 6,
                triangles: 2,
                area: 1.,
                complete: true
            }
        );
        assert_eq!(
            fs::read(output.join("page-00000001.obj")).unwrap(),
            unchanged
        );
        assert!(
            fs::read_to_string(output.join("page-00000002.obj"))
                .unwrap()
                .ends_with("f 1 2 3\n")
        );
        assert!(!output.join("page-00000000.obj").exists());
        drop(resumed);
        assert!(matches!(
            AssetBatch::open(reader(), &output, BatchMode::Analyze, 1 << 20),
            Err(BatchError::IncompatibleOutput)
        ));

        file.seek(SeekFrom::Start(offset)).unwrap();
        file.write_all(&[0]).unwrap();
        let mut analysis =
            AssetBatch::open(reader(), temp.0.join("stats"), BatchMode::Analyze, 1 << 20).unwrap();
        assert_eq!(analysis.run(100, || false).unwrap(), complete);
    }
}
