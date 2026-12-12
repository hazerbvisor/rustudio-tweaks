//! 1:1 Dialogs, Prompts, Covers, Start Screen, and Toasts for `AnimationClipEditor`.

use std::path::PathBuf;

use egui::{Align, Align2, Color32, Context, Id, Layout, Pos2, Rect, RichText, Stroke, Ui, Vec2};
use rbx_dom_weak::types::Ref;

use crate::anim_editor::constants::{
    DEFAULT_ANIMATION_NAME, MAX_FRAMERATE, MAX_PLAYBACK_SPEED, MIN_FRAMERATE, MIN_PLAYBACK_SPEED,
    SCALE_UNITS,
};
use crate::anim_editor::model::{AnimationData, Tick};
use crate::anim_editor::state::{
    ActiveDialog, EditorState, GridSpeedSetting, MigrationChoice, PublishStatus,
    PublishToRobloxState, ToastKind, ValidationSeverity,
};
use crate::anim_editor::theme::AceTheme;

/// Result emitted when a modal dialog is confirmed.
#[derive(Debug, Clone, Default)]
pub enum DialogOutcome {
    #[default]
    None,
    CreateNew(String),
    SaveAs(String),
    RenameKeyframe(Tick, String),
    PromoteToCurves,
    ApplyReduction(AnimationData),
    ConfirmFbxImport {
        path: PathBuf,
        bytes: Option<Vec<u8>>,
        scale_factor: f32,
        is_r15: bool,
    },
    ApplyMigration(Vec<(Ref, MigrationChoice)>),
    FetchExistingAnimations {
        group_id: Option<u64>,
    },
    SubmitPublishToRoblox {
        title: String,
        description: String,
        group_id: Option<u64>,
        overwrite_asset_id: Option<u64>,
    },
}

/// Exact `Components/StartScreen`:
/// - When no rig is selected: displays "Select a rig to animate..."
/// - When a rig is selected with no clip: displays rig name, animation name field, and "Create" button.
pub fn show_start_screen(ui: &mut Ui, state: &mut EditorState, theme: &AceTheme) -> Option<String> {
    let rect = ui.available_rect_before_wrap();
    ui.painter().rect_filled(rect, 0.0, theme.background);

    use super::surfaces as form;
    let width = (rect.width() - 28.).clamp(220., 420.);
    if state.rig_cache.root_ref.is_none() {
        ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
            form::style(ui);
            ui.vertical_centered(|ui| {
                ui.add_space(((rect.height() - 84.) * 0.5).max(0.));
                form::badge(ui, "body-scan", theme.accent, 32.);
                ui.label(RichText::new("Select a rig to animate").size(15.).strong());
                ui.weak("Choose a model in Explorer or open Rig Builder in the Avatar tab.");
            });
        });
        return None;
    }

    let name_id = Id::new("ace_start_screen_clip_name");
    let mut clip_name = ui.ctx().data_mut(|d| {
        d.get_temp::<String>(name_id)
            .unwrap_or_else(|| DEFAULT_ANIMATION_NAME.to_string())
    });
    let mut created: Option<String> = None;
    let area =
        egui::Rect::from_center_size(rect.center(), Vec2::new(width, rect.height().min(102.)));
    ui.scope_builder(egui::UiBuilder::new().max_rect(area), |ui| {
        form::style(ui);
        form::card(ui).show(ui, |ui| {
            ui.set_width(width - 26.);
            ui.horizontal(|ui| {
                form::icon(ui, "keyframes", 19., theme.accent);
                ui.label(RichText::new("New animation").strong().size(15.));
                ui.add(
                    egui::Label::new(RichText::new(&state.rig_cache.root_name).weak()).truncate(),
                );
            });
            ui.horizontal(|ui| {
                let edit = ui.add_sized(
                    [(ui.available_width() - 104.).max(80.), 30.],
                    egui::TextEdit::singleline(&mut clip_name)
                        .vertical_align(Align::Center)
                        .hint_text("Animation name"),
                );
                let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let name = clip_name.trim();
                let clicked = ui
                    .add_enabled_ui(!name.is_empty(), |ui| form::primary(ui, "Create"))
                    .inner
                    .clicked();
                if (clicked || enter) && !name.is_empty() {
                    created = Some(name.to_string());
                }
            });
        });
    });

    ui.ctx().data_mut(|d| d.insert_temp(name_id, clip_name));
    created
}

/// Exact `Components/InactiveCover`: dimmed overlay blocking interaction.
pub fn show_inactive_cover(ui: &mut Ui, message: &str, theme: &AceTheme) {
    let rect = ui.available_rect_before_wrap();
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, theme.overlay_dim);
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        message,
        egui::FontId::proportional(theme.font_size_dialog),
        theme.start_screen_dark_text,
    );
}

