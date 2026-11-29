//! Turns a trusted editor selection into a durable job from a standalone WebviewWindow.
use super::{ErrorDto, IpcHost, Locale};
use crate::AssetBatchSpec;
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, sync::Arc};
use tauri::{Manager, Runtime};
use tauri_plugin_dialog::DialogExt;
use threex_core::{AssetRef, DocumentId};
use threex_storage::asset_batch::BatchMode;

/// Rust-owned selection, including the working memory allowance for either job.
pub struct AssetBatchSelection {
    pub source: PathBuf,
    pub reference: AssetRef,
    pub memory_limit: u64,
}

pub(super) struct ViewportRoute {
    target: String,
    memory_limit: u64,
    token: Option<u64>,
}

impl IpcHost {
    /// Connect a viewport's exact native picks to a standalone jobs window.
    pub fn bind_asset_batch_viewport(
        &self,
        viewport: &str,
        jobs: &str,
        memory_limit: u64,
    ) -> Result<(), ErrorDto> {
        let error = |code| ErrorDto::host(code, Locale::En);
        let ingress = self.ingress.lock().map_err(|_| error("stopped"))?;
        if ingress.stopped
            || viewport == jobs
            || !ingress.grants.contains_key(viewport)
            || !ingress.grants.contains_key(jobs)
        {
            return Err(error("forbidden"));
        }
        let mut routes = self.batch_routes.lock().map_err(|_| error("stopped"))?;
        if routes.contains_key(viewport) || routes.values().any(|route| route.target == jobs) {
            return Err(error("invalid_request"));
        }
        self.batch_selections
            .lock()
            .map_err(|_| error("stopped"))?
            .remove(jobs);
        routes.insert(
            viewport.into(),
            ViewportRoute {
                target: jobs.into(),
                memory_limit,
                token: None,
            },
        );
        Ok(())
    }

    // Call with ingress held so a clear/new click is ordered against job registration.
    pub(super) fn invalidate_batch_pick(
        &self,
        viewport: &str,
        token: Option<u64>,
    ) -> Result<(), ErrorDto> {
        let error = || ErrorDto::host("stopped", Locale::En);
        let mut routes = self.batch_routes.lock().map_err(|_| error())?;
        if let Some(route) = routes.get_mut(viewport) {
            route.token = token;
            self.batch_selections
                .lock()
                .map_err(|_| error())?
                .remove(&route.target);
        }
        Ok(())
    }

    pub(super) fn publish_batch_pick(
        &self,
        viewport: &str,
        token: u64,
        asset: Option<(AssetRef, Option<PathBuf>)>,
    ) -> Result<(), ErrorDto> {
        let Some((reference, source)) = asset else {
            return Ok(());
        };
        let error = || ErrorDto::host("stopped", Locale::En);
        let ingress = self.ingress.lock().map_err(|_| error())?;
        let mut routes = self.batch_routes.lock().map_err(|_| error())?;
        if let Some(route) = routes.get_mut(viewport)
            && route.token == Some(token)
            && !ingress.stopped
            && ingress.grants.contains_key(&route.target)
            && ingress.grants.contains_key(viewport)
        {
            route.token = None;
            let store = threex_storage::asset_revision::AssetRevisionStore::for_document(
                &self.batches.root,
            );
            self.batch_selections.lock().map_err(|_| error())?.insert(
                route.target.clone(),
                Arc::new(AssetBatchSelection {
                    source: source.unwrap_or_else(|| store.path(reference)),
                    reference,
                    memory_limit: route.memory_limit,
                }),
            );
        }
        Ok(())
    }

