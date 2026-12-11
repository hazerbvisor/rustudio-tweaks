//! The live Team Create session as the person sees it: the status bar's
//! connection indicator, and what leaving the live document would lose.
//!
//! Studio's Team Create has no "unsaved changes" for a live place: an edit is
//! on the server as soon as it is made. rustudio's document stays dirty (its
//! local revision moves on), so closing asked to discard changes that were
//! already on the server, and the person could not tell. Leaving now asks
//! only when something is not on the server: an edit that could not be sent,
//! a script draft not committed, a commit the server has not confirmed, or a
//! session that ended (every edit since is only in this window).
//!
//! A child of cloud_ui so it reads the private `LiveView` without widening it.

use rustudio_engine::theme;

use super::{LiveView, MAX_AUTO_RECONNECT_ATTEMPTS};

const RECONNECTED_BANNER_HOLD_S: f32 = 3.5;
const RECONNECTED_BANNER_FADE_S: f32 = 0.5;
const RECONNECTED_BANNER_TOTAL_S: f32 = RECONNECTED_BANNER_HOLD_S + RECONNECTED_BANNER_FADE_S;

/// Opacity of the green "Team Create reconnected" banner after `elapsed_s`
/// seconds, or `None` once it has finished fading out.
pub(crate) fn reconnected_banner_opacity(elapsed_s: f32) -> Option<f32> {
    if elapsed_s < 0.0 {
        return Some(1.0);
    }
    if elapsed_s < RECONNECTED_BANNER_HOLD_S {
        Some(1.0)
    } else if elapsed_s < RECONNECTED_BANNER_TOTAL_S {
        Some(1.0 - (elapsed_s - RECONNECTED_BANNER_HOLD_S) / RECONNECTED_BANNER_FADE_S)
    } else {
        None
    }
}

/// A live session that ended while its document stays open.
pub struct EndedLive {
    pub document_id: u64,
    pub universe: u64,
    pub place: u64,
    pub reason: String,
    /// `Document::place_revision` when the session ended, so closing/reconnecting
    /// only prompts for edits made *after* disconnect (earlier edits were already
    /// pushed to the Team Create server).
    pub disconnect_revision: u64,
    /// Edits that never reached the server, or were sent just before the end.
    pub lost: Vec<String>,
}

/// What leaving the open document needs.
#[derive(Debug, PartialEq)]
pub enum Leave {
    /// Nothing would be lost (a live document whose edits are on the server).
    Free,
    /// Ask first. `lacking`: what the Team Create server doesn't have (empty
    /// for an ordinary unsaved document); `note`: why.
    Ask { lacking: Vec<String>, note: String },
}

/// The status bar's Team Create state.
#[derive(Debug, PartialEq)]
pub enum Indicator {
    Joining,
    /// Automatic reconnect in progress after a transient disconnect.
    Reconnecting { attempt: u8, max_attempts: u8, in_flight: bool },
    /// `pending`: edits not on the server yet (drafts, commits in flight,
    /// edits that could not be sent).
    Connected { pending: usize },
    /// Play shows another document; the session stays and catches up after.
    Paused { pending: usize },
    Ended { reason: String },
}

/// What the live session holds that the server lacks. Starts from the
/// drafts and commits in flight (a handful), not the place's instances: the
/// status bar asks every frame, and a big live place has hundreds of
/// thousands of them.
fn lacking(doc: &rustudio_core::doc::Document, live: &LiveView) -> Vec<String> {
    let mut out: Vec<String> = live.unsynced.iter().map(|u| u.message.clone()).collect();
    let mut ids: Vec<u64> = live.drafts.ids().collect();
    ids.extend(live.script_commits.values().map(|(script, _, _, _)| *script));
    ids.sort_unstable();
    ids.dedup();
    let mut found: Vec<(String, String)> = Vec::new();
    for id in ids {
        let Some(r) = live.model.reference(id) else { continue };
        let Some(inst) = doc.dom.get_by_ref(r) else { continue };
        if !matches!(inst.class.as_str(), "Script" | "LocalScript" | "ModuleScript") {
            continue;
        }
        let note = if live.script_commits.values().any(|(script, _, _, is_live_auto)| *script == id && !*is_live_auto) {
            "script commit not confirmed by the server yet"
        } else if let Some(d) = live.drafts.get(id) {
            if d.rejected {
                "script draft the server rejected"
            } else if !d.submitted {
                "script draft not committed"
            } else {
                continue;
            }
        } else {
            continue;
        };
        found.push((crate::live_sync::path(doc, r), note.to_string()));
    }
    found.sort();
    out.extend(found.into_iter().map(|(path, note)| format!("{path}: {note}")));
    out
}

