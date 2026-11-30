//! Two real Tauri processes exercising persistent batch output.
use std::{
    borrow::Cow,
    fs::{self, File, OpenOptions},
    io::{Seek, SeekFrom, Write},
    path::Path,
    process::Command,
};
use tauri::{
    Manager, Runtime,
    utils::assets::{AssetKey, AssetsIter, CspHash},
};
use threex_core::{
    AssetId, AssetRef,
    asset_pages::{PageDescriptor, page_hash},
    hierarchy_asset::encode_page_manifest,
    lod_hierarchy::{LodHierarchy, LodNode},
};
use threex_storage::{asset_batch::BatchMode, asset_pages::AssetReader};
use threex_tauri_host::{Access, AssetBatchSpec, HostConfig, IpcHost, WindowGrant};

#[cfg(feature = "asset-job-dialog")]
#[path = "asset_batch_smoke/dialog.rs"]
mod dialog;

#[cfg(feature = "asset-job-dialog")]
#[path = "asset_batch_smoke/docking.rs"]
mod docking;

#[cfg(feature = "asset-job-dialog")]
#[tauri::command]
async fn batch_smoke_change_selection(app: tauri::AppHandle, clear: bool) -> Result<(), String> {
    // Leave time for the genuine native sheet to appear before the other WebView changes selection.
    std::thread::sleep(std::time::Duration::from_secs(3));
    app.get_webview_window("main")
        .ok_or("viewport missing")?
        .eval(format!("window.changeDialogSelection({clear})"))
        .map_err(|error| error.to_string())
}

const WINDOW: &str = "asset-jobs";
const PAGES: usize = 1536;
const REGISTRATION_PAGES: usize = 512;
struct Assets;
impl<R: Runtime> tauri::Assets<R> for Assets {
    fn get(&self, key: &AssetKey) -> Option<Cow<'_, [u8]>> {
        Some(Cow::Borrowed(match key.as_ref() {
            "/index.html" | "/dock-jobs.html" => include_bytes!("window_asset_batch.html"),
            "/native-asset-batch.js" => {
                include_bytes!("../../../packages/threex/native-asset-batch.js")
            }
            "/native-asset-jobs.js" => {
                include_bytes!("../../../packages/threex/native-asset-jobs.js")
            }
            "/native-workspace-panel.js" => {
                include_bytes!("../../../packages/threex/native-workspace-panel.js")
            }
            "/asset-jobs-docking.js" => include_bytes!("asset_batch_smoke/docking.js"),
            "/viewport.html" => include_bytes!("asset_batch_smoke/viewport.html"),
            "/native-picking.js" => include_bytes!("../../../packages/threex/native-picking.js"),
            _ => return None,
        }))
    }
    fn iter(&self) -> Box<AssetsIter<'_>> {
        Box::new(std::iter::empty())
    }
    fn csp_hashes(&self, _: &AssetKey) -> Box<dyn Iterator<Item = CspHash<'_>> + '_> {
        Box::new(std::iter::empty())
    }
}

fn metadata(pages: usize) -> (AssetRef, Vec<u8>, Vec<u8>) {
    let mut page: Vec<_> = [0f32, 0., 0., 1., 0., 0., 0., 1., 0.]
        .into_iter()
        .flat_map(f32::to_le_bytes)
        .collect();
    for _ in 0..256 {
        page.extend([0u32, 1, 2].into_iter().flat_map(u32::to_le_bytes));
    }
    let tree = LodHierarchy::new(
        (0..=pages)
            .map(|index| LodNode {
                bounds: [0., 0., 0., 1., 1., 0.],
                error: 0.,
                page: index as u32,
                children: if index == 0 {
                    (1..=pages).collect()
                } else {
                    vec![]
                },
            })
            .collect(),
        pages + 1,
    )
    .unwrap();
    let descriptor = PageDescriptor {
        offset: 0,
        length: page.len() as u64,
        vertices: 3,
        indices: 768,
        error: 0.,
        hash: page_hash(&page),
    };
    let (reference, metadata) = encode_page_manifest(
        AssetId::from_bytes([83; 16]).unwrap(),
        1,
        &tree,
        &vec![descriptor; pages + 1],
    )
    .unwrap();
    (reference, metadata, page)
}

