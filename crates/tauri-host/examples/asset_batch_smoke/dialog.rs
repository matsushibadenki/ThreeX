use super::{AssetRef, IpcHost, Path, WINDOW, child, config, fs};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use threex_core::{
    AssetId, Document, Scene, asset_command,
    asset_pages::{
        AssetManifest, DESCRIPTOR_BYTES, HEADER_BYTES, PageDescriptor, ValidatedPage, page_hash,
    },
};
use threex_renderer::{
    asset_pages::PageFailure,
    native::{AcquireFailure, AssetDelivery, SurfaceBackend, SurfaceFailure},
};
use threex_storage::{AutosaveDocument, DocumentStore};

pub(super) const RETRY_PAGES: usize = 256;

const IDENTITY: [u8; 2] = [41, 42];

fn asset(root: &Path, index: usize, retry: bool) -> AssetRef {
    let x = index as f32 * 4.;
    let mut bytes: Vec<u8> = [x, 0., 0., x + 1., 0., 0., x, 1., 0.]
        .into_iter()
        .flat_map(f32::to_le_bytes)
        .chain([0u32, 1, 2].into_iter().flat_map(u32::to_le_bytes))
        .collect();
    let subdivided = retry && index == 1;
    if subdivided {
        for _ in 1..256 {
            bytes.extend([0u32, 1, 2].into_iter().flat_map(u32::to_le_bytes));
        }
    }
    let descriptor = PageDescriptor {
        offset: (HEADER_BYTES + DESCRIPTOR_BYTES) as u64,
        length: bytes.len() as u64,
        vertices: 3,
        indices: if subdivided { 768 } else { 3 },
        error: 0.,
        hash: page_hash(&bytes),
    };
    let id = AssetId::from_bytes([IDENTITY[index]; 16]).unwrap();
    let bounds = [x, 0., 0., x + 1., 1., 0.];
    let mut distant = bytes.clone();
    let distant_bounds = [x + 4., 0., 0., x + 5., 1., 0.];
    for (offset, component) in [(0, x + 4.), (12, x + 5.), (24, x + 4.)] {
        distant[offset..offset + 4].copy_from_slice(&component.to_le_bytes());
    }
    let (reference, mut encoded) = if subdivided {
        let tree = super::LodHierarchy::new(
            (0..=RETRY_PAGES)
                .map(|i| super::LodNode {
                    bounds: match i {
                        0 => [x, 0., 0., x + 5., 1., 0.],
                        1 => bounds,
                        _ => distant_bounds,
                    },
                    error: 0.,
                    page: i as u32,
                    children: if i == 0 {
                        (1..=RETRY_PAGES).collect()
                    } else {
                        vec![]
                    },
                })
                .collect(),
            RETRY_PAGES + 1,
        )
        .unwrap();
        let mut descriptors = vec![descriptor; RETRY_PAGES + 1];
        for descriptor in &mut descriptors[2..] {
            descriptor.hash = page_hash(&distant);
        }
        super::encode_page_manifest(id, 1, &tree, &descriptors).unwrap()
    } else {
        AssetManifest::encode(
            id,
            1,
            bounds,
            descriptor.offset + descriptor.length,
            &[descriptor],
        )
        .unwrap()
    };
    let mut file = fs::File::create(root.join(format!("asset-{index}"))).unwrap();
    use std::io::Write;
    if subdivided {
        file.write_all(&encoded).unwrap();
        for i in 0..=RETRY_PAGES {
            file.write_all(if i < 2 { &bytes } else { &distant })
                .unwrap();
        }
    } else {
        encoded.extend(bytes);
        file.write_all(&encoded).unwrap();
    }
    file.sync_all().unwrap();
    reference
}

pub(super) fn seed(root: &Path, retry: bool) -> AssetRef {
    let mut document = AutosaveDocument::open(DocumentStore::new(root.join("document"))).unwrap();
    let mut commands = Vec::new();
    let references = [asset(root, 0, retry), asset(root, 1, retry)];
    for (index, reference) in references.into_iter().enumerate() {
        let entity = (index + 1) as u32;
        let mut record = [0; 64];
        record[..4].copy_from_slice(&1u32.to_le_bytes());
        record[4..8].copy_from_slice(&entity.to_le_bytes());
        commands.extend(record);
        record[..4].copy_from_slice(&2u32.to_le_bytes());
        for offset in [32, 36, 40, 44, 48, 52] {
            record[offset..offset + 4].copy_from_slice(&1f32.to_le_bytes());
        }
        record[56..60].copy_from_slice(&7u32.to_le_bytes());
        commands.extend(record);
        commands.extend(asset_command(entity, Some(reference)));
    }
    document.commit(0, &commands).unwrap();
    references[1]
}