/// Renders the currently active modal dialog (if any) and returns a [`DialogOutcome`].
pub fn show_active_dialog(
    ctx: &Context,
    state: &mut EditorState,
    theme: &AceTheme,
) -> DialogOutcome {
    if matches!(
        state.active_dialog,
        ActiveDialog::None | ActiveDialog::EditEvents(_)
    ) {
        return DialogOutcome::None;
    }

    let mut outcome = DialogOutcome::None;
    let mut close_dialog = false;
    let mut dialog = std::mem::take(&mut state.active_dialog);

    match &mut dialog {
        ActiveDialog::None | ActiveDialog::EditEvents(_) => {}

        ActiveDialog::CreateNewAnimation { name, error } => {
            show_text_entry_window(
                ctx,
                "Create New Animation",
                "Enter a name for the new animation clip:",
                "Animation Name",
                name,
                error,
                "Create",
                theme,
                &mut |submitted| {
                    let trimmed = submitted.trim().to_string();
                    if trimmed.is_empty() {
                        Err("Animation name cannot be empty.".to_string())
                    } else {
                        outcome = DialogOutcome::CreateNew(trimmed);
                        Ok(())
                    }
                },
                &mut close_dialog,
            );
        }

        ActiveDialog::SaveAs { name, error } => {
            show_text_entry_window(
                ctx,
                "Save Animation As",
                "Enter a name to save this animation clip:",
                "Animation Name",
                name,
                error,
                "Save",
                theme,
                &mut |submitted| {
                    let trimmed = submitted.trim().to_string();
                    if trimmed.is_empty() {
                        Err("Animation name cannot be empty.".to_string())
                    } else {
                        outcome = DialogOutcome::SaveAs(trimmed);
                        Ok(())
                    }
                },
                &mut close_dialog,
            );
        }

        ActiveDialog::OverwriteConfirm { name, .. } => {
            egui::Window::new("Overwrite Animation")
                .frame(crate::anim_editor::surfaces::window(ctx))
                .order(egui::Order::Foreground)
                .constrain_to(ctx.content_rect().shrink(8.0))
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .fixed_size(Vec2::new(360.0, 120.0))
                .show(ctx, |ui| {
                    crate::anim_editor::surfaces::style(ui);
                    ui.label(
                        RichText::new(format!(
                            "An animation named \"{name}\" already exists. Overwrite it?"
                        ))
                        .color(theme.dialog_text),
                    );
                    ui.add_space(12.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Overwrite").color(theme.accent_text),
                                )
                                .fill(theme.accent)
                                .min_size(Vec2::new(90.0, 25.0)),
                            )
                            .clicked()
                        {
                            outcome = DialogOutcome::SaveAs(name.clone());
                            close_dialog = true;
                        }
                        if ui
                            .add(egui::Button::new("Cancel").min_size(Vec2::new(90.0, 25.0)))
                            .clicked()
                        {
                            close_dialog = true;
                        }
                    });
                });
        }

        ActiveDialog::RenameKeyframe { tick, name } => {
            let mut dummy_err = None;
            let t = *tick;
            show_text_entry_window(
                ctx,
                "Rename Keyframe",
                "Enter a name for this keyframe:",
                "Keyframe Name",
                name,
                &mut dummy_err,
                "Confirm",
                theme,
                &mut |submitted| {
                    outcome = DialogOutcome::RenameKeyframe(t, submitted.trim().to_string());
                    Ok(())
                },
                &mut close_dialog,
            );
        }

        ActiveDialog::ChangeDuration {
            text,
            current_duration_frames,
            error,
        } => {
            let current_frames = *current_duration_frames;
            show_text_entry_window(
                ctx,
                "Change Duration",
                &format!("Current duration: {current_frames} frames"),
                "New Duration (frames)",
                text,
                error,
                "Confirm",
                theme,
                &mut |submitted| match submitted.trim().parse::<f32>() {
                    Ok(v) if v >= 1.0 => {
                        let ticks = ((v * crate::anim_editor::constants::TICK_FREQUENCY as f32)
                            / state.frame_rate.max(1) as f32)
                            .round() as Tick;
                        state.playback.editing_length = ticks.clamp(
                            crate::anim_editor::constants::MIN_TIMELINE_RANGE,
                            crate::anim_editor::constants::MAX_ANIMATION_LENGTH,
                        );
                        Ok(())
                    }
                    _ => Err("Enter a valid positive number of frames.".to_string()),
                },
                &mut close_dialog,
            );
        }

        ActiveDialog::ChangeFps { text, error } => {
            show_text_entry_window(
                ctx,
                "Custom Frame Rate",
                " ",
                "Custom Frame Rate [FPS]",
                text,
                error,
                "Confirm",
                theme,
                &mut |submitted| {
                    let trimmed = submitted.trim();
                    if trimmed.is_empty() {
                        return Err("Enter a frame rate.".to_string());
                    }
                    let parsed = trimmed
                        .parse::<f64>()
                        .map_err(|_| "Enter a valid number.".to_string())?;
                    let ceiled = parsed.ceil() as i64;
                    if ceiled < MIN_FRAMERATE as i64 {
                        return Err("Minimum frame rate is 1 fps".to_string());
                    }
                    if ceiled > MAX_FRAMERATE as i64 {
                        return Err("Maximum frame rate is 120 fps".to_string());
                    }
                    let fps = ceiled as u32;
                    state.frame_rate = fps;
                    if let Some(anim) = &mut state.animation_data {
                        anim.metadata.frame_rate = fps;
                    }
                    Ok(())
                },
                &mut close_dialog,
            );
        }

        ActiveDialog::ChangeGridSpeed { text, error } => {
            show_text_entry_window(
                ctx,
                "Custom Grid Speed",
                " ",
                "Custom Grid Speed [studs/s]",
                text,
                error,
                "Confirm",
                theme,
                &mut |submitted| {
                    let trimmed = submitted.trim();
                    if trimmed.is_empty() {
                        return Err("Enter a grid speed.".to_string());
                    }
                    let parsed = trimmed
                        .parse::<f64>()
                        .map_err(|_| "Enter a valid number.".to_string())?;
                    let ceiled = parsed.ceil() as f32;
                    state.settings.grid_speed = GridSpeedSetting::Custom(ceiled);
                    let _ = state.settings.save();
                    Ok(())
                },
                &mut close_dialog,
            );
        }

        ActiveDialog::ChangePlaybackSpeed { text, error } => {
            show_text_entry_window(
                ctx,
                "Custom Playback Speed",
                " ",
                "Custom Playback Speed",
                text,
                error,
                "Confirm",
                theme,
                &mut |submitted| {
                    let trimmed = submitted.trim();
                    let stripped = trimmed
                        .strip_suffix('x')
                        .or_else(|| trimmed.strip_suffix('X'))
                        .unwrap_or(trimmed)
                        .trim();
                    if stripped.is_empty() {
                        return Err("Enter a playback speed.".to_string());
                    }
                    let parsed = stripped
                        .parse::<f64>()
                        .map_err(|_| "Enter a valid number.".to_string())?;
                    let floored = ((parsed * 100.0).floor() / 100.0) as f32;
                    if floored < MIN_PLAYBACK_SPEED {
                        return Err("Minimum playback speed is 0.01x".to_string());
                    }
                    if floored > MAX_PLAYBACK_SPEED {
                        return Err("Maximum playback speed is 10x".to_string());
                    }
                    state.playback.playback_speed = floored;
                    state.playback.start_time_secs = None;
                    Ok(())
                },
                &mut close_dialog,
            );
        }

        ActiveDialog::PromoteToCurves => {
            egui::Window::new("Promote to Curves")
                .frame(crate::anim_editor::surfaces::window(ctx))
                .order(egui::Order::Foreground)
                .constrain_to(ctx.content_rect().shrink(8.0))
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .fixed_size(Vec2::new(340.0, 180.0))
                .show(ctx, |ui| {
                crate::anim_editor::surfaces::style(ui);
                    ui.label(
                        RichText::new(
                            "Promoting this animation to curves will convert all tracks into curve channels.\n\nCurve animations cannot be downgraded back to a KeyframeSequence.",
                        )
                        .color(theme.dialog_text),
                    );
                    ui.add_space(16.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Confirm").color(theme.accent_text),
                                )
                                .fill(theme.accent)
                                .min_size(Vec2::new(100.0, 25.0)),
                            )
                            .clicked()
                        {
                            outcome = DialogOutcome::PromoteToCurves;
                            close_dialog = true;
                        }
                        if ui
                            .add(egui::Button::new("Cancel").min_size(Vec2::new(100.0, 25.0)))
                            .clicked()
                        {
                            close_dialog = true;
                        }
                    });
                });
        }

        ActiveDialog::ReduceKeyframes(rk) => {
            egui::Window::new("Optimize Keyframes")
                .frame(crate::anim_editor::surfaces::window(ctx))
                .order(egui::Order::Foreground)
                .constrain_to(ctx.content_rect().shrink(8.0))
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .fixed_size(Vec2::new(400.0, 120.0))
                .show(ctx, |ui| {
                    crate::anim_editor::surfaces::style(ui);
                    let total = rk.prioritized_ticks.len().max(rk.initial_keyframes);
                    let max_slider = total.max(3);
                    let min_slider = 2usize;
                    let enabled = total > 2;
                    rk.target_keyframes = rk.target_keyframes.clamp(min_slider, max_slider);

                    ui.label(
                        RichText::new(format!(
                            "Keyframes: {} / {}",
                            rk.target_keyframes.min(total),
                            total
                        ))
                        .color(theme.dialog_text),
                    );
                    ui.add_space(6.0);

                    let mut val = rk.target_keyframes;
                    let slider_resp = ui.add_enabled(
                        enabled,
                        egui::Slider::new(&mut val, min_slider..=max_slider).show_value(false),
                    );
                    if slider_resp.changed() && val != rk.target_keyframes {
                        rk.target_keyframes = val;
                        rk.has_moved = true;
                        if let Some(source) = &rk.source_data {
                            let preview = crate::anim_editor::reduction::build_reduced_animation(
                                source,
                                &rk.prioritized_ticks,
                                rk.target_keyframes,
                            );
                            state.animation_data = Some(preview);
                        }
                    }

                    ui.add_space(12.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Button::new(RichText::new("OK").color(theme.accent_text))
                                    .fill(theme.accent)
                                    .min_size(Vec2::new(100.0, 25.0)),
                            )
                            .clicked()
                        {
                            if let Some(backup) = rk.animation_backup.take() {
                                state.history.push_waypoint(backup, state.tracks.clone());
                            }
                            if let Some(current) = state.animation_data.clone() {
                                outcome = DialogOutcome::ApplyReduction(current);
                            }
                            state.read_only = false;
                            state.is_dirty = true;
                            close_dialog = true;
                        }
                        if ui
                            .add(egui::Button::new("Cancel").min_size(Vec2::new(100.0, 25.0)))
                            .clicked()
                        {
                            if let Some(backup) = rk.animation_backup.take() {
                                state.animation_data = Some(backup);
                            }
                            state.read_only = false;
                            close_dialog = true;
                        }
                    });
                });
        }

        ActiveDialog::RigErrors { title, issues } => {
            egui::Window::new(title.as_str())
                .frame(crate::anim_editor::surfaces::window(ctx))
                .order(egui::Order::Foreground)
                .constrain_to(ctx.content_rect().shrink(8.0))
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .fixed_size(Vec2::new(420.0, 220.0))
                .show(ctx, |ui| {
                    crate::anim_editor::surfaces::style(ui);
                    egui::ScrollArea::vertical()
                        .max_height(155.0)
                        .show(ui, |ui| {
                            for (idx, issue) in issues.iter().enumerate() {
                                if idx > 0 {
                                    ui.add_space(8.0);
                                }
                                let (icon, col) = match issue.severity {
                                    ValidationSeverity::Error => ("✖", theme.dialog_error_text),
                                    ValidationSeverity::Warning => {
                                        ("⚠", Color32::from_rgb(240, 180, 50))
                                    }
                                };
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(RichText::new(icon).color(col).strong());
                                    ui.label(
                                        RichText::new(&issue.message).color(theme.dialog_text),
                                    );
                                });
                                for detail in &issue.details {
                                    ui.horizontal(|ui| {
                                        ui.add_space(22.0);
                                        ui.label(
                                            RichText::new(format!("- {detail}"))
                                                .size(theme.font_size_dialog_sub)
                                                .color(theme.dialog_sub_text),
                                        );
                                    });
                                }
                            }
                        });
                    ui.add_space(10.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(egui::Button::new("OK").min_size(Vec2::new(100.0, 25.0)))
                            .clicked()
                        {
                            close_dialog = true;
                        }
                    });
                });
        }

        ActiveDialog::ImportSettings(imp) => {
            egui::Window::new("Import Animation Settings")
                .frame(crate::anim_editor::surfaces::window(ctx))
                .order(egui::Order::Foreground)
                .constrain_to(ctx.content_rect().shrink(8.0))
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .fixed_size(Vec2::new(480.0, 250.0))
                .show(ctx, |ui| {
                    crate::anim_editor::surfaces::style(ui);
                    egui::Grid::new("ace_import_settings_grid")
                        .num_columns(2)
                        .spacing(Vec2::new(12.0, 10.0))
                        .show(ui, |ui| {
                            ui.label(RichText::new("Rig Type:").color(theme.dialog_text));
                            ui.horizontal(|ui| {
                                ui.radio_value(&mut imp.rig_type_index, 0, "R15");
                                ui.radio_value(&mut imp.rig_type_index, 1, "Custom");
                            });
                            ui.end_row();

                            ui.label(RichText::new("Scale Unit:").color(theme.dialog_text));
                            let current_unit = SCALE_UNITS
                                .get(imp.scale_unit_index)
                                .copied()
                                .unwrap_or(SCALE_UNITS[0]);
                            egui::ComboBox::from_id_salt("ace_import_scale_unit")
                                .selected_text(current_unit.name)
                                .show_ui(ui, |ui| {
                                    for (i, unit) in SCALE_UNITS.iter().enumerate() {
                                        ui.selectable_value(
                                            &mut imp.scale_unit_index,
                                            i,
                                            unit.name,
                                        );
                                    }
                                });
                            ui.end_row();

                            ui.label(RichText::new("Scale Factor:").color(theme.dialog_text));
                            ui.add(
                                egui::TextEdit::singleline(&mut imp.scale_factor_text)
                                    .desired_width(120.0),
                            );
                            ui.end_row();

                            if !imp.track_selection_items.is_empty() {
                                ui.label(
                                    RichText::new("Animation Track:").color(theme.dialog_text),
                                );
                                let sel_text = imp
                                    .track_selection_items
                                    .get(imp.selected_track_index)
                                    .cloned()
                                    .unwrap_or_default();
                                egui::ComboBox::from_id_salt("ace_import_track_sel")
                                    .selected_text(sel_text)
                                    .show_ui(ui, |ui| {
                                        for (i, item) in
                                            imp.track_selection_items.iter().enumerate()
                                        {
                                            ui.selectable_value(
                                                &mut imp.selected_track_index,
                                                i,
                                                item,
                                            );
                                        }
                                    });
                                ui.end_row();
                            }
                        });

                    ui.add_space(16.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Button::new(RichText::new("Import").color(theme.accent_text))
                                    .fill(theme.accent)
                                    .min_size(Vec2::new(100.0, 25.0)),
                            )
                            .clicked()
                        {
                            let unit = SCALE_UNITS
                                .get(imp.scale_unit_index)
                                .copied()
                                .unwrap_or(SCALE_UNITS[0]);
                            let mult = imp
                                .scale_factor_text
                                .trim()
                                .parse::<f64>()
                                .ok()
                                .filter(|&v| v > 0.0)
                                .unwrap_or(1.0);
                            outcome = DialogOutcome::ConfirmFbxImport {
                                path: imp.fbx_path.clone().unwrap_or_default(),
                                bytes: imp.fbx_bytes.clone(),
                                scale_factor: (unit.factor * mult) as f32,
                                is_r15: imp.rig_type_index == 0,
                            };
                            close_dialog = true;
                        }
                        if ui
                            .add(egui::Button::new("Cancel").min_size(Vec2::new(100.0, 25.0)))
                            .clicked()
                        {
                            close_dialog = true;
                        }
                    });
                });
        }

        ActiveDialog::Migration { items } => {
            egui::Window::new("Migrate Animation Clips")
                .frame(crate::anim_editor::surfaces::window(ctx))
                .order(egui::Order::Foreground)
                .constrain_to(ctx.content_rect().shrink(8.0))
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .fixed_size(Vec2::new(600.0, 280.0))
                .show(ctx, |ui| {
                crate::anim_editor::surfaces::style(ui);
                    ui.label(
                        RichText::new(
                            "The Animation Clip Editor now stores animations in ServerStorage. The following animations have been found attached to your rig and should either be deleted or migrated to the new location.",
                        )
                        .color(theme.dialog_text),
                    );
                    ui.add_space(8.0);

                    // Bulk header selector
                    let all_choice = items.first().and_then(|first| {
                        items
                            .iter()
                            .all(|it| it.choice == first.choice)
                            .then_some(first.choice)
                    });
                    ui.horizontal(|ui| {
                        ui.strong("Animation Clip");
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            for (choice, label) in [
                                (MigrationChoice::Ignore, "Ignore"),
                                (MigrationChoice::Migrate, "Migrate"),
                                (MigrationChoice::Delete, "Delete"),
                            ] {
                                if ui.radio(all_choice == Some(choice), label).clicked() {
                                    for it in items.iter_mut() {
                                        it.choice = choice;
                                    }
                                }
                            }
                            ui.label(RichText::new("All:").color(theme.dialog_sub_text));
                        });
                    });
                    ui.separator();

                    egui::ScrollArea::vertical()
                        .max_height(130.0)
                        .show(ui, |ui| {
                            for item in items.iter_mut() {
                                ui.horizontal(|ui| {
                                    ui.label(&item.name);
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        ui.radio_value(
                                            &mut item.choice,
                                            MigrationChoice::Ignore,
                                            "Ignore",
                                        );
                                        ui.radio_value(
                                            &mut item.choice,
                                            MigrationChoice::Migrate,
                                            "Migrate",
                                        );
                                        ui.radio_value(
                                            &mut item.choice,
                                            MigrationChoice::Delete,
                                            "Delete",
                                        );
                                    });
                                });
                            }
                        });

                    ui.add_space(10.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Button::new(RichText::new("OK").color(theme.accent_text))
                                    .fill(theme.accent)
                                    .min_size(Vec2::new(100.0, 25.0)),
                            )
                            .clicked()
                        {
                            let choices = items
                                .iter()
                                .map(|it| (it.anim_ref, it.choice))
                                .collect();
                            outcome = DialogOutcome::ApplyMigration(choices);
                            close_dialog = true;
                        }
                        if ui
                            .add(egui::Button::new("Skip").min_size(Vec2::new(100.0, 25.0)))
                            .clicked()
                        {
                            close_dialog = true;
                        }
                    });
                });
        }

        ActiveDialog::ImportFromRoblox {
            asset_id_text,
            error,
        } => {
            show_text_entry_window(
                ctx,
                "Import from Roblox",
                "Enter an Animation Asset ID:",
                "Asset ID",
                asset_id_text,
                error,
                "Import",
                theme,
                &mut |submitted| {
                    if submitted.trim().parse::<u64>().is_ok() {
                        Ok(())
                    } else {
                        Err("Enter a valid numeric Asset ID.".to_string())
                    }
                },
                &mut close_dialog,
            );
        }

        ActiveDialog::PublishToRoblox(ref mut ps) => {
            show_publish_to_roblox_window(ctx, ps, theme, &mut outcome, &mut close_dialog);
        }

        ActiveDialog::InProgress { text, cancellable } => {
            egui::Window::new("Please Wait")
                .frame(crate::anim_editor::surfaces::window(ctx))
                .order(egui::Order::Foreground)
                .constrain_to(ctx.content_rect().shrink(8.0))
                .title_bar(false)
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .fixed_size(Vec2::new(320.0, 120.0))
                .show(ctx, |ui| {
                    crate::anim_editor::surfaces::style(ui);
                    ui.vertical_centered(|ui| {
                        ui.add_space(12.0);
                        ui.spinner();
                        ui.add_space(8.0);
                        ui.label(RichText::new(text.as_str()).color(theme.dialog_text));
                        if *cancellable {
                            ui.add_space(10.0);
                            if ui
                                .add(egui::Button::new("Cancel").min_size(Vec2::new(100.0, 25.0)))
                                .clicked()
                            {
                                close_dialog = true;
                            }
                        }
                    });
                });
        }
    }

    if !close_dialog {
        state.active_dialog = dialog;
    }

    outcome
}