struct Run {
    report: std::path::PathBuf,
    wait_for_kill: bool,
}
#[tauri::command]
async fn batch_smoke_report(
    app: tauri::AppHandle,
    report: serde_json::Value,
) -> Result<(), String> {
    let run = app.state::<Run>();
    let staged = run.report.with_extension("tmp");
    fs::write(&staged, report.to_string())
        .and_then(|()| fs::rename(staged, &run.report))
        .map_err(|error| error.to_string())?;
    if run.wait_for_kill && report["running"].as_u64().is_some() {
        return Ok(());
    }
    app.state::<IpcHost>()
        .shutdown()
        .await
        .map_err(|error| error.code)?;
    app.exit(if report["error"].is_null() { 0 } else { 1 });
    Ok(())
}

static CHECKPOINT: std::sync::OnceLock<(String, std::path::PathBuf)> = std::sync::OnceLock::new();

fn stop_at_checkpoint(point: &str, id: u32, staged: &Path) {
    if id == 2
        && let Some((expected, root)) = CHECKPOINT.get()
        && expected == point
    {
        // Keep the pre-sync test's coordination writes outside the output directory.
        let marker = if matches!(point, "published" | "after_replace") {
            root.join(format!("{point}-checkpoint"))
        } else {
            staged.parent().unwrap().join(".crash-checkpoint")
        };
        let pending = marker.with_extension("pending");
        fs::write(&pending, staged.file_name().unwrap().as_encoded_bytes()).unwrap();
        fs::rename(pending, marker).unwrap();
        loop {
            std::thread::park();
        }
    }
}

fn config() -> HostConfig {
    let mut config = HostConfig::default();
    config.windows.push(WindowGrant {
        label: WINDOW.into(),
        access: Access::ReadOnly,
    });
    config
}

fn seed_jobs(root: &Path, reference: AssetRef) {
    let host =
        tauri::async_runtime::block_on(IpcHost::open(root.join("document"), config())).unwrap();
    let register = |mode, name, limit| {
        host.register_asset_batch(
            WINDOW,
            AssetBatchSpec {
                source: root.join(if name == "obj" {
                    "geometry-obj"
                } else {
                    "geometry"
                }),
                reference,
                output: root.join(name),
                mode,
                memory_limit: limit,
            },
        )
        .unwrap()
    };
    assert_eq!(register(BatchMode::Analyze, "analysis", 4 << 20), "1");
    assert_eq!(register(BatchMode::ExportObj, "obj", 4 << 20), "2");
    assert_eq!(register(BatchMode::Analyze, "limited", 64), "3");
    tauri::async_runtime::block_on(host.shutdown()).unwrap();
}