/// The decision, from what is known (kept apart for the tests).
pub fn leave_decision(
    dirty: bool,
    live: Option<Vec<String>>,
    ended: Option<&EndedLive>,
    edited_since_disconnect: bool,
) -> Leave {
    if let Some(lacking) = live {
        return if lacking.is_empty() {
            Leave::Free
        } else {
            Leave::Ask {
                note: format!("{} edit(s) are not on the Team Create server. Closing loses them; Save As keeps a local copy.", lacking.len()),
                lacking,
            }
        };
    }
    if let Some(ended) = ended {
        let local_edits = dirty && edited_since_disconnect;
        if local_edits || !ended.lost.is_empty() {
            let detail = match (local_edits, !ended.lost.is_empty()) {
                (true, true) => {
                    "Edits made since then are only in this window, and those listed below may not be on the server."
                }
                (true, false) => {
                    "Edits made since then are only in this window and are not on the server."
                }
                (false, true) => {
                    "The edits listed below may not have reached the server."
                }
                (false, false) => unreachable!(),
            };
            return Leave::Ask {
                lacking: ended.lost.clone(),
                note: format!("Team Create disconnected ({}). {detail}", ended.reason),
            };
        }
        return Leave::Free;
    }
    if dirty {
        Leave::Ask { lacking: Vec::new(), note: String::new() }
    } else {
        Leave::Free
    }
}

impl crate::app::Editor {
    /// The live session whose document is shown, or put aside by Play.
    fn live_of_this_document(&self) -> Option<&LiveView> {
        let live = self.cloud.live.as_ref()?;
        let id = live.document_id?;
        (id == self.game.doc.id || self.game.play_saved_doc().is_some_and(|d| d.id == id)).then_some(live)
    }

    /// What leaving the open document (closing, quitting, opening another)
    /// needs. See the module comment.
    pub(crate) fn leave_check(&self) -> Leave {
        let doc = self.game.play_saved_doc().unwrap_or(&self.game.doc);
        let live = self.live_of_this_document().map(|l| lacking(doc, l));
        let ended = self.cloud.ended_live.as_ref().filter(|e| e.document_id == doc.id);
        let edited_since_disconnect =
            ended.is_some_and(|e| doc.place_revision != e.disconnect_revision);
        leave_decision(doc.dirty(), live, ended, edited_since_disconnect)
    }

    pub(crate) fn live_indicator(&self) -> Option<Indicator> {
        let doc = self.game.play_saved_doc().unwrap_or(&self.game.doc);
        if let Some(rec) = self
            .cloud
            .live_reconnect
            .as_ref()
            .filter(|r| r.doc_id == doc.id)
        {
            return Some(Indicator::Reconnecting {
                attempt: rec.attempt,
                max_attempts: MAX_AUTO_RECONNECT_ATTEMPTS,
                in_flight: rec.in_flight,
            });
        }
        if let Some(live) = self.cloud.live.as_ref() {
            let Some(id) = live.document_id else { return Some(Indicator::Joining) };
            if id == self.game.doc.id {
                return Some(Indicator::Connected { pending: lacking(&self.game.doc, live).len() });
            }
            if let Some(doc) = self.game.play_saved_doc().filter(|d| d.id == id) {
                return Some(Indicator::Paused { pending: lacking(doc, live).len() });
            }
            return None;
        }
        self.cloud
            .ended_live
            .as_ref()
            .filter(|e| e.document_id == doc.id)
            .map(|e| Indicator::Ended { reason: e.reason.clone() })
    }

    /// True while the floating Team Create connection banner (reconnecting,
    /// disconnected, or reconnected) is visible for the active document.
    pub(crate) fn live_banner_visible(&self) -> bool {
        let doc = self.game.play_saved_doc().unwrap_or(&self.game.doc);
        if self.cloud.live_reconnect.as_ref().is_some_and(|r| r.doc_id == doc.id) {
            return true;
        }
        if self.cloud.live.is_none()
            && !self.cloud.live_banner_dismissed
            && self.cloud.ended_live.as_ref().is_some_and(|e| e.document_id == doc.id)
        {
            return true;
        }
        if let Some((id, at)) = self.cloud.live_reconnected_at {
            if id == doc.id
                && self.cloud.live.as_ref().is_some_and(|l| l.document_id == Some(doc.id))
                && reconnected_banner_opacity(at.elapsed().as_secs_f32()).is_some()
            {
                return true;
            }
        }
        false
    }

