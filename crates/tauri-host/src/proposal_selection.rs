//! Confirmed viewport hits used as the scope of editor proposals.
use super::{Access, ErrorDto, Ingress, IpcHost, Locale};
use crate::dto::{IpcReply, ProposalSelectionDto};
use std::sync::Arc;
use threex_renderer::native::SurfaceHandle;
use threex_storage::edit_proposal::ViewportSelectionGuard;

pub(super) enum ViewportPick {
    Pending { token: u64, surface: SurfaceHandle },
    Selected(ConfirmedPick),
}

pub(super) struct ConfirmedPick {
    pub token: u64,
    pub entity: u32,
    pub revision: u64,
    surface: SurfaceHandle,
    lease: Arc<()>,
}

impl ConfirmedPick {
    pub(super) fn guard(&self) -> ViewportSelectionGuard {
        ViewportSelectionGuard::new(&self.lease, self.surface)
    }
}

impl Ingress {
    pub(super) fn proposal_viewport<'a>(&'a self, editor: &'a str) -> Option<&'a str> {
        self.proposal_viewports
            .get(editor)
            .map(String::as_str)
            .or_else(|| self.grants.get(editor)?.surface.map(|_| editor))
    }
}

impl IpcHost {
    /// Route a viewport controller's picks to a separate authorized editor window.
    /// An editor with its own attached surface uses that surface by default.
    pub fn bind_proposal_viewport(&self, editor: &str, viewport: &str) -> Result<(), ErrorDto> {
        let error = |code| ErrorDto::host(code, Locale::En);
        let mut ingress = self.ingress.lock().map_err(|_| error("stopped"))?;
        if ingress.stopped
            || ingress
                .grants
                .get(editor)
                .is_none_or(|grant| grant.access != Access::Editor)
            || !ingress.grants.contains_key(viewport)
        {
            return Err(error("forbidden"));
        }
        if editor == viewport || ingress.proposal_viewports.contains_key(editor) {
            return Err(error("invalid_request"));
        }
        ingress.viewport_picks.remove(editor);
        ingress
            .proposal_viewports
            .insert(editor.into(), viewport.into());
        Ok(())
    }

    pub(super) fn confirmed_pick<'a>(
        &self,
        ingress: &'a Ingress,
        viewport: &str,
    ) -> Option<&'a ConfirmedPick> {
        let ViewportPick::Selected(pick) = ingress.viewport_picks.get(viewport)? else {
            return None;
        };
        (ingress.grants.get(viewport)?.surface == Some(pick.surface)
            && self.surfaces.size(pick.surface).is_ok())
        .then_some(pick)
    }

    pub(super) fn inspect_proposal_selection(
        &self,
        label: &str,
        locale: Locale,
    ) -> Result<IpcReply, ErrorDto> {
        let ingress = self
            .ingress
            .lock()
            .map_err(|_| ErrorDto::host("stopped", locale))?;
        let grant = ingress
            .grants
            .get(label)
            .ok_or_else(|| ErrorDto::host("forbidden", locale))?;
        if ingress.stopped || grant.access != Access::Editor {
            return Err(ErrorDto::host("forbidden", locale));
        }
        let viewport = ingress.proposal_viewport(label);
        Ok(IpcReply::ProposalSelection {
            linked: viewport.is_some(),
            selection: viewport
                .and_then(|label| self.confirmed_pick(&ingress, label))
                .map(|pick| ProposalSelectionDto {
                    entity: pick.entity,
                    token: pick.token.to_string(),
                    revision: pick.revision.to_string(),
                }),
        })
    }

    // A late result must never restore a selection after a clear, replacement or new click.
    pub(super) fn publish_viewport_pick(
        &self,
        label: &str,
        token: u64,
        pending: bool,
        hit: Option<(u32, u64)>,
        locale: Locale,
    ) -> Result<bool, ErrorDto> {
        let mut ingress = self
            .ingress
            .lock()
            .map_err(|_| ErrorDto::host("stopped", locale))?;
        let Some(ViewportPick::Pending {
            token: current,
            surface,
        }) = ingress.viewport_picks.get(label)
        else {
            return Ok(false);
        };
        if *current != token || ingress.stopped || self.surfaces.size(*surface).is_err() {
            return Ok(false);
        }
        let surface = *surface;
        if !pending {
            ingress.viewport_picks.remove(label);
            if let Some((entity, revision)) = hit {
                ingress.viewport_picks.insert(
                    label.into(),
                    ViewportPick::Selected(ConfirmedPick {
                        token,
                        entity,
                        revision,
                        surface,
                        lease: Arc::new(()),
                    }),
                );
            }
        }
        Ok(true)
    }
}