fn window(root: &Path, phase: &str, checkpoint: Option<String>) {
    if let Some(checkpoint) = checkpoint {
        CHECKPOINT.set((checkpoint, root.into())).unwrap();
        threex_storage::asset_batch::crash_smoke::install(stop_at_checkpoint);
    }
    let host =
        tauri::async_runtime::block_on(IpcHost::open(root.join("document"), config())).unwrap();
    let dialog_case = phase.starts_with("dialog-");
    let dock_case = phase == "dock-jobs" || phase.starts_with("dock-layout-");
    #[cfg(feature = "asset-job-dialog")]
    if dock_case {
        docking::connect(&host, root, phase);
    }
    #[cfg(feature = "asset-job-dialog")]
    if dialog_case {
        dialog::connect(&host, root, phase);
    }
    let restored = if matches!(
        phase,
        "resume" | "resume-registration" | "resume-retry" | "repair-crash"
    ) {
        serde_json::from_slice::<serde_json::Value>(&fs::read(root.join("expected.json")).unwrap())
            .unwrap()
    } else {
        serde_json::Value::Null
    };
    #[cfg(feature = "asset-job-dialog")]
    if phase == "register" {
        host.set_asset_batch_selection(
            WINDOW,
            Some(threex_tauri_host::AssetBatchSelection {
                source: root.join("geometry"),
                reference: metadata(REGISTRATION_PAGES).0,
                memory_limit: 4 << 20,
            }),
        )
        .unwrap();
    }
    #[cfg(feature = "asset-job-dialog")]
    let pages_override = matches!(
        phase,
        "dialog-retry" | "dialog-retry-crash" | "resume-retry" | "repair-crash"
    )
    .then_some(dialog::RETRY_PAGES);
    #[cfg(not(feature = "asset-job-dialog"))]
    let pages_override = None;
    let pages = if dialog_case {
        1
    } else if matches!(phase, "register" | "resume-registration") {
        REGISTRATION_PAGES
    } else {
        PAGES
    };
    // Full debug-mode recovery includes two sets of 1536 durable page writes.
    let timeout_secs = if phase == "resume" { 180 } else { 80 };
    let config = serde_json::json!({
        "phase": phase, "pages": pages_override.unwrap_or(pages), "restored": restored,
        "timeoutMs": timeout_secs * 1000,
    });
    let host_handler = threex_tauri_host::invoke_handler();
    let reporter: fn(tauri::ipc::Invoke<tauri::Wry>) -> bool =
        tauri::generate_handler![batch_smoke_report];
    #[cfg(feature = "asset-job-dialog")]
    let change_selection: fn(tauri::ipc::Invoke<tauri::Wry>) -> bool =
        tauri::generate_handler![batch_smoke_change_selection];
    let builder = tauri::Builder::default();
    #[cfg(feature = "asset-job-dialog")]
    let builder = builder.plugin(tauri_plugin_dialog::init());
    #[cfg(feature = "asset-job-dialog")]
    let builder = if dock_case {
        docking::configure(builder, root, phase)
    } else {
        builder
    };
    #[cfg(feature = "asset-job-dialog")]
    let dock_smoke: fn(tauri::ipc::Invoke<tauri::Wry>) -> bool =
        tauri::generate_handler![docking::dock_job_smoke];
    builder
        .manage(host)
        .manage(Run {
            report: root.join(format!("{phase}.json")),
            wait_for_kill: phase.starts_with("crash-")
                || matches!(
                    phase,
                    "dock-layout-crash"
                        | "dock-layout-before-replace"
                        | "dock-layout-after-replace"
                )
                || matches!(phase, "dialog-retry-crash" | "repair-crash"),
        })
        .invoke_handler(move |invoke| {
            #[cfg(feature = "asset-job-dialog")]
            if dock_case && invoke.message.command() == "dock_job_smoke" {
                return dock_smoke(invoke);
            }
            #[cfg(feature = "asset-job-dialog")]
            if invoke.message.command() == "batch_smoke_change_selection" {
                return change_selection(invoke);
            }
            if invoke.message.command() == "batch_smoke_report" {
                reporter(invoke)
            } else {
                host_handler(invoke)
            }
        })
        .setup(move |app| {
            if dialog_case || dock_case {
                tauri::WebviewWindowBuilder::new(
                    app,
                    "main",
                    tauri::WebviewUrl::App("viewport.html".into()),
                )
                .initialization_script(format!("window.showDockedJobs = {dock_case};"))
                .title("ThreeX Viewport")
                .inner_size(
                    if dock_case { 440. } else { 320. },
                    if dock_case { 460. } else { 220. },
                )
                .background_throttling(tauri::utils::config::BackgroundThrottlingPolicy::Disabled)
                .build()?;
            }
            if dock_case {
                app.state::<threex_tauri_host::WorkspacePanels>()
                    .restore(app.handle())?;
            }
            if !dock_case {
                tauri::WebviewWindowBuilder::new(
                    app,
                    WINDOW,
                    tauri::WebviewUrl::App("index.html".into()),
                )
                .title("ThreeX Asset Batch")
                .inner_size(440., 350.)
                .background_throttling(tauri::utils::config::BackgroundThrottlingPolicy::Disabled)
                .initialization_script(format!("window.batchConfig = {config};"))
                .build()?;
            }
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(timeout_secs + 10));
                eprintln!("WebView verification timed out");
                handle.exit(1);
            });
            Ok(())
        })
        .build(tauri::test::mock_context(Assets))
        .unwrap()
        .run(threex_tauri_host::WorkspacePanels::on_run_event);
}

fn child(root: &Path, phase: &str) -> serde_json::Value {
    let status = Command::new(std::env::current_exe().unwrap())
        .arg(root)
        .arg(phase)
        .status()
        .unwrap();
    let report = fs::read(root.join(format!("{phase}.json"))).expect("WebView report missing");
    assert!(status.success(), "{}", String::from_utf8_lossy(&report));
    serde_json::from_slice(&report).unwrap()
}

