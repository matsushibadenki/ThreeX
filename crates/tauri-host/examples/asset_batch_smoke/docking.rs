use super::{IpcHost, Manager, Path, WINDOW, child, dialog, fs};
use std::{
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use threex_tauri_host::{LayoutSavePoint, PanelConfig, WorkspacePanels};

static HOLD_LAYOUT: AtomicBool = AtomicBool::new(false);
static RELEASE: AtomicBool = AtomicBool::new(false);

fn hold_second_page(point: &str, page: u32, _: &Path) {
    if point == "writing" && page == 2 {
        let deadline = Instant::now() + Duration::from_secs(40);
        while !RELEASE.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

pub(super) fn connect(host: &IpcHost, root: &Path, phase: &str) {
    if matches!(
        phase,
        "dock-jobs"
            | "dock-layout-save"
            | "dock-layout-crash"
            | "dock-layout-before-replace"
            | "dock-layout-after-replace"
    ) {
        threex_storage::asset_batch::crash_smoke::install(hold_second_page);
    }
    host.bind_docked_asset_jobs("main", WINDOW).unwrap();
    dialog::connect(host, root, "dock-jobs");
}

struct Smoke {
    phase: String,
    root: std::path::PathBuf,
    snapshot: Mutex<Option<serde_json::Value>>,
}

pub(super) fn configure(
    builder: tauri::Builder<tauri::Wry>,
    root: &Path,
    phase: &str,
) -> tauri::Builder<tauri::Wry> {
    let panels = WorkspacePanels::new(
        "main",
        vec![PanelConfig {
            label: WINDOW.into(),
            page: "dock-jobs.html".into(),
            title: "ThreeX".into(),
        }],
    )
    .unwrap()
    .with_layout_file(root.join("workspace-layout.json"))
    .unwrap();
    let stop_at = match phase {
        "dock-layout-before-replace" => Some(LayoutSavePoint::BeforeReplace),
        "dock-layout-after-replace" => Some(LayoutSavePoint::AfterReplace),
        _ => None,
    };
    if let Some(stop_at) = stop_at {
        let marker = root.join("layout-save-checkpoint");
        let final_path = root.join("workspace-layout.json");
        let previous_path = root.join("layout-previous-fixture.json");
        let armed_write = AtomicBool::new(false);
        panels.observe_layout_save(move |point, temp| {
            if point == LayoutSavePoint::BeforeReplace {
                let qualifies = HOLD_LAYOUT.load(Ordering::Acquire)
                    && layout_bounds(temp)
                        .zip(layout_bounds(&final_path))
                        .is_some_and(|(staged, committed)| {
                            (0..4).all(|i| staged[i] != committed[i])
                        });
                armed_write.store(qualifies, Ordering::Release);
                if qualifies && stop_at == LayoutSavePoint::AfterReplace {
                    fs::copy(&final_path, &previous_path).unwrap();
                }
            }
            if point == stop_at && armed_write.load(Ordering::Acquire) {
                fs::write(&marker, temp.file_name().unwrap().as_encoded_bytes()).unwrap();
                loop {
                    std::thread::park();
                }
            }
        });
    }
    builder
        .manage(panels)
        .manage(Smoke {
            phase: phase.into(),
            root: root.into(),
            snapshot: Mutex::default(),
        })
        .on_window_event(WorkspacePanels::on_window_event)
}

#[tauri::command]
pub(super) async fn dock_job_smoke(
    app: tauri::AppHandle,
    webview: tauri::Webview,
    action: String,
    snapshot: Option<serde_json::Value>,
) -> Result<Option<serde_json::Value>, String> {
    let state = app.state::<Smoke>();
    match (webview.label(), action.as_str()) {
        (_, "phase") => return Ok(Some(serde_json::json!(state.phase))),
        (WINDOW, "bounds") | ("main", "bounds") => {
            let window = app.get_webview_window(WINDOW).ok_or("panel missing")?;
            let position = window.outer_position().map_err(|error| error.to_string())?;
            let size = window.inner_size().map_err(|error| error.to_string())?;
            return Ok(Some(serde_json::json!([
                position.x,
                position.y,
                size.width,
                size.height
            ])));
        }
        (WINDOW, "saved_bounds") => {
            return Ok(Some(
                layout_bounds(&state.root.join("workspace-layout.json")).unwrap_or_default(),
            ));
        }
        (WINDOW, "move" | "move_again") => {
            let again = action == "move_again";
            if again {
                HOLD_LAYOUT.store(true, Ordering::Release);
            }
            let window = app.get_webview_window(WINDOW).ok_or("panel missing")?;
            let monitor = window
                .current_monitor()
                .map_err(|error| error.to_string())?
                .ok_or("monitor missing")?;
            let origin = monitor.work_area().position;
            window
                .set_size(if again {
                    tauri::LogicalSize::new(420., 380.)
                } else {
                    tauri::LogicalSize::new(390., 350.)
                })
                .map_err(|error| error.to_string())?;
            window
                .set_position(tauri::PhysicalPosition::new(
                    origin.x + if again { 188 } else { 144 },
                    origin.y + if again { 168 } else { 138 },
                ))
                .map_err(|error| error.to_string())?;
        }
        (WINDOW, "unblock") => RELEASE.store(true, Ordering::Release),
        (WINDOW, "floating") => {
            if app.get_webview_window(WINDOW).is_none() || app.webview_windows().len() != 2 {
                return Err("expected an independent jobs WebviewWindow".into());
            }
            *state.snapshot.lock().unwrap() = Some(snapshot.ok_or("missing snapshot")?);
        }
        ("main", "verify_docked") if app.get_webview_window(WINDOW).is_none() => {}
        ("main", "snapshot") => return Ok(state.snapshot.lock().unwrap().clone()),
        ("main", "release") if app.get_webview_window(WINDOW).is_none() => {
            RELEASE.store(true, Ordering::Release);
        }
        (_, "fail") => {
            RELEASE.store(true, Ordering::Release);
            return Err(format!("jobs docking failed: {snapshot:?}"));
        }
        _ => return Err("unexpected docking test command".into()),
    }
    Ok(None)
}

pub(super) fn verify() {
    let root = std::env::temp_dir().join(format!("threex-dock-jobs-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    dialog::seed(&root, true);
    let report = child(&root, "dock-jobs");
    assert_eq!(report["selection_preserved"], true);
    assert!(
        report["running_pages"]
            .as_u64()
            .is_some_and(|pages| pages > 0)
    );
    assert_eq!(report["total"], dialog::RETRY_PAGES);
    fs::remove_dir_all(&root).unwrap();
    println!("Wry asset jobs: selection, running progress, and completion survived float and dock");
}

pub(super) fn verify_layout() {
    let root = std::env::temp_dir().join(format!("threex-dock-layout-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    dialog::seed(&root, true);
    let saved = child(&root, "dock-layout-save");
    assert!(saved["paused"].as_u64().is_some_and(|pages| pages > 0));
    let restored = child(&root, "dock-layout-restore");
    assert_eq!(restored["bounds"], saved["bounds"]);
    assert_eq!(restored["resumed_from"], saved["paused"]);
    assert_eq!(restored["total"], dialog::RETRY_PAGES);
    let docked = child(&root, "dock-layout-final");
    assert_eq!(docked["docked"], true);
    assert_eq!(docked["total"], dialog::RETRY_PAGES);
    fs::remove_dir_all(root).unwrap();
    println!(
        "Wry layout: restored bounds {}, resumed {} pages to {}, and restored docked placement",
        saved["bounds"], restored["resumed_from"], restored["total"]
    );
}

pub(super) fn verify_layout_crash(stop_at: Option<LayoutSavePoint>) {
    verify_layout_crash_case(stop_at, LayoutRecovery::Unchanged);
}

pub(super) fn verify_layout_rollback() {
    verify_layout_crash_case(
        Some(LayoutSavePoint::AfterReplace),
        LayoutRecovery::Previous,
    );
}

pub(super) fn verify_layout_staged_only() {
    verify_layout_crash_case(
        Some(LayoutSavePoint::AfterReplace),
        LayoutRecovery::StagedOnly,
    );
}

pub(super) fn verify_layout_lost_both() {
    verify_layout_crash_case(
        Some(LayoutSavePoint::AfterReplace),
        LayoutRecovery::LostBoth,
    );
}

pub(super) fn verify_layout_corrupt_final() {
    verify_layout_crash_case(
        Some(LayoutSavePoint::AfterReplace),
        LayoutRecovery::CorruptFinal,
    );
}

pub(super) fn verify_layout_truncated_final() {
    verify_layout_crash_case(
        Some(LayoutSavePoint::AfterReplace),
        LayoutRecovery::TruncatedFinal,
    );
}

pub(super) fn verify_layout_empty_final() {
    verify_layout_crash_case(
        Some(LayoutSavePoint::AfterReplace),
        LayoutRecovery::EmptyFinal,
    );
}

pub(super) fn verify_layout_unsupported_version() {
    verify_layout_crash_case(
        Some(LayoutSavePoint::AfterReplace),
        LayoutRecovery::UnsupportedVersion,
    );
}

pub(super) fn verify_layout_missing_panels() {
    verify_layout_crash_case(
        Some(LayoutSavePoint::AfterReplace),
        LayoutRecovery::MissingPanels,
    );
}

pub(super) fn verify_layout_array_panels() {
    verify_layout_crash_case(
        Some(LayoutSavePoint::AfterReplace),
        LayoutRecovery::ArrayPanels,
    );
}

pub(super) fn verify_layout_null_panels() {
    verify_layout_crash_case(
        Some(LayoutSavePoint::AfterReplace),
        LayoutRecovery::NullPanels,
    );
}

pub(super) fn verify_layout_string_panels() {
    verify_layout_crash_case(
        Some(LayoutSavePoint::AfterReplace),
        LayoutRecovery::StringPanels,
    );
}

pub(super) fn verify_layout_numeric_panels() {
    verify_layout_crash_case(
        Some(LayoutSavePoint::AfterReplace),
        LayoutRecovery::NumericPanels,
    );
}

pub(super) fn verify_layout_boolean_panels() {
    for value in [true, false] {
        verify_layout_crash_case(
            Some(LayoutSavePoint::AfterReplace),
            LayoutRecovery::BooleanPanels(value),
        );
    }
}

pub(super) fn verify_layout_missing_floating() {
    verify_layout_crash_case(
        Some(LayoutSavePoint::AfterReplace),
        LayoutRecovery::MissingFloating,
    );
}

pub(super) fn verify_layout_string_floating() {
    verify_layout_crash_case(
        Some(LayoutSavePoint::AfterReplace),
        LayoutRecovery::StringFloating,
    );
}

pub(super) fn verify_layout_numeric_floating() {
    verify_layout_crash_case(
        Some(LayoutSavePoint::AfterReplace),
        LayoutRecovery::NumericFloating,
    );
}

pub(super) fn verify_layout_null_floating() {
    verify_layout_crash_case(
        Some(LayoutSavePoint::AfterReplace),
        LayoutRecovery::NullFloating,
    );
}

pub(super) fn verify_layout_array_floating() {
    verify_layout_crash_case(
        Some(LayoutSavePoint::AfterReplace),
        LayoutRecovery::ArrayFloating,
    );
}

pub(super) fn verify_layout_object_floating() {
    verify_layout_crash_case(
        Some(LayoutSavePoint::AfterReplace),
        LayoutRecovery::ObjectFloating,
    );
}

pub(super) fn verify_layout_string_bounds() {
    verify_layout_crash_case(
        Some(LayoutSavePoint::AfterReplace),
        LayoutRecovery::StringBounds,
    );
}

pub(super) fn verify_layout_numeric_bounds() {
    verify_layout_crash_case(
        Some(LayoutSavePoint::AfterReplace),
        LayoutRecovery::NumericBounds,
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LayoutRecovery {
    Unchanged,
    Previous,
    StagedOnly,
    LostBoth,
    CorruptFinal,
    TruncatedFinal,
    EmptyFinal,
    UnsupportedVersion,
    MissingPanels,
    ArrayPanels,
    NullPanels,
    StringPanels,
    NumericPanels,
    BooleanPanels(bool),
    MissingFloating,
    StringFloating,
    NumericFloating,
    NullFloating,
    ArrayFloating,
    ObjectFloating,
    StringBounds,
    NumericBounds,
}

fn verify_layout_crash_case(stop_at: Option<LayoutSavePoint>, recovery: LayoutRecovery) {
    use std::io::{Seek, SeekFrom, Write};

    let root =
        std::env::temp_dir().join(format!("threex-dock-layout-crash-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let reference = dialog::seed(&root, true);
    let phase = match stop_at {
        None => "dock-layout-crash",
        Some(LayoutSavePoint::BeforeReplace) => "dock-layout-before-replace",
        Some(LayoutSavePoint::AfterReplace) => "dock-layout-after-replace",
    };
    let report_path = root.join(format!("{phase}.json"));
    let layout_path = root.join("workspace-layout.json");
    let marker = root.join("layout-save-checkpoint");
    let layout_ready = |report: &serde_json::Value| {
        let Some(committed) = layout_bounds(&layout_path) else {
            return false;
        };
        let temp = || {
            fs::read_to_string(&marker)
                .ok()
                .filter(|name| !name.is_empty())
                .map(|name| root.join(name))
        };
        match stop_at {
            None => committed == report["bounds"],
            Some(LayoutSavePoint::BeforeReplace) => {
                committed == report["previous"]
                    && committed != report["bounds"]
                    && temp()
                        .and_then(|path| layout_bounds(&path))
                        .is_some_and(|staged| staged == report["bounds"])
            }
            Some(LayoutSavePoint::AfterReplace) => {
                committed == report["bounds"]
                    && committed != report["previous"]
                    && temp().is_some_and(|path| !path.exists())
            }
        }
    };
    let result_root = root.join("document/asset-batch-results");
    let output_dir = || {
        fs::read_dir(&result_root)
            .ok()?
            .next()?
            .ok()
            .map(|entry| entry.path())
    };
    let running = super::kill_running_child(&root, phase, None, Duration::from_secs(35), || {
        let Some(report) = read_json(&report_path) else {
            return false;
        };
        let Some(output) = output_dir() else {
            return false;
        };
        layout_ready(&report)
            && output.join("page-00000001.stat").is_file()
            && !output.join("page-00000002.stat").exists()
            && has_staged_page(&output)
    });
    assert_eq!(running, 1);
    let saved = read_json(&report_path).unwrap();
    assert!(
        layout_ready(&saved),
        "layout was not at the requested publication boundary"
    );
    if recovery == LayoutRecovery::Previous {
        // Model loss of the unsynced directory change in the test fixture only.
        let previous = root.join("layout-previous-fixture.json");
        assert_eq!(layout_bounds(&previous).unwrap(), saved["previous"]);
        fs::copy(&previous, &layout_path).unwrap();
        assert_eq!(fs::read(&layout_path).unwrap(), fs::read(previous).unwrap());
    }
    let expected_bounds = layout_bounds(&layout_path).unwrap();
    let missing_layout = if matches!(
        recovery,
        LayoutRecovery::StagedOnly | LayoutRecovery::LostBoth
    ) {
        let staged = root.join(fs::read_to_string(&marker).unwrap());
        let staged_bytes = if recovery == LayoutRecovery::StagedOnly {
            let bytes = fs::read(&layout_path).unwrap();
            fs::rename(&layout_path, &staged).unwrap();
            assert_eq!(layout_bounds(&staged).unwrap(), saved["bounds"]);
            Some(bytes)
        } else {
            // The staging name disappeared at rename; simulate loss of the final name too.
            fs::remove_file(&layout_path).unwrap();
            assert!(!staged.exists());
            None
        };
        assert!(!layout_path.exists());
        Some((staged, staged_bytes))
    } else {
        None
    };
    let invalid_final = if matches!(
        recovery,
        LayoutRecovery::CorruptFinal
            | LayoutRecovery::TruncatedFinal
            | LayoutRecovery::EmptyFinal
            | LayoutRecovery::UnsupportedVersion
            | LayoutRecovery::MissingPanels
            | LayoutRecovery::ArrayPanels
            | LayoutRecovery::NullPanels
            | LayoutRecovery::StringPanels
            | LayoutRecovery::NumericPanels
            | LayoutRecovery::BooleanPanels(_)
            | LayoutRecovery::MissingFloating
            | LayoutRecovery::StringFloating
            | LayoutRecovery::NumericFloating
            | LayoutRecovery::NullFloating
            | LayoutRecovery::ArrayFloating
            | LayoutRecovery::ObjectFloating
            | LayoutRecovery::StringBounds
            | LayoutRecovery::NumericBounds
    ) {
        let staged = root.join(fs::read_to_string(&marker).unwrap());
        assert!(!staged.exists());
        let mut bytes = fs::read(&layout_path).unwrap();
        if matches!(
            recovery,
            LayoutRecovery::StringBounds | LayoutRecovery::NumericBounds
        ) {
            let mut layout: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(layout["version"], 1);
            let panel = &mut layout["panels"][WINDOW];
            assert_eq!(panel["floating"], true);
            assert!(panel["bounds"].is_object());
            panel["bounds"] = if recovery == LayoutRecovery::NumericBounds {
                serde_json::json!(42)
            } else {
                serde_json::Value::String(serde_json::to_string(&panel["bounds"]).unwrap())
            };
            bytes = serde_json::to_vec(&layout).unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
                layout
            );
        } else if matches!(
            recovery,
            LayoutRecovery::MissingFloating
                | LayoutRecovery::StringFloating
                | LayoutRecovery::NumericFloating
                | LayoutRecovery::NullFloating
                | LayoutRecovery::ArrayFloating
                | LayoutRecovery::ObjectFloating
        ) {
            let mut layout: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(layout["version"], 1);
            let panel = layout["panels"][WINDOW].as_object_mut().unwrap();
            assert_eq!(panel.remove("floating").unwrap(), true);
            if recovery == LayoutRecovery::StringFloating {
                panel.insert("floating".into(), serde_json::json!("true"));
            } else if recovery == LayoutRecovery::NumericFloating {
                panel.insert("floating".into(), serde_json::json!(1));
            } else if recovery == LayoutRecovery::NullFloating {
                panel.insert("floating".into(), serde_json::Value::Null);
            } else if recovery == LayoutRecovery::ArrayFloating {
                panel.insert("floating".into(), serde_json::json!([true]));
            } else if recovery == LayoutRecovery::ObjectFloating {
                panel.insert("floating".into(), serde_json::json!({"value": true}));
            }
            assert!(panel["bounds"].is_object());
            bytes = serde_json::to_vec(&layout).unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
                layout
            );
        } else if matches!(
            recovery,
            LayoutRecovery::MissingPanels
                | LayoutRecovery::ArrayPanels
                | LayoutRecovery::NullPanels
                | LayoutRecovery::StringPanels
                | LayoutRecovery::NumericPanels
                | LayoutRecovery::BooleanPanels(_)
        ) {
            let mut layout: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(layout["version"], 1);
            let panels = layout.as_object_mut().unwrap().remove("panels").unwrap();
            assert!(panels.is_object());
            if recovery == LayoutRecovery::ArrayPanels {
                layout["panels"] = serde_json::Value::Array(vec![panels]);
            } else if recovery == LayoutRecovery::NullPanels {
                layout["panels"] = serde_json::Value::Null;
            } else if recovery == LayoutRecovery::StringPanels {
                layout["panels"] =
                    serde_json::Value::String(serde_json::to_string(&panels).unwrap());
            } else if recovery == LayoutRecovery::NumericPanels {
                layout["panels"] = serde_json::json!(42);
            } else if let LayoutRecovery::BooleanPanels(value) = recovery {
                layout["panels"] = serde_json::Value::Bool(value);
            }
            bytes = serde_json::to_vec(&layout).unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
                layout
            );
        } else if recovery == LayoutRecovery::UnsupportedVersion {
            let field = b"\"version\":1,";
            let offset = bytes
                .windows(field.len())
                .position(|part| part == field)
                .unwrap();
            let mut expected: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            bytes[offset + field.len() - 2] = b'2';
            expected["version"] = serde_json::json!(2);
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
                expected
            );
        } else if recovery == LayoutRecovery::EmptyFinal {
            bytes.clear();
        } else if recovery == LayoutRecovery::TruncatedFinal {
            let field = b"\"width\":";
            let width = bytes
                .windows(field.len())
                .position(|part| part == field)
                .unwrap();
            bytes.truncate(width + field.len() + 1);
            assert!(
                serde_json::from_slice::<serde_json::Value>(&bytes)
                    .unwrap_err()
                    .is_eof()
            );
        } else {
            assert_eq!(bytes[0], b'{');
            bytes[0] = b'!';
        }
        fs::write(&layout_path, &bytes).unwrap();
        assert_eq!(
            fs::metadata(&layout_path).unwrap().len(),
            bytes.len() as u64
        );
        if recovery == LayoutRecovery::UnsupportedVersion {
            assert_eq!(layout_bounds(&layout_path).unwrap(), saved["bounds"]);
        } else {
            assert!(layout_bounds(&layout_path).is_none());
        }
        Some(bytes)
    } else {
        None
    };
    let output = output_dir().unwrap();
    assert!(has_staged_page(&output));
    assert!(!output.join("page-00000002.stat").exists());
    let committed = output.join("page-00000001.stat");
    let original = fs::read(&committed).unwrap();

    // If recovery tries to process the committed page again, source validation must fail.
    let path = root.join("asset-1");
    let mut reader = super::AssetReader::open(&path, reference).unwrap();
    let offset = reader.manifest().page(1).unwrap().offset;
    let mut source = super::OpenOptions::new().write(true).open(&path).unwrap();
    source.seek(SeekFrom::Start(offset)).unwrap();
    source.write_all(&[0xff]).unwrap();
    source.sync_all().unwrap();
    assert!(reader.read_page(1).is_err());
    drop(reader);
    drop(source);

    let restored = if let Some((staged, bytes)) = missing_layout {
        let restored = child(&root, "dock-layout-restore-docked");
        assert_eq!(restored["docked"], true);
        assert!(!layout_path.exists());
        if let Some(bytes) = bytes {
            assert_eq!(fs::read(staged).unwrap(), bytes);
        } else {
            assert!(!staged.exists());
        }
        restored
    } else if let Some(bytes) = invalid_final {
        let restored = child(&root, "dock-layout-restore-docked");
        assert_eq!(restored["docked"], true);
        assert_eq!(fs::read(&layout_path).unwrap(), bytes);
        restored
    } else {
        let restored = child(&root, "dock-layout-restore");
        assert_eq!(restored["bounds"], expected_bounds);
        restored
    };
    assert_eq!(restored["resumed_from"], running);
    assert_eq!(restored["total"], dialog::RETRY_PAGES);
    assert_eq!(fs::read(committed).unwrap(), original);
    assert!(!has_staged_page(&output));
    fs::remove_dir_all(root).unwrap();
    let (scenario, placement) = match recovery {
        LayoutRecovery::Unchanged => (phase, expected_bounds.to_string()),
        LayoutRecovery::Previous => ("dock-layout-rollback", expected_bounds.to_string()),
        LayoutRecovery::StagedOnly => {
            ("dock-layout-staged-only", "default docked placement".into())
        }
        LayoutRecovery::CorruptFinal => (
            "dock-layout-corrupt-final",
            "default docked placement".into(),
        ),
        LayoutRecovery::NumericBounds => (
            "dock-layout-numeric-bounds",
            "default docked placement".into(),
        ),
        LayoutRecovery::StringBounds => (
            "dock-layout-string-bounds",
            "default docked placement".into(),
        ),
        LayoutRecovery::ObjectFloating => (
            "dock-layout-object-floating",
            "default docked placement".into(),
        ),
        LayoutRecovery::ArrayFloating => (
            "dock-layout-array-floating",
            "default docked placement".into(),
        ),
        LayoutRecovery::NullFloating => (
            "dock-layout-null-floating",
            "default docked placement".into(),
        ),
        LayoutRecovery::NumericFloating => (
            "dock-layout-numeric-floating",
            "default docked placement".into(),
        ),
        LayoutRecovery::StringFloating => (
            "dock-layout-string-floating",
            "default docked placement".into(),
        ),
        LayoutRecovery::MissingFloating => (
            "dock-layout-missing-floating",
            "default docked placement".into(),
        ),
        LayoutRecovery::BooleanPanels(true) => (
            "dock-layout-boolean-panels true",
            "default docked placement".into(),
        ),
        LayoutRecovery::BooleanPanels(false) => (
            "dock-layout-boolean-panels false",
            "default docked placement".into(),
        ),
        LayoutRecovery::NumericPanels => (
            "dock-layout-numeric-panels",
            "default docked placement".into(),
        ),
        LayoutRecovery::StringPanels => (
            "dock-layout-string-panels",
            "default docked placement".into(),
        ),
        LayoutRecovery::NullPanels => {
            ("dock-layout-null-panels", "default docked placement".into())
        }
        LayoutRecovery::ArrayPanels => (
            "dock-layout-array-panels",
            "default docked placement".into(),
        ),
        LayoutRecovery::MissingPanels => (
            "dock-layout-missing-panels",
            "default docked placement".into(),
        ),
        LayoutRecovery::UnsupportedVersion => (
            "dock-layout-unsupported-version",
            "default docked placement".into(),
        ),
        LayoutRecovery::EmptyFinal => {
            ("dock-layout-empty-final", "default docked placement".into())
        }
        LayoutRecovery::TruncatedFinal => (
            "dock-layout-truncated-final",
            "default docked placement".into(),
        ),
        LayoutRecovery::LostBoth => ("dock-layout-lost-both", "default docked placement".into()),
    };
    println!(
        "Wry SIGKILL ({scenario}): restored {placement}, kept page 1 and completed pages 2–{}",
        restored["total"]
    );
}

fn has_staged_page(output: &Path) -> bool {
    fs::read_dir(output).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".stage-")
    })
}

fn read_json(path: &Path) -> Option<serde_json::Value> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn layout_bounds(path: &Path) -> Option<serde_json::Value> {
    let layout = read_json(path)?;
    let panel = &layout["panels"][WINDOW];
    let bounds = &panel["bounds"];
    (panel["floating"] == true && bounds.is_object())
        .then(|| serde_json::json!([bounds["x"], bounds["y"], bounds["width"], bounds["height"]]))
}