#[allow(clippy::too_many_arguments)]
fn show_publish_to_roblox_window(
    ctx: &Context,
    ps: &mut PublishToRobloxState,
    theme: &AceTheme,
    outcome: &mut DialogOutcome,
    close_dialog: &mut bool,
) {
    let uploading = matches!(ps.status, PublishStatus::Uploading);
    if uploading || ps.loading_creators || ps.loading_existing {
        ctx.request_repaint();
    }

    let mut open = true;
    egui::Window::new("Asset Configuration — Publish Animation")
        .frame(crate::anim_editor::surfaces::window(ctx))
        .order(egui::Order::Foreground)
        .constrain_to(ctx.content_rect().shrink(8.0))
        .collapsible(false)
        .resizable(false)
        .open(&mut open)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .fixed_size(Vec2::new(440.0, 0.0))
        .show(ctx, |ui| {
                crate::anim_editor::surfaces::style(ui);
            ui.set_min_width(420.0);

            // Success view (mirrors Studio's Asset Configuration completion screen)
            if let PublishStatus::Succeeded {
                asset_id,
                revision_id,
                ref mut copied,
            } = ps.status
            {
                let uri = format!("rbxassetid://{asset_id}");
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("✔")
                            .color(Color32::from_rgb(80, 210, 120))
                            .size(18.0)
                            .strong(),
                    );
                    let heading = match revision_id {
                        Some(v) if ps.overwrite_mode => {
                            format!("Successfully updated animation (version {v})")
                        }
                        _ => "Successfully submitted animation!".to_string(),
                    };
                    ui.label(
                        RichText::new(heading)
                            .color(theme.dialog_text)
                            .size(14.0)
                            .strong(),
                    );
                });
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("ID:").color(theme.dimmed_text));
                    let mut id_str = asset_id.to_string();
                    ui.add(
                        egui::TextEdit::singleline(&mut id_str)
                            .desired_width(140.0)
                            .interactive(true),
                    );
                    if ui.button("Copy ID").clicked() {
                        ctx.copy_text(asset_id.to_string());
                        *copied = true;
                    }
                    if ui.button("Copy rbxassetid://").clicked() {
                        ctx.copy_text(uri.clone());
                        *copied = true;
                    }
                });
                ui.add_space(4.0);
                ui.label(
                    RichText::new(&uri)
                        .monospace()
                        .small()
                        .color(theme.dimmed_text),
                );
                if *copied {
                    ui.label(
                        RichText::new("Copied to clipboard")
                            .small()
                            .color(Color32::from_rgb(80, 210, 120)),
                    );
                }
                ui.add_space(12.0);
                ui.separator();
                ui.add_space(6.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(
                            egui::Button::new(RichText::new("Close").color(theme.accent_text))
                                .fill(theme.accent)
                                .min_size(Vec2::new(88.0, 26.0)),
                        )
                        .clicked()
                    {
                        *close_dialog = true;
                    }
                });
                return;
            }

            if uploading {
                ui.vertical_centered(|ui| {
                    ui.add_space(18.0);
                    ui.spinner();
                    ui.add_space(10.0);
                    let verb = if ps.overwrite_mode {
                        "Updating animation on Roblox..."
                    } else {
                        "Publishing animation to Roblox..."
                    };
                    ui.label(RichText::new(verb).color(theme.dialog_text));
                    ui.add_space(18.0);
                });
                return;
            }

            if !ps.signed_in {
                egui::Frame::NONE
                    .fill(Color32::from_rgb(65, 45, 22))
                    .corner_radius(4.0)
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(
                                "You are not signed in. Sign in via the Account menu to publish animations to Roblox.",
                            )
                            .color(Color32::from_rgb(255, 215, 140))
                            .small(),
                        );
                    });
                ui.add_space(8.0);
            }

            // Mode toggle: Create New vs Overwrite Existing
            ui.horizontal(|ui| {
                if ui
                    .selectable_label(!ps.overwrite_mode, "Create New")
                    .clicked()
                {
                    ps.overwrite_mode = false;
                }
                if ui
                    .selectable_label(ps.overwrite_mode, "Overwrite Existing...")
                    .clicked()
                {
                    ps.overwrite_mode = true;
                }
            });
            ui.separator();
            ui.add_space(6.0);

            // Creator selector (Me + user's groups)
            let selected_label = ps
                .creators
                .get(ps.creator_index)
                .map(|c| c.label.as_str())
                .unwrap_or("Me");

            egui::Grid::new("ace_publish_form_grid")
                .num_columns(2)
                .spacing([12.0, 8.0])
                .show(ui, |ui| {
                    ui.label(RichText::new("Title").color(theme.dialog_text));
                    ui.add(
                        egui::TextEdit::singleline(&mut ps.title)
                            .char_limit(50)
                            .desired_width(310.0)
                            .hint_text("Animation name"),
                    );
                    ui.end_row();

                    ui.label(RichText::new("Description").color(theme.dialog_text));
                    ui.add(
                        egui::TextEdit::multiline(&mut ps.description)
                            .char_limit(1000)
                            .desired_rows(3)
                            .desired_width(310.0)
                            .hint_text("Optional description"),
                    );
                    ui.end_row();

                    ui.label(RichText::new("Creator").color(theme.dialog_text));
                    ui.horizontal(|ui| {
                        egui::ComboBox::from_id_salt("ace_publish_creator")
                            .width(270.0)
                            .selected_text(selected_label)
                            .show_ui(ui, |ui| {
                                for (idx, creator) in ps.creators.iter().enumerate() {
                                    ui.selectable_value(
                                        &mut ps.creator_index,
                                        idx,
                                        &creator.label,
                                    );
                                }
                            });
                        if ps.loading_creators {
                            ui.spinner();
                        }
                    });
                    ui.end_row();
                });

            let current_group = ps
                .creators
                .get(ps.creator_index)
                .and_then(|c| c.group_id);

            // Overwrite Existing picker + direct Asset ID input
            if ps.overwrite_mode {
                if ps.signed_in
                    && !ps.loading_existing
                    && ps.existing_loaded_for != Some(current_group)
                {
                    ps.loading_existing = true;
                    ps.existing_loaded_for = Some(current_group);
                    ps.existing_error = None;
                    *outcome = DialogOutcome::FetchExistingAnimations {
                        group_id: current_group,
                    };
                }

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Target Asset ID").color(theme.dialog_text));
                    ui.add(
                        egui::TextEdit::singleline(&mut ps.existing_asset_id_text)
                            .desired_width(210.0)
                            .hint_text("123456789 or rbxassetid://..."),
                    );
                    if ps.signed_in && !ps.loading_existing && ui.small_button("Refresh").clicked() {
                        ps.loading_existing = true;
                        ps.existing_loaded_for = Some(current_group);
                        ps.existing_error = None;
                        *outcome = DialogOutcome::FetchExistingAnimations {
                            group_id: current_group,
                        };
                    }
                });

                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut ps.existing_filter)
                            .desired_width(390.0)
                            .hint_text("Filter existing animations..."),
                    );
                });
                ui.add_space(4.0);

                egui::Frame::NONE
                    .fill(theme.timeline_bg)
                    .stroke(Stroke::new(1.0, theme.border))
                    .corner_radius(3.0)
                    .inner_margin(egui::Margin::same(4))
                    .show(ui, |ui| {
                        ui.set_width(398.0);
                        ui.set_min_height(110.0);
                        if ps.loading_existing {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(
                                    RichText::new("Loading existing animations...")
                                        .small()
                                        .color(theme.dimmed_text),
                                );
                            });
                        } else if let Some(err) = &ps.existing_error {
                            ui.label(
                                RichText::new(err)
                                    .small()
                                    .color(Color32::from_rgb(235, 110, 110)),
                            );
                        } else if ps.existing_animations.is_empty() {
                            ui.label(
                                RichText::new(
                                    "No existing animations found for this creator. You can still enter an Asset ID above.",
                                )
                                .small()
                                .color(theme.dimmed_text),
                            );
                        } else {
                            let filter = ps.existing_filter.trim().to_ascii_lowercase();
                            let parsed_cur = crate::anim_editor::publish::parse_animation_asset_id(
                                &ps.existing_asset_id_text,
                            );
                            egui::ScrollArea::vertical()
                                .max_height(120.0)
                                .show(ui, |ui| {
                                    for item in &ps.existing_animations {
                                        if !filter.is_empty()
                                            && !item.name.to_ascii_lowercase().contains(&filter)
                                            && !item.id.to_string().contains(&filter)
                                        {
                                            continue;
                                        }
                                        let selected = parsed_cur == Some(item.id);
                                        let row = format!("{}  ({})", item.name, item.id);
                                        if ui.selectable_label(selected, row).clicked() {
                                            ps.existing_asset_id_text = item.id.to_string();
                                            if ps.title.trim().is_empty()
                                                || ps.title == DEFAULT_ANIMATION_NAME
                                            {
                                                ps.title = item.name.clone();
                                            }
                                        }
                                    }
                                });
                        }
                    });
            }

            if let PublishStatus::Failed(ref err) = ps.status {
                ui.add_space(8.0);
                ui.label(
                    RichText::new(err)
                        .color(Color32::from_rgb(240, 100, 100))
                        .small(),
                );
            }

            let parsed_overwrite = if ps.overwrite_mode {
                crate::anim_editor::publish::parse_animation_asset_id(&ps.existing_asset_id_text)
            } else {
                None
            };
            let title_ok = !ps.title.trim().is_empty();
            let overwrite_ok = !ps.overwrite_mode || parsed_overwrite.is_some();
            let can_submit = ps.signed_in && title_ok && overwrite_ok;

            ui.add_space(10.0);
            ui.separator();
            ui.add_space(6.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let submit_label = if ps.overwrite_mode {
                    "Overwrite"
                } else {
                    "Submit"
                };
                if ui
                    .add_enabled(
                        can_submit,
                        egui::Button::new(RichText::new(submit_label).color(theme.accent_text))
                            .fill(theme.accent)
                            .min_size(Vec2::new(96.0, 26.0)),
                    )
                    .clicked()
                {
                    ps.status = PublishStatus::Uploading;
                    *outcome = DialogOutcome::SubmitPublishToRoblox {
                        title: ps.title.trim().to_string(),
                        description: ps.description.trim().to_string(),
                        group_id: current_group,
                        overwrite_asset_id: parsed_overwrite,
                    };
                }
                if ui
                    .add(egui::Button::new("Cancel").min_size(Vec2::new(80.0, 26.0)))
                    .clicked()
                {
                    *close_dialog = true;
                }
            });
        });

    if !open && !uploading {
        *close_dialog = true;
    }
}