fn kill_running_child(
    root: &Path,
    phase: &str,
    checkpoint: Option<&str>,
    timeout: std::time::Duration,
    ready: impl Fn() -> bool,
) -> u64 {
    use std::time::{Duration, Instant};
    let signal = root.join(format!("{phase}.json"));
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.arg(root).arg(phase).args(checkpoint);
    let mut process = command.spawn().unwrap();
    let deadline = Instant::now() + timeout;
    while !ready() && Instant::now() < deadline {
        assert!(
            process.try_wait().unwrap().is_none(),
            "{phase} exited before readiness"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    process.kill().unwrap();
    let status = process.wait().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(status.signal(), Some(9));
    }
    #[cfg(not(unix))]
    assert!(!status.success());
    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(signal).expect("WebView did not report running progress"))
            .unwrap();
    report["running"]
        .as_u64()
        .unwrap_or_else(|| panic!("missing running status: {report}"))
}

fn crash_child(root: &Path, mode: &str, extension: &str, checkpoint: Option<&str>) -> u64 {
    let phase = format!("crash-{mode}");
    let signal = root.join(format!("{phase}.json"));
    let output = root.join(mode);
    let marker = output.join(".crash-checkpoint");
    let observed = kill_running_child(
        root,
        &phase,
        checkpoint,
        std::time::Duration::from_secs(30),
        || signal.exists() && (checkpoint.is_none() || marker.exists()),
    );
    let committed = (1..=PAGES as u64)
        .take_while(|id| output.join(format!("page-{id:08x}.{extension}")).is_file())
        .count() as u64;
    assert!(observed > 0 && committed >= observed && committed < PAGES as u64);
    assert_eq!(
        fs::read_dir(&output)
            .unwrap()
            .filter(|entry| {
                entry
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("page-")
            })
            .count() as u64,
        committed
    );
    if let Some(point) = checkpoint {
        let name = fs::read_to_string(marker).unwrap();
        assert!(name.starts_with(".stage-"));
        let staged = fs::read(output.join(name)).unwrap();
        let final_page = output.join(format!("page-00000002.{extension}"));
        if point == "writing" {
            assert_eq!(committed, 1);
            assert!(!final_page.exists());
            assert!(
                String::from_utf8(staged)
                    .unwrap()
                    .ends_with("0000000000000000\n")
            );
        } else {
            assert_eq!(committed, 2);
            assert_eq!(fs::read(final_page).unwrap(), staged);
        }
    }
    committed
}