struct PickSurface(Arc<AtomicUsize>);

impl SurfaceBackend for PickSurface {
    fn configure(&mut self, _: u32, _: u32) -> Result<(), SurfaceFailure> {
        Ok(())
    }

    fn draw(&mut self, _: &Scene, _: &[f32; 16]) -> Result<(), AcquireFailure> {
        Ok(())
    }

    fn upload_asset(
        &mut self,
        _: &Document,
        _: u32,
        _: AssetManifest,
        _: u32,
        page: Result<ValidatedPage, PageFailure>,
    ) -> Result<AssetDelivery, SurfaceFailure> {
        if page.is_ok() {
            self.0.fetch_add(1, Ordering::Release);
        }
        Ok(AssetDelivery {
            changed: page.is_ok(),
            ready: page.is_ok(),
            failure: page.err(),
        })
    }
}

pub(super) fn connect(host: &IpcHost, root: &Path, phase: &str) {
    let limit = if phase == "dialog-change" {
        64
    } else {
        4 << 20
    };
    host.bind_asset_batch_viewport("main", WINDOW, limit)
        .unwrap();
    let loaded = Arc::new(AtomicUsize::new(0));
    let target = host
        .attach_surface("main", 1, Box::new(PickSurface(loaded.clone())), 320, 220)
        .unwrap();
    for index in 0..2 {
        let status = tauri::async_runtime::block_on(host.load_asset(
            "main",
            target,
            (index + 1) as u32,
            root.join(format!("asset-{index}")),
            false,
        ))
        .unwrap();
        assert_eq!(status, threex_storage::AssetLoadStatus::Queued);
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while loaded.load(Ordering::Acquire) < 2 {
        assert!(
            std::time::Instant::now() < deadline,
            "pick fixtures did not load"
        );
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

pub(super) fn verify() {
    let root = std::env::temp_dir().join(format!("threex-dialog-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let chosen = root.join("obj-destination");
    fs::create_dir(&chosen).unwrap();
    seed(&root, false);
    println!(
        "Choose this folder in both native dialogs: {}",
        chosen.display()
    );
    for phase in ["dialog-clear", "dialog-change"] {
        println!("Waiting for native folder confirmation: {phase}");
        let report = child(&root, phase);
        assert_eq!(report["stale"], true);
        assert_eq!(report["memory"], true);
        assert!(fs::read_dir(&chosen).unwrap().next().is_none());
    }
    let host =
        tauri::async_runtime::block_on(IpcHost::open(root.join("document"), config())).unwrap();
    assert!(host.asset_batch_ids(WINDOW).unwrap().is_empty());
    tauri::async_runtime::block_on(host.shutdown()).unwrap();
    println!(
        "PASS native dialog: clear and change rejected stale OBJ registration; 4 MiB and 64 byte budgets verified"
    );
    fs::remove_dir_all(root).unwrap();
}

#[derive(Debug)]
pub(super) enum LostNames {
    Final,
    Temporary,
    Both,
    CorruptFinal,
    CrashBeforeReplace,
    CrashAfterReplace,
    RestoreCorruptFinal,
    RestoreRepairStage,
    LoseRepairOutput,
    CorruptRepairOutput,
    TruncateRepairOutput,
    TruncateRepairHeader,
    EmptyRepairOutput,
    CorruptRepairChecksum,
    WrongRepairPage,
    WrongRepairVertexCount,
    WrongRepairTriangleCount,
    WrongRepairArea,
    WrongRepairSize,
    InvalidRepairFormat,
    InvalidRepairHeaderTerminator,
    InvalidRepairHeaderDelimiter,
    InvalidRepairHeaderUtf8,
    RepairHeaderNul,
    InvalidRepairHexDigit,
    UppercaseRepairHexDigit,
    SignedRepairHexField,
    RepairHeaderTab,
    RepairHeaderCr,
    RepairHeaderCrlf,
    RepairHeaderCrlfMatchingSize,
    RepairHeaderCrlfMatchingChecksum,
    RepairHeaderTrailingSpace,
    RepairHeaderLeadingSpace,
}

pub(super) fn verify_retry(checkpoint: Option<&str>, lost_names: Option<LostNames>) {
    use std::io::{Seek, SeekFrom, Write};

    let root = std::env::temp_dir().join(format!("threex-dialog-retry-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let rejected = root.join("rejected");
    let accepted = root.join("accepted");
    fs::create_dir(&rejected).unwrap();
    fs::create_dir(&accepted).unwrap();
    let reference = seed(&root, true);
    println!("Choose first (stale): {}", rejected.display());
    println!("Choose second (retry): {}", accepted.display());
    let observed = if let Some(point) = checkpoint {
        let phase = "dialog-retry-crash";
        let signal = root.join(format!("{phase}.json"));
        super::kill_running_child(
            &root,
            phase,
            Some(point),
            std::time::Duration::from_secs(85),
            || {
                signal.exists()
                    && if point == "published" {
                        root.join("published-checkpoint").is_file()
                    } else {
                        fs::read_dir(&accepted)
                            .unwrap()
                            .any(|entry| entry.unwrap().path().join(".crash-checkpoint").is_file())
                    }
            },
        )
    } else {
        child(&root, "dialog-retry")["paused"].as_u64().unwrap()
    };
    assert!(fs::read_dir(&rejected).unwrap().next().is_none());
    let mut outputs = fs::read_dir(&accepted).unwrap();
    let output = outputs.next().unwrap().unwrap().path();
    assert!(outputs.next().is_none());
    let mut count = (1..=RETRY_PAGES as u64)
        .take_while(|id| output.join(format!("page-{id:08x}.obj")).is_file())
        .count() as u64;
    assert!((1..RETRY_PAGES as u64).contains(&count));
    let staged = if let Some(point) = checkpoint {
        assert_eq!(observed, 1);
        let marker = if point == "published" {
            root.join("published-checkpoint")
        } else {
            output.join(".crash-checkpoint")
        };
        let name = fs::read_to_string(marker).unwrap();
        assert!(name.starts_with(".stage-"));
        let path = output.join(name);
        let second = output.join("page-00000002.obj");
        if matches!(point, "published" | "committed") {
            assert_eq!(count, 2);
            assert!(!output.join("page-00000003.obj").exists());
            assert_eq!(fs::read(&path).unwrap(), fs::read(&second).unwrap());
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let staged = fs::metadata(&path).unwrap();
                let final_page = fs::metadata(&second).unwrap();
                assert_eq!(staged.ino(), final_page.ino());
                assert!(final_page.nlink() >= 2);
            }
        } else {
            assert_eq!(count, 1);
            assert!(!second.exists());
            assert!(
                fs::read_to_string(&path)
                    .unwrap()
                    .ends_with("0000000000000000\n")
            );
        }
        Some(path)
    } else {
        assert_eq!(observed, count);
        None
    };
    let lost_output = if let Some(names) = &lost_names {
        assert_eq!(checkpoint, Some("published"));
        let second = output.join("page-00000002.obj");
        let original = fs::read(&second).unwrap();
        // Inject the requested loss after the process kill, before reopening.
        let stage = staged.as_ref().unwrap();
        if matches!(names, LostNames::Temporary | LostNames::Both) {
            fs::remove_file(stage).unwrap();
            assert!(!stage.exists());
        }
        if matches!(names, LostNames::Final | LostNames::Both) {
            fs::remove_file(&second).unwrap();
            assert!(!second.exists());
            if matches!(names, LostNames::Final) {
                assert_eq!(fs::read(stage).unwrap(), original);
            }
            count = 1;
            Some((second, original))
        } else if matches!(
            names,
            LostNames::CorruptFinal
                | LostNames::CrashBeforeReplace
                | LostNames::CrashAfterReplace
                | LostNames::RestoreCorruptFinal
                | LostNames::RestoreRepairStage
                | LostNames::LoseRepairOutput
                | LostNames::CorruptRepairOutput
                | LostNames::TruncateRepairOutput
                | LostNames::TruncateRepairHeader
                | LostNames::EmptyRepairOutput
                | LostNames::CorruptRepairChecksum
                | LostNames::WrongRepairPage
                | LostNames::WrongRepairVertexCount
                | LostNames::WrongRepairTriangleCount
                | LostNames::WrongRepairArea
                | LostNames::WrongRepairSize
                | LostNames::InvalidRepairFormat
                | LostNames::InvalidRepairHeaderTerminator
                | LostNames::InvalidRepairHeaderDelimiter
                | LostNames::InvalidRepairHeaderUtf8
                | LostNames::RepairHeaderNul
                | LostNames::InvalidRepairHexDigit
                | LostNames::UppercaseRepairHexDigit
                | LostNames::SignedRepairHexField
                | LostNames::RepairHeaderTab
                | LostNames::RepairHeaderCr
                | LostNames::RepairHeaderCrlf
                | LostNames::RepairHeaderCrlfMatchingSize
                | LostNames::RepairHeaderCrlfMatchingChecksum
                | LostNames::RepairHeaderTrailingSpace
                | LostNames::RepairHeaderLeadingSpace
        ) {
            let mut damaged = original.clone();
            let body = damaged.iter().position(|&byte| byte == b'\n').unwrap() + 1;
            // Change one coordinate without changing the size, header or syntax.
            assert_eq!(&damaged[body..body + 3], b"v 8");
            damaged[body + 2] = b'9';
            let mut file = fs::OpenOptions::new().write(true).open(&second).unwrap();
            file.write_all(&damaged).unwrap();
            file.sync_all().unwrap();
            assert_eq!(fs::read(&second).unwrap(), damaged);
            assert_eq!(fs::read(stage).unwrap(), damaged);
            count = 1;
            Some((second, original))
        } else {
            assert_eq!(fs::read(&second).unwrap(), original);
            None
        }
    } else {
        None
    };
    let source = root.join("asset-1");
    let mut reader = super::AssetReader::open(&source, reference).unwrap();
    let mut file = fs::OpenOptions::new().write(true).open(&source).unwrap();
    let committed: Vec<_> = (1..=count as u32)
        .map(|id| {
            let path = output.join(format!("page-{id:08x}.obj"));
            let bytes = fs::read(&path).unwrap();
            file.seek(SeekFrom::Start(reader.manifest().page(id).unwrap().offset))
                .unwrap();
            file.write_all(&[0xff]).unwrap();
            (path, page_hash(&bytes))
        })
        .collect();
    file.sync_all().unwrap();
    for id in 1..=count as u32 {
        assert!(reader.read_page(id).is_err());
    }
    fs::write(
        root.join("expected.json"),
        serde_json::json!({"obj":count}).to_string(),
    )
    .unwrap();
    let rollback = matches!(lost_names, Some(LostNames::RestoreCorruptFinal));
    let stage_only = matches!(lost_names, Some(LostNames::RestoreRepairStage));
    let lose_repair = matches!(lost_names, Some(LostNames::LoseRepairOutput));
    let corrupt_repair = matches!(lost_names, Some(LostNames::CorruptRepairOutput));
    let truncate_header = matches!(lost_names, Some(LostNames::TruncateRepairHeader));
    let empty_repair = matches!(lost_names, Some(LostNames::EmptyRepairOutput));
    let truncate_repair = empty_repair
        || truncate_header
        || matches!(lost_names, Some(LostNames::TruncateRepairOutput));
    let corrupt_checksum = matches!(lost_names, Some(LostNames::CorruptRepairChecksum));
    let wrong_page = matches!(lost_names, Some(LostNames::WrongRepairPage));
    let wrong_vertices = matches!(lost_names, Some(LostNames::WrongRepairVertexCount));
    let wrong_triangles = matches!(lost_names, Some(LostNames::WrongRepairTriangleCount));
    let wrong_area = matches!(lost_names, Some(LostNames::WrongRepairArea));
    let wrong_size = matches!(lost_names, Some(LostNames::WrongRepairSize));
    let invalid_format = matches!(lost_names, Some(LostNames::InvalidRepairFormat));
    let invalid_terminator = matches!(lost_names, Some(LostNames::InvalidRepairHeaderTerminator));
    let invalid_delimiter = matches!(lost_names, Some(LostNames::InvalidRepairHeaderDelimiter));
    let invalid_utf8 = matches!(lost_names, Some(LostNames::InvalidRepairHeaderUtf8));
    let header_nul = matches!(lost_names, Some(LostNames::RepairHeaderNul));
    let invalid_hex = matches!(lost_names, Some(LostNames::InvalidRepairHexDigit));
    let uppercase_hex = matches!(lost_names, Some(LostNames::UppercaseRepairHexDigit));
    let signed_hex = matches!(lost_names, Some(LostNames::SignedRepairHexField));
    let header_tab = matches!(lost_names, Some(LostNames::RepairHeaderTab));
    let header_cr = matches!(lost_names, Some(LostNames::RepairHeaderCr));
    let trailing_space = matches!(lost_names, Some(LostNames::RepairHeaderTrailingSpace));
    let leading_space = matches!(lost_names, Some(LostNames::RepairHeaderLeadingSpace));
    let matching_checksum = leading_space
        || trailing_space
        || matches!(
            lost_names,
            Some(LostNames::RepairHeaderCrlfMatchingChecksum)
        );
    let matching_size =
        matching_checksum || matches!(lost_names, Some(LostNames::RepairHeaderCrlfMatchingSize));
    let extend_header = matching_size || matches!(lost_names, Some(LostNames::RepairHeaderCrlf));
    let after_replace = extend_header
        || header_cr
        || header_tab
        || signed_hex
        || uppercase_hex
        || invalid_hex
        || header_nul
        || invalid_utf8
        || invalid_delimiter
        || invalid_terminator
        || invalid_format
        || wrong_size
        || wrong_area
        || wrong_triangles
        || wrong_vertices
        || wrong_page
        || corrupt_checksum
        || truncate_repair
        || corrupt_repair
        || lose_repair
        || stage_only
        || rollback
        || matches!(lost_names, Some(LostNames::CrashAfterReplace));
    let repair_stage = if matches!(
        lost_names,
        Some(
            LostNames::CrashBeforeReplace
                | LostNames::CrashAfterReplace
                | LostNames::RestoreCorruptFinal
                | LostNames::RestoreRepairStage
                | LostNames::LoseRepairOutput
                | LostNames::CorruptRepairOutput
                | LostNames::TruncateRepairOutput
                | LostNames::TruncateRepairHeader
                | LostNames::EmptyRepairOutput
                | LostNames::CorruptRepairChecksum
                | LostNames::WrongRepairPage
                | LostNames::WrongRepairVertexCount
                | LostNames::WrongRepairTriangleCount
                | LostNames::WrongRepairArea
                | LostNames::WrongRepairSize
                | LostNames::InvalidRepairFormat
                | LostNames::InvalidRepairHeaderTerminator
                | LostNames::InvalidRepairHeaderDelimiter
                | LostNames::InvalidRepairHeaderUtf8
                | LostNames::RepairHeaderNul
                | LostNames::InvalidRepairHexDigit
                | LostNames::UppercaseRepairHexDigit
                | LostNames::SignedRepairHexField
                | LostNames::RepairHeaderTab
                | LostNames::RepairHeaderCr
                | LostNames::RepairHeaderCrlf
                | LostNames::RepairHeaderCrlfMatchingSize
                | LostNames::RepairHeaderCrlfMatchingChecksum
                | LostNames::RepairHeaderTrailingSpace
                | LostNames::RepairHeaderLeadingSpace
        )
    ) {
        let (final_page, expected) = lost_output.as_ref().unwrap();
        let damaged = fs::read(final_page).unwrap();
        assert_ne!(&damaged, expected);
        let report = root.join("repair-crash.json");
        let (point, marker) = if after_replace {
            ("after_replace", root.join("after_replace-checkpoint"))
        } else {
            ("before_replace", output.join(".crash-checkpoint"))
        };
        assert!(!marker.exists());
        assert_eq!(
            super::kill_running_child(
                &root,
                "repair-crash",
                Some(point),
                std::time::Duration::from_secs(30),
                || report.is_file() && marker.is_file()
            ),
            1
        );
        let stage = output.join(fs::read_to_string(marker).unwrap());
        if after_replace {
            assert!(!stage.exists());
            assert_eq!(fs::read(final_page).unwrap(), *expected);
            if stage_only {
                // Model loss of the unsynced rename with the regenerated
                // inode reachable only by its original temporary name.
                fs::rename(final_page, &stage).unwrap();
                assert!(!final_page.exists());
                assert_eq!(fs::read(&stage).unwrap(), *expected);
            } else if lose_repair {
                // The rename consumed the temporary name. Remove the final
                // name to model losing both directory entries before sync.
                fs::remove_file(final_page).unwrap();
                assert!(!final_page.exists());
                assert!(!stage.exists());
            } else if truncate_repair {
                let body = expected.iter().position(|&byte| byte == b'\n').unwrap() + 1;
                let cutoff = if empty_repair {
                    0
                } else if truncate_header {
                    body / 2
                } else {
                    body + (expected.len() - body) / 2
                };
                assert!(cutoff < expected.len());
                assert_eq!(cutoff == 0, empty_repair);
                assert_eq!(
                    expected[..cutoff].contains(&b'\n'),
                    !truncate_header && !empty_repair
                );
                let output = fs::OpenOptions::new().write(true).open(final_page).unwrap();
                output.set_len(cutoff as u64).unwrap();
                output.sync_all().unwrap();
                assert_eq!(fs::read(final_page).unwrap(), expected[..cutoff]);
            } else if extend_header {
                let newline = expected.iter().position(|&byte| byte == b'\n').unwrap();
                let mut changed = expected.clone();
                let inserted = if leading_space || trailing_space {
                    b' '
                } else {
                    b'\r'
                };
                let insertion = if leading_space { 0 } else { newline };
                let size_end = newline - 65;
                let size = size_end - 16..size_end;
                if matching_size {
                    assert_eq!(
                        &expected[size.clone()],
                        format!("{:016x}", expected.len()).as_bytes()
                    );
                    let actual_size = format!("{:016x}", changed.len() + 1);
                    changed[size.clone()].copy_from_slice(actual_size.as_bytes());
                }
                let checksum_field = size_end + 1..newline;
                let normalized_checksum = |bytes: &[u8]| {
                    // Recovery hashes the canonical LF header with its checksum
                    // zeroed, followed by the original OBJ body.
                    let mut canonical = bytes.to_vec();
                    canonical[checksum_field.clone()].fill(b'0');
                    page_hash(&canonical)
                        .iter()
                        .map(|byte| format!("{byte:02x}"))
                        .collect::<String>()
                };
                if matching_checksum {
                    let checksum = normalized_checksum(&changed);
                    assert_ne!(checksum.as_bytes(), &expected[checksum_field.clone()]);
                    changed[checksum_field.clone()].copy_from_slice(checksum.as_bytes());
                }
                changed.insert(insertion, inserted);
                let mut file = fs::OpenOptions::new().write(true).open(final_page).unwrap();
                file.write_all(&changed).unwrap();
                file.sync_all().unwrap();
                let mut actual = fs::read(final_page).unwrap();
                let actual_len = actual.len();
                assert_eq!(actual_len, expected.len() + 1);
                assert_eq!(actual.remove(insertion), inserted);
                if matching_size {
                    let recorded = std::str::from_utf8(&actual[size.clone()]).unwrap();
                    assert_eq!(usize::from_str_radix(recorded, 16).unwrap(), actual_len);
                    assert_eq!(&actual[..size.start], &expected[..size.start]);
                    if matching_checksum {
                        assert_eq!(
                            &actual[size.end..checksum_field.start],
                            &expected[size.end..checksum_field.start]
                        );
                        assert_eq!(
                            &actual[checksum_field.clone()],
                            normalized_checksum(&actual).as_bytes()
                        );
                    } else {
                        assert_eq!(&actual[size.end..newline], &expected[size.end..newline]);
                    }
                } else {
                    assert_eq!(&actual[..newline], &expected[..newline]);
                }
                assert_eq!(&actual[newline..], &expected[newline..]);
            } else if header_cr
                || header_tab
                || signed_hex
                || uppercase_hex
                || invalid_hex
                || header_nul
                || invalid_utf8
                || invalid_delimiter
                || invalid_terminator
                || invalid_format
                || wrong_size
                || wrong_area
                || wrong_triangles
                || wrong_vertices
                || wrong_page
                || corrupt_checksum
            {
                let (offset, digit) = if header_cr {
                    let offset = expected.iter().position(|&byte| byte == b'\n').unwrap();
                    assert!(expected[offset + 1..].starts_with(b"v "));
                    (offset, b'\r')
                } else if header_tab {
                    let prefix = b"# THREEX-OBJ2 00000002 ";
                    assert!(expected.starts_with(prefix));
                    assert!(expected[prefix.len()..].starts_with(b"00000003 "));
                    (prefix.len() - 1, b'\t')
                } else if signed_hex {
                    let prefix = b"# THREEX-OBJ2 ";
                    assert!(expected.starts_with(prefix));
                    let offset = prefix.len();
                    assert_eq!(&expected[offset..offset + 9], b"00000002 ");
                    assert_eq!(u32::from_str_radix("+0000002", 16).unwrap(), 2);
                    (offset, b'+')
                } else if uppercase_hex {
                    let newline = expected.iter().position(|&byte| byte == b'\n').unwrap();
                    let end = newline - 65;
                    let size = &expected[end - 16..end];
                    assert_eq!(size, format!("{:016x}", expected.len()).as_bytes());
                    let index = size
                        .iter()
                        .position(|byte| matches!(byte, b'a'..=b'f'))
                        .unwrap();
                    let mut changed = size.to_vec();
                    changed[index] = changed[index].to_ascii_uppercase();
                    assert_eq!(
                        usize::from_str_radix(std::str::from_utf8(&changed).unwrap(), 16).unwrap(),
                        expected.len()
                    );
                    (end - 16 + index, changed[index])
                } else if invalid_hex {
                    let prefix = b"# THREEX-OBJ2 00000002 ";
                    assert!(expected.starts_with(prefix));
                    assert!(expected[prefix.len()..].starts_with(b"00000003 "));
                    (prefix.len() + 7, b'G')
                } else if header_nul || invalid_utf8 {
                    let prefix = b"# THREEX-OBJ2 ";
                    assert!(expected.starts_with(prefix));
                    (prefix.len(), if header_nul { 0 } else { 0xff })
                } else if invalid_delimiter {
                    let prefix = b"# THREEX-OBJ2 00000002 ";
                    assert!(expected.starts_with(prefix));
                    assert!(expected[prefix.len()..].starts_with(b"00000003 "));
                    (prefix.len() - 1, b':')
                } else if invalid_terminator {
                    let offset = expected.iter().position(|&byte| byte == b'\n').unwrap();
                    assert!(expected[offset + 1..].starts_with(b"v "));
                    (offset, b' ')
                } else if invalid_format {
                    let prefix = b"# THREEX-OBJ2 ";
                    assert!(expected.starts_with(prefix));
                    (prefix.len() - 2, b'X')
                } else if wrong_size {
                    let newline = expected.iter().position(|&byte| byte == b'\n').unwrap();
                    let end = newline - 65;
                    assert_eq!(expected[end], b' ');
                    assert_eq!(
                        &expected[end - 16..end],
                        format!("{:016x}", expected.len()).as_bytes()
                    );
                    let offset = end - 1;
                    (offset, if expected[offset] == b'0' { b'1' } else { b'0' })
                } else if wrong_area {
                    let prefix = b"# THREEX-OBJ2 00000002 00000003 00000100 ";
                    let correct = format!("{:016x}", 128.0f64.to_bits());
                    let wrong = format!("{:016x}", 64.0f64.to_bits());
                    assert!(expected.starts_with(prefix));
                    assert_eq!(
                        &expected[prefix.len()..prefix.len() + 16],
                        correct.as_bytes()
                    );
                    let differences: Vec<_> = correct
                        .bytes()
                        .zip(wrong.bytes())
                        .enumerate()
                        .filter(|(_, (old, new))| old != new)
                        .collect();
                    let [(offset, (_, digit))] = differences.as_slice() else {
                        panic!("fixture area must differ in one hexadecimal digit");
                    };
                    (prefix.len() + offset, *digit)
                } else if wrong_triangles {
                    let prefix = b"# THREEX-OBJ2 00000002 00000003 00000100 ";
                    assert!(expected.starts_with(prefix));
                    assert_eq!(
                        expected
                            .split(|&byte| byte == b'\n')
                            .filter(|line| line.starts_with(b"f "))
                            .count(),
                        256
                    );
                    (prefix.len() - 2, b'1')
                } else if wrong_vertices {
                    let prefix = b"# THREEX-OBJ2 00000002 00000003 ";
                    assert!(expected.starts_with(prefix));
                    let body = expected
                        .split(|&byte| byte == b'\n')
                        .filter(|line| line.starts_with(b"v "));
                    assert_eq!(body.count(), 3);
                    (prefix.len() - 2, b'4')
                } else if wrong_page {
                    let prefix = b"# THREEX-OBJ2 00000002 ";
                    assert!(expected.starts_with(prefix));
                    (prefix.len() - 2, b'3')
                } else {
                    let newline = expected.iter().position(|&byte| byte == b'\n').unwrap();
                    let offset = newline - 64;
                    assert_eq!(expected[offset - 1], b' ');
                    assert!(expected[offset..newline].iter().all(u8::is_ascii_hexdigit));
                    (offset, if expected[offset] == b'0' { b'1' } else { b'0' })
                };
                let mut file = fs::OpenOptions::new().write(true).open(final_page).unwrap();
                file.seek(SeekFrom::Start(offset as u64)).unwrap();
                file.write_all(&[digit]).unwrap();
                file.sync_all().unwrap();
                let corrupted = fs::read(final_page).unwrap();
                assert_eq!(corrupted.len(), expected.len());
                assert_eq!(&corrupted[..offset], &expected[..offset]);
                assert_eq!(corrupted[offset], digit);
                assert_eq!(&corrupted[offset + 1..], &expected[offset + 1..]);
                if header_tab {
                    let tokens = |bytes: &[u8]| {
                        let header = bytes.split(|&byte| byte == b'\n').next().unwrap();
                        std::str::from_utf8(header)
                            .unwrap()
                            .split_ascii_whitespace()
                            .map(str::to_owned)
                            .collect::<Vec<_>>()
                    };
                    assert_eq!(tokens(&corrupted), tokens(expected));
                }
            } else if corrupt_repair {
                let mut corrupted = expected.clone();
                let body = corrupted.iter().position(|&byte| byte == b'\n').unwrap() + 1;
                assert_eq!(&corrupted[body..body + 3], b"v 8");
                corrupted[body + 2] = b'7';
                assert_ne!(corrupted, damaged);
                let mut output = fs::OpenOptions::new().write(true).open(final_page).unwrap();
                output.seek(SeekFrom::Start((body + 2) as u64)).unwrap();
                output.write_all(b"7").unwrap();
                output.sync_all().unwrap();
                assert_eq!(fs::read(final_page).unwrap(), corrupted);
            } else if rollback {
                // SIGKILL leaves the filesystem mounted. Restore the old bytes
                // in the fixture to model the unsynced rename being lost.
                let mut previous = fs::OpenOptions::new()
                    .write(true)
                    .truncate(true)
                    .open(final_page)
                    .unwrap();
                previous.write_all(&damaged).unwrap();
                previous.sync_all().unwrap();
                assert_eq!(fs::read(final_page).unwrap(), damaged);
            } else {
                // The repaired page must be reused even if its input cannot be decoded.
                file.seek(SeekFrom::Start(reader.manifest().page(2).unwrap().offset))
                    .unwrap();
                file.write_all(&[0xff]).unwrap();
                file.sync_all().unwrap();
                assert!(reader.read_page(2).is_err());
                count = 2;
                fs::write(
                    root.join("expected.json"),
                    serde_json::json!({"obj":count}).to_string(),
                )
                .unwrap();
            }
        } else {
            assert_eq!(fs::read(&stage).unwrap(), *expected);
            assert_eq!(fs::read(final_page).unwrap(), damaged);
        }
        assert!(!output.join("page-00000003.obj").exists());
        assert!(!staged.as_ref().unwrap().exists());
        Some(stage)
    } else {
        None
    };
    let resumed = child(&root, "resume-retry");
    assert_eq!(resumed["obj"], RETRY_PAGES);
    if let Some(path) = repair_stage {
        assert!(!path.exists());
    }
    if let Some(path) = staged {
        assert!(!path.exists());
    }
    if let Some((path, original)) = lost_output {
        assert_eq!(fs::read(path).unwrap(), original);
    }
    assert!(fs::read_dir(&rejected).unwrap().next().is_none());
    for (path, hash) in committed {
        assert_eq!(page_hash(&fs::read(path).unwrap()), hash);
    }
    for id in 1..=RETRY_PAGES {
        let text = fs::read_to_string(output.join(format!("page-{id:08x}.obj"))).unwrap();
        let expected = if id == 1 { "v 4 0 0" } else { "v 8 0 0" };
        assert!(text.lines().any(|line| line == expected));
        assert!(!text.lines().any(|line| line == "v 0 0 0"));
    }
    let registry: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("document/asset-batches.json")).unwrap())
            .unwrap();
    let entries = registry["entries"].as_object().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries["1"]["asset_id"],
        serde_json::json!(reference.id().bytes())
    );
    assert_eq!(entries["1"]["memory_limit"], 4 << 20);
    assert_eq!(
        fs::canonicalize(entries["1"]["output"].as_str().unwrap()).unwrap(),
        fs::canonicalize(&output).unwrap()
    );
    println!(
        "PASS native dialog retry (checkpoint={checkpoint:?}, lost_names={lost_names:?}): only asset B registered, restored {count}, completed {RETRY_PAGES} pages"
    );
    fs::remove_dir_all(root).unwrap();
}
