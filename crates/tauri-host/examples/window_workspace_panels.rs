//! Run a workspace with a dockable Document inspector, or exercise its real Wry windows.
use std::{borrow::Cow, path::PathBuf, sync::Mutex, time::Duration};
use tauri::{
    Manager, Runtime,
    utils::assets::{AssetKey, AssetsIter, CspHash},
};
use threex_tauri_host::{Access, HostConfig, IpcHost, PanelConfig, WindowGrant, WorkspacePanels};

const PANEL: &str = "document-panel";

#[path = "workspace_panels/selection.rs"]
mod selection;

struct Assets {
    smoke: bool,
    selection_smoke: bool,
}
impl<R: Runtime> tauri::Assets<R> for Assets {
    fn get(&self, key: &AssetKey) -> Option<Cow<'_, [u8]>> {
        Some(Cow::Borrowed(match key.as_ref() {
            "/index.html" | "/panel.html" => include_bytes!("window_workspace_panels.html"),
            "/saved-changes.js" => include_bytes!("workspace_panels/saved-changes.js"),
            "/edit-proposal.js" => include_bytes!("workspace_panels/edit-proposal.js"),
            "/native-workspace-panel.js" => {
                include_bytes!("../../../packages/threex/native-workspace-panel.js")
            }
            "/viewport.html" if self.selection_smoke => {
                include_bytes!("workspace_panels/selection_viewport.html")
            }
            "/native-picking.js" if self.selection_smoke => {
                include_bytes!("../../../packages/threex/native-picking.js")
            }
            "/smoke.js" if self.selection_smoke => {
                include_bytes!("workspace_panels/selection-smoke.js")
            }
            "/smoke.js" if self.smoke => include_bytes!("workspace_panels/smoke.js"),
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

#[derive(Default)]
struct Smoke(Mutex<Vec<serde_json::Value>>);

#[tauri::command]
async fn panel_smoke(
    app: tauri::AppHandle,
    webview: tauri::Webview,
    state: tauri::State<'_, Smoke>,
    action: String,
    value: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    match (webview.label(), action.as_str()) {
        ("viewport", "ready") => state.0.lock().unwrap().push(serde_json::json!("viewport")),
        ("main", "pick-first" | "pick-second" | "pick-miss" | "clear-selection") => {
            let script = match action.as_str() {
                "pick-first" => "document.querySelector('[data-x=\"0.2\"]').click()",
                "pick-second" => "document.querySelector('[data-x=\"4.2\"]').click()",
                "pick-miss" => "document.getElementById('miss').click()",
                _ => "document.body.dispatchEvent(new KeyboardEvent('keydown', {key:'Escape'}))",
            };
            app.get_webview_window("viewport")
                .ok_or("viewport missing")?
                .eval(script)
                .map_err(|e| e.to_string())?;
        }
        ("main", "selection-done") if app.get_webview_window("viewport").is_some() => {
            println!(
                "Wry: viewport picks reached the inspector; changed and cleared selections rejected old proposals"
            );
            app.exit(0);
        }
        (PANEL, "report") => {
            let window = app.get_webview_window(PANEL).ok_or("panel missing")?;
            if window.label() != webview.window().label() || app.webview_windows().len() != 2 {
                return Err("panel is not a standalone window".into());
            }
            state.0.lock().unwrap().push(value.ok_or("missing report")?);
        }
        ("main", "reports") => return Ok(serde_json::json!(*state.0.lock().unwrap())),
        ("main", "close") => app
            .get_webview_window(PANEL)
            .ok_or("panel missing")?
            .close()
            .map_err(|e| e.to_string())?,
        ("main" | PANEL, "fail") => {
            eprintln!("workspace panel smoke failed: {value:?}");
            app.exit(1);
        }
        ("main", "done") if app.get_webview_window(PANEL).is_none() => {
            println!(
                "Wry: docking, shared edits, replay, saved comparisons, proposal review, stale rejection and undo passed"
            );
            app.exit(0);
        }
        _ => return Err("unsupported smoke request".into()),
    }
    Ok(serde_json::Value::Null)
}

fn main() {
    let arg = std::env::args_os()
        .nth(1)
        .expect("provide a Document directory or --smoke");
    let selection_smoke = arg == "--selection-smoke";
    let smoke = arg == "--smoke" || selection_smoke;
    let root = if smoke {
        std::env::temp_dir().join(format!("threex-workspace-panels-{}", std::process::id()))
    } else {
        PathBuf::from(arg)
    };
    std::fs::create_dir_all(&root).unwrap();
    if selection_smoke {
        selection::seed(&root);
    }

    let mut windows = vec![
        WindowGrant {
            label: "main".into(),
            access: Access::Editor,
        },
        WindowGrant {
            label: PANEL.into(),
            access: Access::ReadOnly,
        },
    ];
    if selection_smoke {
        windows.push(WindowGrant {
            label: "viewport".into(),
            access: Access::ReadOnly,
        });
    }
    let host = tauri::async_runtime::block_on(IpcHost::open(
        root.clone(),
        HostConfig {
            windows,
            ..Default::default()
        },
    ))
    .unwrap();
    if selection_smoke {
        selection::connect(&host, &root);
    }
    let routes = WorkspacePanels::new(
        "main",
        vec![PanelConfig {
            label: PANEL.into(),
            page: "panel.html".into(),
            title: "ThreeX".into(),
        }],
    )
    .unwrap()
    .with_layout_file(root.join("workspace-layout.json"))
    .unwrap();
    let handler = threex_tauri_host::invoke_handler();
    let smoke_handler: fn(tauri::ipc::Invoke<tauri::Wry>) -> bool =
        tauri::generate_handler![panel_smoke];
    let builder = tauri::Builder::default().manage(host).manage(routes);
    let builder = if smoke {
        builder.manage(Smoke::default())
    } else {
        builder
    };
    let app = builder
        .on_window_event(WorkspacePanels::on_window_event)
        .invoke_handler(move |invoke| {
            if smoke && invoke.message.command() == "panel_smoke" {
                smoke_handler(invoke)
            } else {
                handler(invoke)
            }
        })
        .setup(move |app| {
            tauri::WebviewWindowBuilder::new(
                app,
                "main",
                tauri::WebviewUrl::App("index.html".into()),
            )
            .title("ThreeX")
            .inner_size(640., 420.)
            .background_throttling(tauri::utils::config::BackgroundThrottlingPolicy::Disabled)
            .build()?;
            if selection_smoke {
                tauri::WebviewWindowBuilder::new(
                    app,
                    "viewport",
                    tauri::WebviewUrl::App("viewport.html".into()),
                )
                .title("ThreeX Viewport")
                .inner_size(320., 220.)
                .background_throttling(tauri::utils::config::BackgroundThrottlingPolicy::Disabled)
                .build()?;
            }
            app.state::<WorkspacePanels>().restore(app.handle())?;
            if smoke {
                let app = app.handle().clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(60));
                    eprintln!("workspace panel smoke timed out");
                    app.exit(1);
                });
            }
            Ok(())
        })
        .build(tauri::test::mock_context(Assets {
            smoke,
            selection_smoke,
        }))
        .unwrap();
    let code = app.run_return(WorkspacePanels::on_run_event);
    if selection_smoke && code == 0 {
        let loaded = threex_storage::DocumentStore::new(&root).load().unwrap();
        assert_eq!(loaded.document.revision(), 2);
        assert!(loaded.document.scene().object(1).unwrap().visible);
        assert!(!loaded.document.scene().object(2).unwrap().visible);
    }
    if smoke {
        std::fs::remove_dir_all(root).unwrap();
    }
    std::process::exit(code);
}