fn main() {
    let mut args = std::env::args_os().skip(1);
    let first_arg = args.next();
    match first_arg.as_deref().and_then(|arg| arg.to_str()) {
        Some("--crash-boundaries") => {
            for point in ["writing", "committed"] {
                verify_restart(true, Some(point));
            }
        }
        #[cfg(feature = "asset-job-dialog")]
        Some("--register") => verify_registration(),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dock-jobs") => docking::verify(),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dock-layout") => docking::verify_layout(),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dock-layout-crash") => docking::verify_layout_crash(None),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dock-layout-before-replace") => {
            docking::verify_layout_crash(Some(threex_tauri_host::LayoutSavePoint::BeforeReplace))
        }
        #[cfg(feature = "asset-job-dialog")]
        Some("--dock-layout-after-replace") => {
            docking::verify_layout_crash(Some(threex_tauri_host::LayoutSavePoint::AfterReplace))
        }
        #[cfg(feature = "asset-job-dialog")]
        Some("--dock-layout-rollback") => docking::verify_layout_rollback(),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dock-layout-staged-only") => docking::verify_layout_staged_only(),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dock-layout-lost-both") => docking::verify_layout_lost_both(),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dock-layout-corrupt-final") => docking::verify_layout_corrupt_final(),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dock-layout-truncated-final") => docking::verify_layout_truncated_final(),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dock-layout-empty-final") => docking::verify_layout_empty_final(),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dock-layout-unsupported-version") => docking::verify_layout_unsupported_version(),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dock-layout-missing-panels") => docking::verify_layout_missing_panels(),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dock-layout-array-panels") => docking::verify_layout_array_panels(),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dock-layout-null-panels") => docking::verify_layout_null_panels(),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dock-layout-string-panels") => docking::verify_layout_string_panels(),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dock-layout-numeric-panels") => docking::verify_layout_numeric_panels(),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dock-layout-boolean-panels") => docking::verify_layout_boolean_panels(),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dock-layout-missing-floating") => docking::verify_layout_missing_floating(),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dock-layout-string-floating") => docking::verify_layout_string_floating(),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dock-layout-numeric-floating") => docking::verify_layout_numeric_floating(),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dock-layout-null-floating") => docking::verify_layout_null_floating(),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dock-layout-array-floating") => docking::verify_layout_array_floating(),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dock-layout-object-floating") => docking::verify_layout_object_floating(),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dock-layout-string-bounds") => docking::verify_layout_string_bounds(),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dock-layout-numeric-bounds") => docking::verify_layout_numeric_bounds(),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-selection") => dialog::verify(),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry") => dialog::verify_retry(None, None),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-crash") => dialog::verify_retry(Some("writing"), None),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-committed-crash") => dialog::verify_retry(Some("committed"), None),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-published-crash") => dialog::verify_retry(Some("published"), None),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-lost-name") => {
            dialog::verify_retry(Some("published"), Some(dialog::LostNames::Final))
        }
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-lost-temporary") => {
            dialog::verify_retry(Some("published"), Some(dialog::LostNames::Temporary))
        }
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-corrupt-final") => {
            dialog::verify_retry(Some("published"), Some(dialog::LostNames::CorruptFinal))
        }
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-repair-crash") => dialog::verify_retry(
            Some("published"),
            Some(dialog::LostNames::CrashBeforeReplace),
        ),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-replaced-crash") => dialog::verify_retry(
            Some("published"),
            Some(dialog::LostNames::CrashAfterReplace),
        ),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-rollback") => dialog::verify_retry(
            Some("published"),
            Some(dialog::LostNames::RestoreCorruptFinal),
        ),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-repair-stage-only") => dialog::verify_retry(
            Some("published"),
            Some(dialog::LostNames::RestoreRepairStage),
        ),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-repair-lost-both") => {
            dialog::verify_retry(Some("published"), Some(dialog::LostNames::LoseRepairOutput))
        }
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-corrupt-replacement") => dialog::verify_retry(
            Some("published"),
            Some(dialog::LostNames::CorruptRepairOutput),
        ),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-truncated-replacement") => dialog::verify_retry(
            Some("published"),
            Some(dialog::LostNames::TruncateRepairOutput),
        ),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-truncated-header") => dialog::verify_retry(
            Some("published"),
            Some(dialog::LostNames::TruncateRepairHeader),
        ),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-empty-replacement") => dialog::verify_retry(
            Some("published"),
            Some(dialog::LostNames::EmptyRepairOutput),
        ),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-corrupt-checksum") => dialog::verify_retry(
            Some("published"),
            Some(dialog::LostNames::CorruptRepairChecksum),
        ),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-wrong-page") => {
            dialog::verify_retry(Some("published"), Some(dialog::LostNames::WrongRepairPage))
        }
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-wrong-vertices") => dialog::verify_retry(
            Some("published"),
            Some(dialog::LostNames::WrongRepairVertexCount),
        ),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-wrong-triangles") => dialog::verify_retry(
            Some("published"),
            Some(dialog::LostNames::WrongRepairTriangleCount),
        ),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-wrong-area") => {
            dialog::verify_retry(Some("published"), Some(dialog::LostNames::WrongRepairArea))
        }
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-wrong-size") => {
            dialog::verify_retry(Some("published"), Some(dialog::LostNames::WrongRepairSize))
        }
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-invalid-format") => dialog::verify_retry(
            Some("published"),
            Some(dialog::LostNames::InvalidRepairFormat),
        ),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-invalid-header-terminator") => dialog::verify_retry(
            Some("published"),
            Some(dialog::LostNames::InvalidRepairHeaderTerminator),
        ),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-invalid-header-delimiter") => dialog::verify_retry(
            Some("published"),
            Some(dialog::LostNames::InvalidRepairHeaderDelimiter),
        ),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-invalid-header-utf8") => dialog::verify_retry(
            Some("published"),
            Some(dialog::LostNames::InvalidRepairHeaderUtf8),
        ),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-header-nul") => {
            dialog::verify_retry(Some("published"), Some(dialog::LostNames::RepairHeaderNul))
        }
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-invalid-hex") => dialog::verify_retry(
            Some("published"),
            Some(dialog::LostNames::InvalidRepairHexDigit),
        ),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-uppercase-hex") => dialog::verify_retry(
            Some("published"),
            Some(dialog::LostNames::UppercaseRepairHexDigit),
        ),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-signed-hex") => dialog::verify_retry(
            Some("published"),
            Some(dialog::LostNames::SignedRepairHexField),
        ),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-header-tab") => {
            dialog::verify_retry(Some("published"), Some(dialog::LostNames::RepairHeaderTab))
        }
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-header-cr") => {
            dialog::verify_retry(Some("published"), Some(dialog::LostNames::RepairHeaderCr))
        }
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-header-crlf") => {
            dialog::verify_retry(Some("published"), Some(dialog::LostNames::RepairHeaderCrlf))
        }
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-header-crlf-matching-size") => dialog::verify_retry(
            Some("published"),
            Some(dialog::LostNames::RepairHeaderCrlfMatchingSize),
        ),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-crlf-matching-checksum") => dialog::verify_retry(
            Some("published"),
            Some(dialog::LostNames::RepairHeaderCrlfMatchingChecksum),
        ),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-trailing-space") => dialog::verify_retry(
            Some("published"),
            Some(dialog::LostNames::RepairHeaderTrailingSpace),
        ),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-leading-space") => dialog::verify_retry(
            Some("published"),
            Some(dialog::LostNames::RepairHeaderLeadingSpace),
        ),
        #[cfg(feature = "asset-job-dialog")]
        Some("--dialog-retry-lost-both") => {
            dialog::verify_retry(Some("published"), Some(dialog::LostNames::Both))
        }
        Some("--crash") => verify_restart(true, None),
        None if first_arg.is_none() => verify_restart(false, None),
        _ => window(
            Path::new(&first_arg.unwrap()),
            args.next().unwrap().to_str().unwrap(),
            args.next().map(|arg| arg.into_string().unwrap()),
        ),
    }
}