#[allow(clippy::too_many_arguments)]
fn show_text_entry_window(
    ctx: &Context,
    title: &str,
    prompt_text: &str,
    input_label: &str,
    text: &mut String,
    error: &mut Option<String>,
    confirm_label: &str,
    theme: &AceTheme,
    on_submit: &mut dyn FnMut(&str) -> Result<(), String>,
    close_dialog: &mut bool,
) {
    egui::Window::new(title)
        .frame(crate::anim_editor::surfaces::window(ctx))
        .order(egui::Order::Foreground)
        .constrain_to(ctx.content_rect().shrink(8.0))
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .fixed_size(Vec2::new(380.0, 130.0))
        .show(ctx, |ui| {
            crate::anim_editor::surfaces::style(ui);
            if !prompt_text.trim().is_empty() {
                ui.label(RichText::new(prompt_text).color(theme.dialog_text));
                ui.add_space(6.0);
            }

            let mut submit_now = false;
            ui.horizontal(|ui| {
                if !input_label.is_empty() {
                    ui.label(RichText::new(input_label).color(theme.dialog_text));
                }
                let edit =
                    ui.add(egui::TextEdit::singleline(text).desired_width(ui.available_width()));
                if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    submit_now = true;
                }
            });

            if let Some(err) = error.as_ref() {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(err)
                        .size(theme.font_size_dialog_sub)
                        .color(theme.dialog_error_text),
                );
            }

            ui.add_space(12.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(
                        egui::Button::new(RichText::new(confirm_label).color(theme.accent_text))
                            .fill(theme.accent)
                            .min_size(Vec2::new(100.0, 25.0)),
                    )
                    .clicked()
                {
                    submit_now = true;
                }
                if ui
                    .add(egui::Button::new("Cancel").min_size(Vec2::new(100.0, 25.0)))
                    .clicked()
                {
                    *close_dialog = true;
                }
            });

            if submit_now {
                match on_submit(text) {
                    Ok(()) => {
                        *error = None;
                        *close_dialog = true;
                    }
                    Err(msg) => {
                        *error = Some(msg);
                    }
                }
            }
        });
}