    /// Publish the current editor selection to the specified job window.
    pub fn set_asset_batch_selection(
        &self,
        label: &str,
        selection: Option<AssetBatchSelection>,
    ) -> Result<(), ErrorDto> {
        let ingress = self
            .ingress
            .lock()
            .map_err(|_| ErrorDto::host("stopped", Locale::En))?;
        if ingress.stopped || !ingress.grants.contains_key(label) {
            return Err(ErrorDto::host("forbidden", Locale::En));
        }
        let mut selections = self
            .batch_selections
            .lock()
            .map_err(|_| ErrorDto::host("stopped", Locale::En))?;
        if let Some(selection) = selection {
            selections.insert(label.into(), Arc::new(selection));
        } else {
            selections.remove(label);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Analyze,
    ExportObj,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    document_id: String,
    mode: Mode,
    #[serde(default)]
    locale: Locale,
}

#[derive(Serialize)]
pub struct Reply {
    pub job: Option<String>,
}

#[tauri::command]
pub async fn register_selected_asset_batch<R: Runtime>(
    webview: tauri::Webview<R>,
    host: tauri::State<'_, IpcHost>,
    payload: Request,
) -> Result<Reply, ErrorDto> {
    let Request {
        document_id,
        mode,
        locale,
    } = payload;
    let error = move |code: &str| ErrorDto::host(code, locale);
    let label = webview.label();
    let trusted = || {
        webview.window().label() == label && webview.url().is_ok_and(|url| host.trusted_url(&url))
    };
    if !trusted() {
        return Err(error("forbidden"));
    }
    if document_id.parse::<DocumentId>().ok() != Some(host.document) {
        return Err(error("document_mismatch"));
    }
    let _permit = host
        .pending
        .clone()
        .try_acquire_owned()
        .map_err(|_| error("queue_full"))?;
    let selection = {
        let ingress = host.ingress.lock().map_err(|_| error("stopped"))?;
        if ingress.stopped || !ingress.grants.contains_key(label) {
            return Err(error("forbidden"));
        }
        host.batch_selections
            .lock()
            .map_err(|_| error("stopped"))?
            .get(label)
            .cloned()
            .ok_or_else(|| error("asset_selection_unavailable"))?
    };
    let (mode, parent) = match mode {
        Mode::Analyze => (
            BatchMode::Analyze,
            host.batches.root.join("asset-batch-results"),
        ),
        Mode::ExportObj => {
            let title = match locale {
                Locale::En => "Choose an OBJ output folder",
                Locale::Ja => "OBJの出力先フォルダを選択",
                Locale::ZhCn => "选择 OBJ 输出文件夹",
            };
            let (send, receive) = tokio::sync::oneshot::channel();
            let window = webview.window();
            webview
                .app_handle()
                .dialog()
                .file()
                .set_parent(&window)
                .set_title(title)
                .pick_folder(move |path| {
                    let _ = send.send(path);
                });
            let Some(folder) = receive.await.map_err(|_| error("output_unavailable"))? else {
                return Ok(Reply { job: None });
            };
            if !trusted() {
                return Err(error("forbidden"));
            }
            (
                BatchMode::ExportObj,
                folder
                    .into_path()
                    .map_err(|_| error("output_unavailable"))?,
            )
        }
    };
    let label = label.to_owned();
    let ingress = host.ingress.clone();
    let batches = host.batches.clone();
    // Selection and grants are rechecked below; no registration was written while the dialog was open.
    let selections = host.batch_selections.clone();
    tauri::async_runtime::spawn_blocking(move || {
        if mode == BatchMode::ExportObj && !parent.is_dir() {
            return Err(error("output_unavailable"));
        }
        let unique = threex_storage::new_session_id().map_err(|_| error("storage_failure"))?;
        let output = parent.join(format!("threex-{unique}"));
        let job = commit_selection(
            &ingress,
            &selections,
            &batches,
            &label,
            &selection,
            (output, mode),
            locale,
        )?;
        Ok(Reply { job: Some(job) })
    })
    .await
    .map_err(|_| error("stopped"))?
}

pub(super) fn commit_selection(
    ingress: &std::sync::Mutex<super::Ingress>,
    selections: &std::sync::Mutex<std::collections::BTreeMap<String, Arc<AssetBatchSelection>>>,
    batches: &super::batch_jobs::Jobs,
    label: &str,
    selection: &Arc<AssetBatchSelection>,
    (output, mode): (PathBuf, BatchMode),
    locale: Locale,
) -> Result<String, ErrorDto> {
    let error = |code: &str| ErrorDto::host(code, locale);
    let ingress = ingress.lock().map_err(|_| error("stopped"))?;
    if ingress.stopped || !ingress.grants.contains_key(label) {
        return Err(error("forbidden"));
    }
    let selections = selections.lock().map_err(|_| error("stopped"))?;
    if !selections
        .get(label)
        .is_some_and(|current| Arc::ptr_eq(current, selection))
    {
        return Err(error("asset_selection_changed"));
    }
    batches
        .register(
            label,
            AssetBatchSpec {
                source: selection.source.clone(),
                reference: selection.reference,
                output,
                mode,
                memory_limit: selection.memory_limit,
            },
        )
        .map_err(|failure| error(&failure.code))
}