#[cfg(feature = "asset-job-dialog")]
fn verify_registration() {
    let root = std::env::temp_dir().join(format!("threex-register-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let chosen = root.join("obj-destination");
    fs::create_dir(&chosen).unwrap();
    let (_, bytes, page) = metadata(REGISTRATION_PAGES);
    let mut source = File::create(root.join("geometry")).unwrap();
    source.write_all(&bytes).unwrap();
    for _ in 0..=REGISTRATION_PAGES {
        source.write_all(&page).unwrap();
    }
    source.sync_all().unwrap();
    drop(source);
    println!(
        "Choose this folder in the native dialog: {}",
        chosen.display()
    );
    let paused = child(&root, "register");
    let analysis = paused["analysis"].as_u64().unwrap();
    let obj = paused["obj"].as_u64().unwrap();
    assert!(
        analysis > 0
            && analysis < REGISTRATION_PAGES as u64
            && obj > 0
            && obj < REGISTRATION_PAGES as u64
    );
    let mut destinations = fs::read_dir(&chosen).unwrap();
    let exported = destinations.next().unwrap().unwrap().path();
    assert!(destinations.next().is_none());
    let first = fs::read(exported.join("page-00000001.obj")).unwrap();
    fs::write(
        root.join("expected.json"),
        serde_json::json!({"analysis":analysis, "obj":obj}).to_string(),
    )
    .unwrap();
    let resumed = child(&root, "resume-registration");
    assert_eq!(resumed["analysis"], REGISTRATION_PAGES);
    assert_eq!(resumed["obj"], REGISTRATION_PAGES);
    assert_eq!(resumed["restored"], true);
    assert_eq!(fs::read(exported.join("page-00000001.obj")).unwrap(), first);
    assert!(
        exported
            .join(format!("page-{REGISTRATION_PAGES:08x}.obj"))
            .is_file()
    );
    println!("PASS selected asset registration: analysis={analysis} obj={obj}; resumed {resumed}");
    fs::remove_dir_all(root).unwrap();
}

fn verify_restart(crash: bool, checkpoint: Option<&str>) {
    let root = std::env::temp_dir().join(format!("threex-window-batch-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let (reference, bytes, page) = metadata(PAGES);
    let path = root.join("geometry");
    let mut file = File::create(&path).unwrap();
    file.write_all(&bytes).unwrap();
    for _ in 0..=PAGES {
        file.write_all(&page).unwrap();
    }
    file.sync_all().unwrap();
    drop(file);
    let obj_path = root.join("geometry-obj");
    fs::copy(&path, &obj_path).unwrap();
    seed_jobs(&root, reference);
    let (analysis, obj) = if crash {
        (
            crash_child(&root, "analysis", "stat", checkpoint),
            crash_child(&root, "obj", "obj", checkpoint),
        )
    } else {
        let paused = child(&root, "pause");
        (
            paused["analysis"].as_u64().unwrap(),
            paused["obj"].as_u64().unwrap(),
        )
    };
    let mut committed_outputs = Vec::new();
    for (source, completed, mode, extension) in [
        (&path, analysis, "analysis", "stat"),
        (&obj_path, obj, "obj", "obj"),
    ] {
        let output = root.join(mode);
        for id in 1..=completed {
            let final_page = output.join(format!("page-{id:08x}.{extension}"));
            let hash = page_hash(&fs::read(&final_page).unwrap());
            committed_outputs.push((final_page, hash));
        }
        if checkpoint.is_some() {
            fs::write(output.join(".stage-not-a-batch-file"), b"unrelated").unwrap();
            fs::create_dir(output.join(".stage-1-0")).unwrap();
            #[cfg(unix)]
            std::os::unix::fs::symlink(
                &committed_outputs.last().unwrap().0,
                output.join(".stage-1-1"),
            )
            .unwrap();
        }
        let mut reader = AssetReader::open(source, reference).unwrap();
        let mut file = OpenOptions::new().write(true).open(source).unwrap();
        for id in 1..=completed as u32 {
            file.seek(SeekFrom::Start(reader.manifest().page(id).unwrap().offset))
                .unwrap();
            file.write_all(&[0xff]).unwrap();
        }
        file.sync_all().unwrap();
        for id in 1..=completed as u32 {
            assert!(reader.read_page(id).is_err());
        }
    }
    fs::write(
        root.join("expected.json"),
        serde_json::json!({"analysis":analysis, "obj":obj}).to_string(),
    )
    .unwrap();
    let resumed = child(&root, "resume");
    assert_eq!(resumed["analysis"], PAGES);
    assert_eq!(resumed["obj"], PAGES);
    assert_eq!(resumed["memory_rejected"], true);
    assert_eq!(resumed["restored"], true);
    for (path, hash) in committed_outputs {
        assert_eq!(page_hash(&fs::read(path).unwrap()), hash);
    }
    if checkpoint.is_some() {
        for mode in ["analysis", "obj"] {
            let output = root.join(mode);
            let staged = fs::read_to_string(output.join(".crash-checkpoint")).unwrap();
            assert!(!output.join(staged).exists());
            assert_eq!(
                fs::read(output.join(".stage-not-a-batch-file")).unwrap(),
                b"unrelated"
            );
            assert!(output.join(".stage-1-0").is_dir());
            #[cfg(unix)]
            assert!(output.join(".stage-1-1").is_symlink());
        }
    }
    let output_hashes = || {
        ["analysis", "obj"].map(|mode| {
            let ext = if mode == "analysis" { "stat" } else { "obj" };
            (1..=PAGES)
                .map(|id| {
                    let path = root.join(mode).join(format!("page-{id:08x}.{ext}"));
                    page_hash(&fs::read(path).unwrap())
                })
                .collect::<Vec<_>>()
        })
    };
    let before_release = output_hashes();
    assert_eq!(child(&root, "release")["released"], true);
    assert_eq!(child(&root, "empty")["empty"], true);
    assert_eq!(output_hashes(), before_release);
    assert!(!root.join("limited").exists());
    println!(
        "PASS WebviewWindow restart: before restart (forced={crash}, checkpoint={checkpoint:?}) analysis={analysis} obj={obj}; resumed {resumed}; released=true; outputs_preserved=true"
    );
    fs::remove_dir_all(root).unwrap();
}