    /// Prominent floating banner shown on both mobile and desktop whenever a
    /// live Team Create session disconnects, is auto-reconnecting, or finishes
    /// reconnecting (auto-dismissed after 4 s).
    pub(crate) fn live_connection_banner_ui(&mut self, ctx: &egui::Context) {
        enum Banner {
            Reconnecting {
                attempt: u8,
                max_attempts: u8,
                in_flight: bool,
                reason: Option<String>,
            },
            Disconnected {
                universe: u64,
                place: u64,
                reason: String,
                lost_count: usize,
            },
            Reconnected {
                opacity: f32,
                fading: bool,
                remaining_s: f32,
            },
        }

        let doc = self.game.play_saved_doc().unwrap_or(&self.game.doc);
        let doc_id = doc.id;
        let banner = if let Some(rec) = self
            .cloud
            .live_reconnect
            .as_ref()
            .filter(|r| r.doc_id == doc_id)
        {
            let reason = self
                .cloud
                .ended_live
                .as_ref()
                .filter(|e| e.document_id == doc_id)
                .map(|e| e.reason.clone());
            Some(Banner::Reconnecting {
                attempt: rec.attempt,
                max_attempts: MAX_AUTO_RECONNECT_ATTEMPTS,
                in_flight: rec.in_flight,
                reason,
            })
        } else if self.cloud.live.is_none() && !self.cloud.live_banner_dismissed {
            self.cloud
                .ended_live
                .as_ref()
                .filter(|e| e.document_id == doc_id)
                .map(|e| Banner::Disconnected {
                    universe: e.universe,
                    place: e.place,
                    reason: e.reason.clone(),
                    lost_count: e.lost.len(),
                })
        } else if let Some((id, at)) = self.cloud.live_reconnected_at {
            if id == doc_id
                && self.cloud.live.as_ref().is_some_and(|l| l.document_id == Some(doc_id))
            {
                let elapsed = at.elapsed().as_secs_f32();
                match reconnected_banner_opacity(elapsed) {
                    Some(opacity) => Some(Banner::Reconnected {
                        opacity,
                        fading: elapsed >= RECONNECTED_BANNER_HOLD_S,
                        remaining_s: (RECONNECTED_BANNER_HOLD_S - elapsed).max(0.05),
                    }),
                    None => {
                        self.cloud.live_reconnected_at = None;
                        None
                    }
                }
            } else {
                None
            }
        } else {
            None
        };

        let Some(banner) = banner else {
            return;
        };

        let mobile = rustudio_core::rustudio_settings::mobile_ui();
        let screen = ctx.content_rect();
        let compact = mobile && screen.height() > screen.width();

        let area = egui::Area::new(egui::Id::new("tc_connection_banner"))
            .order(egui::Order::Foreground);
        let area = if mobile {
            let insets = crate::android_bridge::safe_insets_dp(ctx.pixels_per_point());
            let base_y = if compact { 90.0 } else { 52.0 };
            let top_y = screen.min.y + insets[1].max(6.0) + base_y;
            area.anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, top_y))
        } else if self.game.viewport_rect.is_positive() && self.game.viewport_rect.width() > 240.0 {
            let vp = self.game.viewport_rect;
            area.fixed_pos(egui::pos2(vp.center().x, vp.min.y + 10.0))
                .pivot(egui::Align2::CENTER_TOP)
        } else {
            area.anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 56.0))
        };

        let max_w = if mobile {
            (screen.width() - 24.0).clamp(220.0, 460.0)
        } else {
            540.0
        };

        let mut retry_now = false;
        let mut cancel_reconnect = false;
        let mut manual_reconnect: Option<(u64, u64)> = None;
        let mut dismiss_banner = false;

        match banner {
            Banner::Reconnecting { attempt, max_attempts, in_flight, reason } => {
                ctx.request_repaint_after(std::time::Duration::from_millis(200));
                let label = if attempt > 0 {
                    format!("Team Create reconnecting ({attempt}/{max_attempts})…")
                } else {
                    "Team Create disconnected — reconnecting…".to_string()
                };
                area.show(ctx, |ui| {
                    ui.set_max_width(max_w);
                    egui::Frame::new()
                        .fill(egui::Color32::from_rgba_unmultiplied(42, 33, 18, 242))
                        .stroke(egui::Stroke::new(1.0, theme::warn()))
                        .corner_radius(egui::CornerRadius::same(if mobile { 12 } else { 7 }))
                        .inner_margin(egui::Margin::symmetric(12, 7))
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                ui.label(egui::RichText::new("●").color(theme::warn()).size(11.0));
                                let resp = ui.label(
                                    egui::RichText::new(label)
                                        .color(egui::Color32::from_rgb(252, 232, 194))
                                        .size(12.5)
                                        .strong(),
                                );
                                if let Some(r) = reason {
                                    resp.on_hover_text(r);
                                }
                                if !in_flight {
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                egui::RichText::new("Retry now")
                                                    .size(11.5)
                                                    .color(egui::Color32::WHITE),
                                            )
                                            .fill(theme::accent())
                                            .corner_radius(5.0),
                                        )
                                        .clicked()
                                    {
                                        retry_now = true;
                                    }
                                }
                                if ui
                                    .add(
                                        egui::Button::new(
                                            egui::RichText::new("Cancel")
                                                .size(11.5)
                                                .color(egui::Color32::from_rgb(235, 215, 185)),
                                        )
                                        .frame(false),
                                    )
                                    .clicked()
                                {
                                    cancel_reconnect = true;
                                }
                            });
                        });
                });
            }
            Banner::Disconnected { universe, place, reason, lost_count } => {
                let label = if compact {
                    "Team Create disconnected · local only".to_string()
                } else if lost_count > 0 {
                    format!("Team Create disconnected — edits are local only ({lost_count} may not have synced)")
                } else {
                    "Team Create disconnected — edits are local only".to_string()
                };
                area.show(ctx, |ui| {
                    ui.set_max_width(max_w);
                    egui::Frame::new()
                        .fill(egui::Color32::from_rgba_unmultiplied(48, 22, 24, 245))
                        .stroke(egui::Stroke::new(1.0, theme::error()))
                        .corner_radius(egui::CornerRadius::same(if mobile { 12 } else { 7 }))
                        .inner_margin(egui::Margin::symmetric(12, 7))
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                ui.label(egui::RichText::new("●").color(theme::error()).size(11.0));
                                ui.label(
                                    egui::RichText::new(label)
                                        .color(egui::Color32::from_rgb(252, 218, 220))
                                        .size(12.5)
                                        .strong(),
                                )
                                .on_hover_text(format!(
                                    "{reason}. Save a local copy if you have unsynced changes, then reconnect."
                                ));
                                if universe > 0 && place > 0 {
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                egui::RichText::new("Reconnect")
                                                    .size(11.5)
                                                    .color(egui::Color32::WHITE)
                                                    .strong(),
                                            )
                                            .fill(theme::accent())
                                            .corner_radius(5.0),
                                        )
                                        .on_hover_text("Rejoin the live Team Create session")
                                        .clicked()
                                    {
                                        manual_reconnect = Some((universe, place));
                                    }
                                }
                                if ui
                                    .add(
                                        egui::Button::new(
                                            egui::RichText::new("×")
                                                .size(14.0)
                                                .color(egui::Color32::from_rgb(230, 185, 188)),
                                        )
                                        .frame(false),
                                    )
                                    .on_hover_text("Dismiss")
                                    .clicked()
                                {
                                    dismiss_banner = true;
                                }
                            });
                        });
                });
            }
            Banner::Reconnected { opacity, fading, remaining_s } => {
                if fading {
                    ctx.request_repaint();
                } else {
                    ctx.request_repaint_after(std::time::Duration::from_secs_f32(remaining_s));
                }
                let label = if compact {
                    "Team Create reconnected"
                } else {
                    "Team Create reconnected — edits are syncing live"
                };
                area.interactable(false).show(ctx, |ui| {
                    ui.multiply_opacity(opacity);
                    ui.set_max_width(max_w);
                    egui::Frame::new()
                        .fill(egui::Color32::from_rgba_unmultiplied(20, 44, 28, 242))
                        .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(76, 195, 114)))
                        .corner_radius(egui::CornerRadius::same(if mobile { 12 } else { 7 }))
                        .inner_margin(egui::Margin::symmetric(12, 7))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                ui.label(
                                    egui::RichText::new("●")
                                        .color(egui::Color32::from_rgb(90, 215, 128))
                                        .size(11.0),
                                );
                                ui.label(
                                    egui::RichText::new(label)
                                        .color(egui::Color32::from_rgb(214, 248, 224))
                                        .size(12.5)
                                        .strong(),
                                );
                            });
                        });
                });
            }
        }

        if retry_now {
            if let Some(rec) = self.cloud.live_reconnect.as_mut() {
                rec.next_at = std::time::Instant::now();
            }
            ctx.request_repaint();
        }
        if cancel_reconnect {
            self.cloud.live = None;
            self.cloud.live_reconnect = None;
            self.cloud.live_banner_dismissed = false;
            self.info("Cancelled Team Create auto-reconnect");
        }
        if let Some((u, p)) = manual_reconnect {
            self.request(crate::app::PendingAction::ReconnectTeamCreate(u, p));
        }
        if dismiss_banner {
            self.cloud.live_banner_dismissed = true;
        }
    }

    /// The status bar's Team Create item (nothing for a document that was
    /// never live).
    pub(crate) fn live_status_ui(&mut self, ui: &mut egui::Ui) {
        let Some(state) = self.live_indicator() else { return };
        let pending = |n: usize| if n == 0 { String::new() } else { format!(" · {n} not on the server") };
        let rtt = self.live_rtt_ms();
        let mode_label = if self.live_collab_editing_enabled() {
            "Drafts"
        } else {
            "Live Scripting"
        };
        let (text, color, tip) = match &state {
            Indicator::Joining => ("● Team Create: joining…".to_string(), theme::warn(), "Downloading the live place".to_string()),
            Indicator::Reconnecting { attempt, max_attempts, in_flight } => {
                let text = if *attempt > 0 {
                    format!("● Team Create: reconnecting ({attempt}/{max_attempts})…")
                } else {
                    "● Team Create: reconnecting…".to_string()
                };
                let tip = if *in_flight {
                    "Rejoining the live Team Create session"
                } else {
                    "Waiting briefly before retrying Team Create"
                };
                (text, theme::warn(), tip.to_string())
            }
            Indicator::Connected { pending: n } => {
                let rtt_suffix = rtt.map(|ms| format!(" · {ms} ms")).unwrap_or_default();
                (
                    format!("● Team Create: connected{rtt_suffix}{}", pending(*n)),
                    if *n == 0 { egui::Color32::from_rgb(90, 200, 120) } else { theme::warn() },
                    if *n == 0 {
                        format!("Mode: {mode_label}. Every edit is on the server; closing needs no save")
                    } else {
                        format!("Mode: {mode_label}. Some edits are not on the server (script drafts to commit, or edits that could not be sent); see Drafts or Output")
                    },
                )
            }
            Indicator::Paused { pending: n } => (
                format!("● Team Create: connected (paused for Play){}", pending(*n)),
                theme::warn(),
                "Server changes are applied when Play stops".to_string(),
            ),
            Indicator::Ended { reason } => (
                "● Team Create: disconnected".to_string(),
                theme::error(),
                format!("{reason}. Edits since then are only in this window: keep a local copy (Save As), then reconnect"),
            ),
        };
        ui.label(egui::RichText::new(text).color(color)).on_hover_text(tip);
        if matches!(state, Indicator::Ended { .. }) {
            let reconnect_target = self
                .cloud
                .ended_live
                .as_ref()
                .filter(|e| e.universe > 0 && e.place > 0)
                .map(|e| (e.universe, e.place));
            if let Some((u, p)) = reconnect_target {
                if ui
                    .add(
                        egui::Button::new(
                            egui::RichText::new("Reconnect")
                                .size(11.0)
                                .color(theme::text_on(theme::accent())),
                        )
                        .fill(theme::accent())
                        .corner_radius(3.0),
                    )
                    .on_hover_text("Rejoin the live Team Create session")
                    .clicked()
                {
                    self.request(crate::app::PendingAction::ReconnectTeamCreate(u, p));
                }
            }
        }
        ui.separator();
    }

    /// Remembers that the shown live session ended, for the indicator and
    /// for leaving the document (what the server may lack).
    pub(super) fn note_live_ended(&mut self, live: &LiveView, reason: &str) {
        let Some(document_id) = live.document_id else { return };
        let doc = self
            .game
            .play_saved_doc()
            .filter(|d| d.id == document_id)
            .unwrap_or(&self.game.doc);
        let window = live.unconfirmed_window();
        let mut lost: Vec<String> = lacking(doc, live);
        lost.extend(live.sent.iter().filter(|(at, _)| at.elapsed() <= window).map(|(_, l)| format!("{l} (sent just before the disconnect)")));
        self.cloud.ended_live = Some(EndedLive {
            document_id,
            universe: live.universe,
            place: live.place,
            reason: reason.to_string(),
            disconnect_revision: doc.place_revision,
            lost,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_synced_live_document_closes_without_asking() {
        assert_eq!(leave_decision(true, Some(Vec::new()), None, false), Leave::Free);
    }

    #[test]
    fn edits_the_server_lacks_are_listed() {
        let Leave::Ask { lacking, note } = leave_decision(true, Some(vec!["Workspace.Sign.Source: script draft not committed".into()]), None, false) else {
            panic!("must ask")
        };
        assert_eq!(lacking.len(), 1);
        assert!(note.contains("not on the Team Create server"), "{note}");
    }

    #[test]
    fn an_ended_session_without_post_disconnect_edits_or_loss_closes_freely() {
        let ended = EndedLive {
            document_id: 1,
            universe: 0,
            place: 0,
            reason: "stream reset".into(),
            disconnect_revision: 5,
            lost: vec![],
        };
        // Earlier synced edits leave `doc.dirty() == true` in Team Create,
        // but nothing was edited after disconnect and nothing was lost.
        assert_eq!(leave_decision(true, None, Some(&ended), false), Leave::Free);
        assert_eq!(leave_decision(false, None, Some(&ended), false), Leave::Free);
    }

    #[test]
    fn an_ended_session_with_post_disconnect_edits_asks_without_empty_list_wording() {
        let ended = EndedLive {
            document_id: 1,
            universe: 0,
            place: 0,
            reason: "stream reset".into(),
            disconnect_revision: 5,
            lost: vec![],
        };
        let Leave::Ask { lacking, note } = leave_decision(true, None, Some(&ended), true) else {
            panic!("must ask")
        };
        assert!(lacking.is_empty());
        assert!(note.contains("disconnected (stream reset)"), "{note}");
        assert!(!note.contains("listed"), "must not reference an empty list: {note}");
        // Once saved locally (`dirty == false`), leaving is free.
        assert_eq!(leave_decision(false, None, Some(&ended), true), Leave::Free);
    }

    #[test]
    fn an_ended_session_with_lost_edits_lists_them() {
        let ended = EndedLive {
            document_id: 1,
            universe: 0,
            place: 0,
            reason: "stream reset".into(),
            disconnect_revision: 5,
            lost: vec!["Workspace.Part.Position (sent just before the disconnect)".into()],
        };
        let Leave::Ask { lacking, note } = leave_decision(true, None, Some(&ended), false) else {
            panic!("must ask")
        };
        assert_eq!(lacking.len(), 1);
        assert!(note.contains("listed below"), "{note}");
        assert!(!note.contains("Edits made since then"), "{note}");

        let Leave::Ask { lacking, note } = leave_decision(true, None, Some(&ended), true) else {
            panic!("must ask")
        };
        assert_eq!(lacking.len(), 1);
        assert!(note.contains("Edits made since then"), "{note}");
        assert!(note.contains("listed below"), "{note}");
    }

    #[test]
    fn ordinary_documents_keep_the_unsaved_prompt() {
        assert_eq!(leave_decision(true, None, None, false), Leave::Ask { lacking: Vec::new(), note: String::new() });
        assert_eq!(leave_decision(false, None, None, false), Leave::Free);
    }

    #[test]
    fn reconnected_banner_holds_then_fades_out() {
        assert_eq!(reconnected_banner_opacity(0.0), Some(1.0));
        assert_eq!(reconnected_banner_opacity(2.0), Some(1.0));
        let mid = reconnected_banner_opacity(3.75).expect("mid-fade");
        assert!((mid - 0.5).abs() < 1e-4, "expected 0.5, got {mid}");
        assert_eq!(reconnected_banner_opacity(4.0), None);
    }
}