/// Renders `NoticeToast` (3.0s show + 0.5s fade) and `ActionToast` overlays inside `panel_rect`.
pub fn show_toasts(
    ctx: &Context,
    panel_rect: Rect,
    state: &mut EditorState,
    theme: &AceTheme,
    _dt: f32,
) {
    let now = ctx.input(|i| i.time);
    let mut clear_toast = false;

    if let Some(toast) = &mut state.toast.active {
        match toast {
            ToastKind::Notice {
                text,
                started_at_secs,
                show_secs,
                fade_secs,
            } => {
                if *started_at_secs <= 0.0 || *started_at_secs > now + 1.0 {
                    *started_at_secs = now;
                }
                let elapsed = (now - *started_at_secs).max(0.0);
                let total = (*show_secs).max(0.0);
                if elapsed >= total {
                    clear_toast = true;
                } else {
                    let fade_start = (total - *fade_secs).max(0.0);
                    let alpha = if elapsed >= fade_start && *fade_secs > 0.0 {
                        (1.0 - ((elapsed - fade_start) / *fade_secs) as f32).clamp(0.0, 1.0)
                    } else {
                        1.0
                    };

                    // Keep repainting smoothly until toast expires.
                    ctx.request_repaint();

                    let bg = theme.background.gamma_multiply(alpha);
                    let border = theme.border.gamma_multiply(alpha);
                    let fg = theme.toast_text.gamma_multiply(alpha);

                    let anchor = Pos2::new(panel_rect.center().x, panel_rect.max.y - 28.0);
                    egui::Area::new(Id::new("ace_notice_toast"))
                        .order(egui::Order::Foreground)
                        .fixed_pos(anchor)
                        .pivot(Align2::CENTER_BOTTOM)
                        .interactable(false)
                        .show(ctx, |ui| {
                            egui::Frame::NONE
                                .fill(bg)
                                .stroke(Stroke::new(1.0, border))
                                .corner_radius(4.0)
                                .inner_margin(egui::Margin::symmetric(20, 8))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(text.as_str())
                                            .size(theme.font_size_dialog)
                                            .color(fg),
                                    );
                                });
                        });
                }
            }
            ToastKind::Action {
                text,
                primary_label,
                secondary_label,
                ..
            } => {
                let anchor = Pos2::new(panel_rect.max.x - 28.0, panel_rect.max.y - 28.0);
                egui::Area::new(Id::new("ace_action_toast"))
                    .order(egui::Order::Foreground)
                    .fixed_pos(anchor)
                    .pivot(Align2::RIGHT_BOTTOM)
                    .show(ctx, |ui| {
                        egui::Frame::NONE
                            .fill(theme.background)
                            .stroke(Stroke::new(1.0, theme.border))
                            .corner_radius(4.0)
                            .inner_margin(egui::Margin::symmetric(20, 15))
                            .show(ui, |ui| {
                                ui.set_width(340.0);
                                ui.label(
                                    RichText::new(text.as_str())
                                        .size(theme.font_size_dialog)
                                        .color(theme.toast_text),
                                );
                                ui.add_space(10.0);
                                ui.horizontal(|ui| {
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new(primary_label.as_str())
                                                    .color(theme.accent_text),
                                            )
                                            .fill(theme.accent)
                                            .min_size(Vec2::new(100.0, 25.0)),
                                        )
                                        .clicked()
                                    {
                                        clear_toast = true;
                                    }
                                    if ui
                                        .add(
                                            egui::Button::new(secondary_label.as_str())
                                                .min_size(Vec2::new(100.0, 25.0)),
                                        )
                                        .clicked()
                                    {
                                        clear_toast = true;
                                    }
                                });
                            });
                    });
            }
        }
    }

    if clear_toast {
        state.toast.clear();
    }
}
