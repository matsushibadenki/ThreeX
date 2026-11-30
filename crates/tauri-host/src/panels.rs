//! Moves panel presentation between the workspace and a standalone WebviewWindow.
mod layout;
#[cfg(feature = "native-gpu-smoke")]
pub use layout::LayoutSavePoint;

use crate::{ErrorDto, IpcHost, Locale, valid_label};
use layout::{Bounds, Layout};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, mpsc::SyncSender};
use tauri::{
    AppHandle, Manager, PhysicalPosition, PhysicalSize, RunEvent, Runtime, WebviewUrl,
    WebviewWindow, WebviewWindowBuilder, Window, WindowEvent,
};

/// A panel route registered by the application at startup.
pub struct PanelConfig {
    pub label: String,
    pub page: PathBuf,
    pub title: String,
}

pub struct WorkspacePanels {
    workspace: String,
    panels: BTreeMap<String, PanelConfig>,
    transitions: tokio::sync::Mutex<()>,
    layout: Option<Arc<Layout>>,
    layout_autosave: Option<SyncSender<()>>,
}

impl WorkspacePanels {
    pub fn new(workspace: &str, panels: Vec<PanelConfig>) -> tauri::Result<Self> {
        if !valid_label(workspace) {
            return Err(
                io::Error::new(io::ErrorKind::InvalidInput, "invalid workspace label").into(),
            );
        }
        let mut routes = BTreeMap::new();
        for panel in panels {
            if !valid_label(&panel.label)
                || panel.label == workspace
                || routes.contains_key(&panel.label)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid workspace panel label",
                )
                .into());
            }
            routes.insert(panel.label.clone(), panel);
        }
        Ok(Self {
            workspace: workspace.into(),
            panels: routes,
            transitions: tokio::sync::Mutex::default(),
            layout: None,
            layout_autosave: None,
        })
    }

    /// Opt in to a versioned layout file in an application-owned directory.
    pub fn with_layout_file(mut self, path: PathBuf) -> io::Result<Self> {
        let layout = Arc::new(Layout::open(path)?);
        self.layout_autosave = Some(layout.start_autosave()?);
        self.layout = Some(layout);
        Ok(self)
    }

    /// Install a smoke-test observer at the layout publication boundaries.
    #[cfg(feature = "native-gpu-smoke")]
    #[doc(hidden)]
    pub fn observe_layout_save(
        &self,
        observer: impl Fn(LayoutSavePoint, &std::path::Path) + Send + Sync + 'static,
    ) {
        self.layout
            .as_ref()
            .expect("layout file is required")
            .observer
            .set(Box::new(observer))
            .ok()
            .expect("observer already installed");
    }

    /// Restore saved floating windows from Tauri's setup hook.
    pub fn restore<R: Runtime>(&self, app: &AppHandle<R>) -> tauri::Result<()> {
        if let Some(layout) = &self.layout {
            for route in self.panels.values() {
                if layout.get(&route.label).floating
                    && app.get_webview_window(&route.label).is_none()
                {
                    self.open_window(app, route)?;
                }
            }
        }
        Ok(())
    }

    fn open_window<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        route: &PanelConfig,
    ) -> tauri::Result<WebviewWindow<R>> {
        let bounds = self
            .layout
            .as_ref()
            .and_then(|layout| layout.get(&route.label).bounds);
        let bounds = bounds.filter(|bounds| {
            app.available_monitors().is_ok_and(|monitors| {
                monitors.iter().any(|monitor| {
                    let area = monitor.work_area();
                    bounds.fits(area.position, area.size)
                })
            })
        });
        let window =
            WebviewWindowBuilder::new(app, &route.label, WebviewUrl::App(route.page.clone()))
                .title(&route.title)
                .inner_size(360., 480.)
                .min_inner_size(260., 180.)
                .visible(false)
                .build()?;
        let present = (|| {
            if let Some(bounds) = bounds {
                window.set_size(PhysicalSize::new(bounds.width, bounds.height))?;
                window.set_position(PhysicalPosition::new(bounds.x, bounds.y))?;
            } else if self.layout.is_some() {
                window.center()?;
            }
            window.show()
        })();
        if let Err(error) = present {
            let _ = window.destroy();
            return Err(error);
        }
        if let Some(layout) = &self.layout {
            let bounds = window_bounds(&window.as_ref().window());
            layout.update(&route.label, |panel| panel.bounds = bounds.or(panel.bounds));
        }
        Ok(window)
    }

    fn set_floating(&self, label: &str, floating: bool) {
        if let Some(layout) = &self.layout {
            layout.update(label, |panel| panel.floating = floating);
            self.save_layout();
        }
    }

    fn save_layout(&self) {
        if let Some(layout) = &self.layout
            && let Err(error) = layout.save()
        {
            eprintln!("Could not save workspace panel layout: {error}");
        }
    }

    /// Flush bounds on application exit, including application-level Quit.
    pub fn on_run_event<R: Runtime>(app: &AppHandle<R>, event: tauri::RunEvent) {
        if matches!(event, RunEvent::ExitRequested { .. } | RunEvent::Exit)
            && let Some(routes) = app.try_state::<Self>()
        {
            routes.save_layout();
        }
    }

    fn schedule_layout_save(&self) {
        if let Some(sender) = &self.layout_autosave {
            let _ = sender.try_send(());
        }
    }

    pub fn on_window_event<R: Runtime>(window: &Window<R>, event: &WindowEvent) {
        let Some(routes) = window.try_state::<Self>() else {
            return;
        };
        let label = window.label();
        if label == routes.workspace && matches!(event, WindowEvent::Destroyed) {
            routes.save_layout();
            for label in routes.panels.keys() {
                if let Some(panel) = window.get_webview_window(label) {
                    let _ = panel.destroy();
                }
            }
        } else if routes.panels.contains_key(label)
            && let Some(layout) = &routes.layout
        {
            match event {
                WindowEvent::CloseRequested { .. } => {
                    let bounds = window_bounds(window);
                    layout.update(label, |panel| panel.bounds = bounds.or(panel.bounds));
                    routes.set_floating(label, false);
                }
                WindowEvent::Moved(position) => {
                    layout.update(label, |panel| {
                        if let Some(bounds) = &mut panel.bounds {
                            bounds.update_position(*position);
                        }
                    });
                    routes.schedule_layout_save();
                }
                WindowEvent::Resized(size) if size.width > 0 && size.height > 0 => {
                    layout.update(label, |panel| {
                        if let Some(bounds) = &mut panel.bounds {
                            bounds.update_size(*size);
                        }
                    });
                    routes.schedule_layout_save();
                }
                _ => {}
            }
        }
    }
}

