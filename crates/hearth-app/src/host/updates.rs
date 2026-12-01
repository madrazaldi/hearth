//! Update checking and installing, for Settings › General and the quiet
//! checks at startup and every few hours.

use super::Hearth;
use crate::platform::updater::{Progress, UpdateOffer, Updater};
use gpui_kit::{Context, WeakEntity};
use std::time::Duration;

/// What `HEARTH_UPDATE=available` offers in mock mode.
const MOCK_NOTES: &str = "### Features\n- Clicking a notification opens the message it was about\n- irc:// links open in Hearth\n\n### Bug Fixes\n- The tray shows when mentions are waiting";

/// The most of a release's notes the settings page shows.
const NOTES_LINES: usize = 12;

/// Release notes as plain lines for the update row: markdown headings and list
/// markers dropped, blank runs collapsed, and cut to `NOTES_LINES`.
pub fn notes_excerpt(notes: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    for raw in notes.lines() {
        let line = raw.trim().trim_start_matches('#').trim();
        let line = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")).map(|l| format!("\u{2022} {l}")).unwrap_or_else(|| line.to_string());
        if line.is_empty() && lines.last().is_none_or(|l| l.is_empty()) {
            continue;
        }
        lines.push(line);
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    if lines.len() > NOTES_LINES {
        lines.truncate(NOTES_LINES);
        lines.push("\u{2026}".into());
    }
    lines.join("\n")
}

/// IRC clients stay open for weeks, so a check at launch is not enough.
pub const RECHECK: Duration = Duration::from_secs(6 * 60 * 60);

#[derive(Clone, Debug, PartialEq)]
pub enum UpdatePhase {
    Idle,
    Checking,
    Current,
    Available(String),
    Installing { version: String, progress: Option<f32> },
    Error(String),
}

pub struct Updates {
    updater: Updater,
    pub phase: UpdatePhase,
    /// The offered release's notes (markdown), when it has any.
    pub notes: Option<String>,
    /// A quietly found version nobody has been told about yet.
    pending: Option<String>,
    announced: Option<String>,
    /// Fakes the answers (`HEARTH_UPDATE=available|error`), for the mock backend.
    scripted: bool,
}

impl Updates {
    pub fn new(scripted: bool) -> Self {
        Updates { updater: Updater::new(), phase: UpdatePhase::Idle, notes: None, pending: None, announced: None, scripted }
    }

    /// Why updates cannot work here, shown instead of a button that would fail.
    pub fn unavailable_reason(&self) -> Option<String> {
        if self.scripted {
            return None;
        }
        self.updater.unavailable_reason().map(String::from)
    }

    fn busy(&self) -> bool {
        matches!(self.phase, UpdatePhase::Checking | UpdatePhase::Installing { .. })
    }

    fn offered(&self) -> Option<String> {
        match &self.phase {
            UpdatePhase::Available(v) => Some(v.clone()),
            _ => None,
        }
    }
}

impl Hearth {
    /// Check now and again every few hours while "check for updates" is on.
    pub(super) fn start_update_checks(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this: WeakEntity<Hearth>, cx| {
            loop {
                let alive = this
                    .update(cx, |h, cx| {
                        if h.app.settings.check_updates {
                            h.check_for_update(true, cx);
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
                cx.background_executor().timer(RECHECK).await;
            }
        })
        .detach();
    }

    /// The app menu's Check for Updates: shows where the answer appears, and asks.
    pub fn check_for_update_from_menu(&mut self, cx: &mut Context<Self>) {
        self.act(cx, |app| app.open_settings("general", None));
        self.check_for_update(false, cx);
    }

    /// `quiet` swallows errors and announces a new version once with a toast.
    pub fn check_for_update(&mut self, quiet: bool, cx: &mut Context<Self>) {
        if self.updates.busy() {
            return;
        }
        // Taken before `Checking` replaces it, so a failed quiet recheck can put it back.
        let offered = self.updates.offered();
        self.updates.phase = UpdatePhase::Checking;
        cx.notify();
        let scripted = self.updates.scripted;
        let updater = self.updates.updater.clone();
        cx.spawn(async move |this: WeakEntity<Hearth>, cx| {
            let found: Result<Option<UpdateOffer>, String> = if scripted {
                cx.background_executor().timer(Duration::from_millis(1200)).await;
                match std::env::var("HEARTH_UPDATE").as_deref() {
                    Ok("available") => Ok(Some(UpdateOffer { version: "0.2.0".into(), notes: Some(MOCK_NOTES.into()) })),
                    Ok("error") => Err("signature check failed".into()),
                    _ => Ok(None),
                }
            } else {
                updater.check().await.map_err(|e| format!("{e:#}"))
            };
            let _ = this.update(cx, |h, cx| {
                let u = &mut h.updates;
                match found {
                    Ok(None) => u.phase = UpdatePhase::Current,
                    Ok(Some(UpdateOffer { version: v, notes })) => {
                        u.notes = notes.filter(|n| !n.trim().is_empty());
                        if quiet && u.announced.as_deref() != Some(v.as_str()) {
                            u.pending = Some(v.clone());
                        }
                        u.phase = UpdatePhase::Available(v);
                        h.announce_update();
                    }
                    // A failed background recheck should not hide an update that was already found.
                    Err(e) if quiet => {
                        u.phase = offered.map(UpdatePhase::Available).unwrap_or(UpdatePhase::Idle);
                        log::warn!("update check failed: {e}");
                    }
                    Err(e) => u.phase = UpdatePhase::Error(e),
                }
                h.pump(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Toast a quietly found update, unless the first-run card is up (the toast would cover it).
    pub fn announce_update(&mut self) {
        if self.app.welcoming() {
            return;
        }
        if let Some(v) = self.updates.pending.take() {
            self.updates.announced = Some(v.clone());
            self.app.toast(format!("Hearth {v} is available. Install it from Settings \u{203a} General."), hearth_model::state::ToastKind::Info);
        }
    }

    pub fn install_update(&mut self, cx: &mut Context<Self>) {
        let Some(version) = self.updates.offered() else { return };
        self.updates.phase = UpdatePhase::Installing { version: version.clone(), progress: None };
        cx.notify();
        let scripted = self.updates.scripted;
        let updater = self.updates.updater.clone();
        let (tx, rx) = async_channel::unbounded::<Progress>();
        cx.spawn({
            let version = version.clone();
            async move |this: WeakEntity<Hearth>, cx| {
                while let Ok(p) = rx.recv().await {
                    let progress = p.total.filter(|t| *t > 0).map(|t| (p.downloaded as f32 / t as f32).min(1.));
                    if this.update(cx, |h, cx| h.set_install_progress(&version, progress, cx)).is_err() {
                        break;
                    }
                }
            }
        })
        .detach();
        cx.spawn(async move |this: WeakEntity<Hearth>, cx| {
            let done: Result<(), String> = if scripted {
                for step in 0..=10u64 {
                    let _ = tx.try_send(Progress { downloaded: step, total: Some(10) });
                    cx.background_executor().timer(Duration::from_millis(250)).await;
                }
                Ok(())
            } else {
                let sender = tx.clone();
                match updater
                    .download(move |p| {
                        let _ = sender.try_send(p);
                    })
                    .await
                {
                    // Applying restarts the app by itself, past the quit hooks, so save first.
                    Ok(()) => {
                        let _ = this.update(cx, |h, cx| h.act(cx, |app| app.flush_saves()));
                        updater.apply_and_relaunch(cx).await.map_err(|e| format!("{e:#}"))
                    }
                    Err(e) => Err(format!("{e:#}")),
                }
            };
            drop(tx);
            let _ = this.update(cx, |h, cx| {
                // Where applying did not restart us, the version is now the running one.
                h.updates.phase = match done {
                    Ok(()) => UpdatePhase::Current,
                    Err(e) => UpdatePhase::Error(e),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn set_install_progress(&mut self, version: &str, progress: Option<f32>, cx: &mut Context<Self>) {
        if matches!(self.updates.phase, UpdatePhase::Installing { .. }) {
            self.updates.phase = UpdatePhase::Installing { version: version.to_string(), progress };
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_read_as_plain_lines_and_are_cut_short() {
        assert_eq!(notes_excerpt("## v0.2.0\n\n\n### Features\n- one\n* two\n\n"), "v0.2.0\n\nFeatures\n\u{2022} one\n\u{2022} two");
        let long: String = (0..30).map(|i| format!("- item {i}\n")).collect();
        let cut = notes_excerpt(&long);
        assert_eq!(cut.lines().count(), NOTES_LINES + 1);
        assert!(cut.ends_with('\u{2026}'));
        assert_eq!(notes_excerpt("  \n"), "");
    }
}