fn bounds_from(position: PhysicalPosition<i32>, size: PhysicalSize<u32>) -> Bounds {
    Bounds {
        x: position.x,
        y: position.y,
        width: size.width,
        height: size.height,
    }
}

fn window_bounds<R: Runtime>(window: &Window<R>) -> Option<Bounds> {
    Some(bounds_from(
        window.outer_position().ok()?,
        window.inner_size().ok()?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PanelAction {
    Inspect,
    Float,
    Dock,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PanelPlacement {
    Docked,
    Floating,
}

#[tauri::command]
pub async fn workspace_panel<R: Runtime>(
    webview: tauri::Webview<R>,
    host: tauri::State<'_, IpcHost>,
    routes: tauri::State<'_, WorkspacePanels>,
    panel: String,
    action: PanelAction,
    locale: Option<Locale>,
) -> Result<PanelPlacement, ErrorDto> {
    let locale = locale.unwrap_or_default();
    let route = routes
        .panels
        .get(&panel)
        .ok_or_else(|| ErrorDto::host("forbidden", locale))?;
    let workspace = webview.label() == routes.workspace;
    let floating_panel = webview.label() == route.label;
    let trusted = webview.url().is_ok_and(|url| host.trusted_url(&url));
    let has_grant = host
        .ingress
        .lock()
        .is_ok_and(|ingress| !ingress.stopped && ingress.grants.contains_key(webview.label()));
    if webview.window().label() != webview.label()
        || !trusted
        || !has_grant
        || !(workspace || (floating_panel && matches!(action, PanelAction::Dock)))
    {
        return Err(ErrorDto::host("forbidden", locale));
    }

    // Create windows from the async command, outside the native event handler.
    // WebView2 can deadlock if creation runs inside that handler.
    let _transition = routes.transitions.lock().await;
    let app = webview.app_handle();
    let existing = app.get_webview_window(&panel);
    let unavailable = |_| ErrorDto::host("panel_unavailable", locale);
    match (action, existing) {
        (PanelAction::Inspect, Some(_)) => Ok(PanelPlacement::Floating),
        (PanelAction::Float, existing) => {
            if app.get_webview_window(&routes.workspace).is_none() {
                return Err(ErrorDto::host("panel_unavailable", locale));
            }
            if let Some(window) = existing {
                window.set_focus().map_err(unavailable)?;
            } else {
                let window = routes.open_window(app, route).map_err(unavailable)?;
                if app.get_webview_window(&routes.workspace).is_none() {
                    window.destroy().map_err(unavailable)?;
                    return Err(ErrorDto::host("panel_unavailable", locale));
                }
            }
            routes.set_floating(&panel, true);
            Ok(PanelPlacement::Floating)
        }
        (PanelAction::Dock, Some(window)) => {
            if let Some(layout) = &routes.layout {
                let bounds = window_bounds(&window.as_ref().window());
                layout.update(&panel, |panel| panel.bounds = bounds.or(panel.bounds));
            }
            window.destroy().map_err(unavailable)?;
            routes.set_floating(&panel, false);
            // Wry dispatches destruction asynchronously. Keep the workspace
            // collapsed until Inspect observes removal.
            Ok(PanelPlacement::Floating)
        }
        (PanelAction::Dock | PanelAction::Inspect, None) => Ok(PanelPlacement::Docked),
    }
}
