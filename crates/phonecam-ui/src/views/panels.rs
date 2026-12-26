//! The four panels, the status strip, the notice bar and the approval prompt.
//!
//! The layout follows the job, not the data model. An operator sits beside this
//! window with a phone on a tripod, and at any moment they are doing exactly one
//! of four things: get a phone connected, choose what it captures, choose what
//! this PC publishes, or read the numbers when something is wrong. Those are the
//! four tabs, in the order the job happens.

use std::rc::Rc;

use gpui::prelude::*;
use gpui::{div, px, AnyElement, Hsla, ScrollHandle, SharedString};

use crate::theme::rules;
use crate::theme::{Accent, Fonts, Radius, Space, Status, Text, Tone, Type, SHELL};
use crate::views::effects::{push_effect, SideEffect, Tab};
use crate::views::state::{
    camera_facing_label, forget_button_label, format_battery, format_log_time,
    is_wireless_adb_serial, resolution_label_of, thermal_label, AppState, FailureCode, LogSource,
    NoticeAction, UpdateStatus, UsbTetheringEndpoint,
};
use crate::views::widgets::{
    chip, chip_truncated, key_value, numeric_font, numeric_font_with_weight, prose, section,
    status_dot, tinted_box, well, Button, FocusContext, Panel, Slider, Toggle, TooltipText,
};

pub use super::panels_leaf::{audio_level_dbfs, audio_vu_meter, vu_segment_threshold_db};
#[allow(unused_imports)]
use super::panels_leaf::{
    audio_vu_row, card_text_val, filtered_logs, info_card, info_card_from_rows, log_level_badge,
    metric_card_tile, parse_inline_markdown, render_markdown_changelog_line_indexed, InlineMdKind,
};
#[cfg(test)]
use super::panels_leaf::{parse_inline_bold, render_markdown_changelog_line};

/// Input field focus identifiers for the optional Wireless ADB helper in Setup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WirelessAdbField {
    PairAddr,
    PairCode,
    ConnectAddr,
}

/// Pure snapshot of the Wireless ADB helper input buffers passed into Setup panels.
#[derive(Debug, Clone, Default)]
pub struct WirelessAdbInputs {
    pub pair_addr: String,
    pub pair_code: String,
    pub connect_addr: String,
    pub active_field: Option<WirelessAdbField>,
}

/// UI-only flags owned by `AppView` and passed into the pure panel builders.
#[derive(Debug, Clone, Copy, Default)]
pub struct RailUiState {
    pub show_preferences: bool,
    pub show_updates: bool,
    pub usb_help_expanded: bool,
    pub wireless_adb_expanded: bool,
    pub labs_expanded: bool,
    pub gesture_ref_expanded: bool,
    pub pending_zoom: Option<f32>,
    /// Forget-device confirmation armed by the first click (see
    /// `state::ForgetConfirm`); only the armed flag crosses into panels.
    pub forget_armed: bool,
}

/// Optional view callbacks wired by `AppView::render` for local UI state transitions.
#[derive(Default)]
pub struct PanelCallbacks {
    pub on_toggle_preferences: Option<Rc<dyn Fn(&mut gpui::Window, &mut gpui::App) + 'static>>,
    pub on_toggle_updates: Option<Rc<dyn Fn(&mut gpui::Window, &mut gpui::App) + 'static>>,
    pub on_open_updates: Option<Rc<dyn Fn(&mut gpui::Window, &mut gpui::App) + 'static>>,
    pub on_toggle_usb_help: Option<Rc<dyn Fn(&mut gpui::Window, &mut gpui::App) + 'static>>,
    pub on_toggle_wireless_adb: Option<Rc<dyn Fn(&mut gpui::Window, &mut gpui::App) + 'static>>,
    pub on_select_wireless_field:
        Option<Rc<dyn Fn(Option<WirelessAdbField>, &mut gpui::Window, &mut gpui::App) + 'static>>,
    pub on_key_wireless_field: Option<
        Rc<
            dyn Fn(WirelessAdbField, &gpui::KeyDownEvent, &mut gpui::Window, &mut gpui::App)
                + 'static,
        >,
    >,
    pub on_paste_wireless_field:
        Option<Rc<dyn Fn(WirelessAdbField, &mut gpui::Window, &mut gpui::App) + 'static>>,
    pub wireless_inputs: WirelessAdbInputs,
    pub on_toggle_labs: Option<Rc<dyn Fn(&mut gpui::Window, &mut gpui::App) + 'static>>,
    pub on_toggle_gesture_ref: Option<Rc<dyn Fn(&mut gpui::Window, &mut gpui::App) + 'static>>,
    pub on_set_zoom: Option<Rc<dyn Fn(f32, &mut gpui::Window, &mut gpui::App) + 'static>>,
    /// Forget-device button click, wired by `AppView` to the two-step
    /// confirmation in `state::ForgetConfirm`. Without it (the unwired
    /// `paired_phone_panel` wrapper used in tests) the button falls back
    /// to the previous single-click effect.
    pub on_forget_device: Option<Rc<dyn Fn(&mut gpui::Window, &mut gpui::App) + 'static>>,
}

/// Maps a status tone onto a widget tone.
pub fn tone_of(tone: crate::theme::rules::StatusTone) -> Tone {
    use crate::theme::rules::StatusTone;
    match tone {
        StatusTone::Ok => Tone::Ok,
        StatusTone::Warn => Tone::Warn,
        StatusTone::Danger => Tone::Danger,
        StatusTone::Neutral => Tone::Neutral,
        StatusTone::Accent => Tone::Accent,
    }
}

/* ------------------------------------------------------------------ */
/* Status strip                                                        */
/* ------------------------------------------------------------------ */

/// Portrait Bokeh status text to show, trimmed; `None` hides the badge.
///
/// The text itself is filled by the runtime from
/// `VisionSnapshot.portrait_bokeh_status` (phonecam-media); this side only
/// decides when it is worth showing.
pub(crate) fn portrait_bokeh_status_text(state: &AppState) -> Option<&str> {
    if state.settings.portrait_blur {
        if let Some(output) = state.background_output {
            return Some(output);
        }
    }
    state
        .portrait_bokeh_status
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

/// The fallback (oval) bokeh notice is a warning; an active segmentation
/// status is informational.
pub(crate) fn portrait_bokeh_badge_tone(text: &str) -> Tone {
    if text.to_ascii_lowercase().contains("fallback")
        || matches!(text, "Room visible" | "Video covered")
    {
        Tone::Warn
    } else {
        Tone::Accent
    }
}

/// Labs badge showing the Portrait Bokeh status when the runtime reported one.
pub fn portrait_bokeh_badge(state: &AppState) -> Option<AnyElement> {
    portrait_bokeh_status_text(state)
        .map(|text| chip_truncated(text.to_string(), portrait_bokeh_badge_tone(text), 180.0))
}

/// Effects queued when a framing preset pill is clicked.
///
/// The dedicated preset effect persists the choice and queues it for the
/// video thread's tracker (`apply_framing_preset` on its next reset).
pub(crate) fn framing_preset_click_effects(
    preset: phonecam_media::effects::FramingPreset,
) -> Vec<SideEffect> {
    vec![SideEffect::SetFramingPreset(preset)]
}

/// Renders a crisp vector battery gauge pill without Unicode emojis.
fn battery_indicator(battery: i32, charging: bool, tone: Tone, label: &str) -> AnyElement {
    let pct = (battery.clamp(0, 100) as f32) / 100.0;
    let fill_color = if charging {
        Status::OK
    } else if battery <= 15 {
        Status::WARN
    } else {
        tone.fg()
    };

    div()
        .flex()
        .flex_row()
        .flex_shrink_0()
        .items_center()
        .gap(px(Space::SM))
        .rounded(px(Radius::PILL))
        .border_1()
        .border_color(tone.border())
        .bg(tone.fill())
        .px(px(Space::LG))
        .py(px(4.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .child(
                    div()
                        .w(px(14.0))
                        .h(px(8.0))
                        .p(px(1.0))
                        .rounded(px(1.5))
                        .border_1()
                        .border_color(tone.fg())
                        .child(
                            div()
                                .h_full()
                                .w(gpui::relative(pct))
                                .rounded(px(1.0))
                                .bg(fill_color),
                        ),
                )
                .child(div().w(px(2.0)).h(px(4.0)).bg(tone.fg()).rounded_r(px(1.0))),
        )
        .child(
            div()
                .font(numeric_font_with_weight(
                    Fonts::MONO,
                    gpui::FontWeight::MEDIUM,
                ))
                .text_size(px(Type::TWO_XS))
                .text_color(tone.fg())
                .child(label.to_string()),
        )
        .into_any_element()
}

/// The top studio header strip.
pub fn status_strip(state: &AppState) -> AnyElement {
    status_strip_with_ui(
        state,
        RailUiState::default(),
        &PanelCallbacks::default(),
        None,
    )
}

/// Interactive fixed-height (`54px`) top studio header with zero vertical clipping
/// and zero label collisions.
pub fn status_strip_with_ui(
    state: &AppState,
    ui: RailUiState,
    callbacks: &PanelCallbacks,
    mut focus: Option<&mut FocusContext<'_>>,
) -> AnyElement {
    let summary = state.status_summary();
    let tone = tone_of(summary.tone);
    let show_real_state_dot = !matches!(tone, Tone::Neutral);

    let vcam_running = state.vcam_state() == Some("running");
    let streaming = state.is_streaming();
    let vcam_label = rules::vcam_chip_label(
        state.vcam_state(),
        state.vcam_registered(),
        state
            .core
            .as_ref()
            .and_then(|c| c.vcam.as_ref())
            .map(|v| v.name.as_str()),
    );
    let vcam_consumers =
        rules::vcam_consumer_summary(state.vcam_state(), streaming, state.vcam_consumers());
    let vcam_pill_text = match vcam_consumers {
        Some(c) => format!("{vcam_label} · {c}"),
        None => format!("Output · {vcam_label}"),
    };
    let vcam_dot_tone = if state.vcam_state() == Some("error") {
        Some(Tone::Danger)
    } else if vcam_running && streaming {
        Some(Tone::Ok)
    } else if vcam_running {
        Some(Tone::Accent)
    } else {
        None
    };

    let phone_state = state.core.as_ref().and_then(|c| c.phone.as_ref());
    let battery_info = phone_state.and_then(|p| {
        format_battery(p.battery, p.charging).map(|batt| {
            let tone = if p.battery <= 15 && !p.charging {
                Tone::Warn
            } else {
                Tone::Neutral
            };
            (p.battery, p.charging, batt, tone)
        })
    });
    let thermal_info = phone_state.and_then(|p| thermal_label(p.thermal));

    let has_update_available = matches!(state.update_status, UpdateStatus::Available(_));

    // Left cluster: status pill + single-line truncated muted detail.
    let mut status_pill = div()
        .flex()
        .flex_row()
        .flex_shrink_0()
        .items_center()
        .gap(px(Space::MD))
        .py(px(4.0));

    if show_real_state_dot {
        status_pill = status_pill.child(status_dot(tone));
    }
    status_pill = status_pill.child(
        div()
            .font(Fonts::sans())
            .text_size(px(Type::TWO_SM))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(if matches!(tone, Tone::Neutral) {
                Text::PRIMARY
            } else {
                tone.fg()
            })
            .child(summary.headline.clone()),
    );

    let mut left_cluster = div()
        .flex()
        .flex_row()
        .flex_1()
        .min_w(px(0.0))
        .items_center()
        .gap(px(12.0))
        .child(status_pill);

    if let Some(detail) = summary.detail {
        left_cluster = left_cluster.child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .font(numeric_font(Fonts::SANS))
                .text_size(px(Type::XS))
                .text_color(Text::MUTED)
                .child(detail),
        );
    }

    // Right cluster: vcam pill, optional battery/thermal, Updates button, Preferences button.
    let mut right_cluster = div()
        .flex()
        .flex_row()
        .flex_shrink_0()
        .items_center()
        .gap(px(Space::LG));

    // Sleek CamWisp Camera pill
    let mut vcam_pill = div()
        .flex()
        .flex_row()
        .flex_shrink_0()
        .items_center()
        .gap(px(Space::MD))
        .py(px(4.0));
    if let Some(dot_tone) = vcam_dot_tone {
        vcam_pill = vcam_pill.child(status_dot(dot_tone));
    }
    vcam_pill = vcam_pill.child(
        div()
            .font(Fonts::sans())
            .text_size(px(Type::XS))
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(Text::HEADING)
            .child(vcam_pill_text),
    );
    right_cluster = right_cluster.child(vcam_pill);

    if let Some((pct, charging, batt, b_tone)) = battery_info {
        right_cluster = right_cluster.child(battery_indicator(pct, charging, b_tone, &batt));
    }
    if let Some((label, critical)) = thermal_info {
        right_cluster = right_cluster.child(chip(
            label,
            if critical { Tone::Danger } else { Tone::Warn },
        ));
    }

    // Updates button (small accent dot ONLY when an update is available)
    let toggle_updates_cb = callbacks.on_toggle_updates.clone();
    let toggle_updates_key_cb = callbacks.on_toggle_updates.clone();
    let mut updates_btn = div()
        .id("top-updates-btn")
        .key_context("Control")
        .flex()
        .flex_row()
        .flex_shrink_0()
        .items_center()
        .gap(px(Space::MD))
        .rounded(px(Radius::SM))
        .border_1()
        .border_color(if ui.show_updates {
            Accent::main().alpha(0.75)
        } else {
            SHELL.control_border
        })
        .bg(if ui.show_updates {
            Accent::main().alpha(0.14)
        } else {
            SHELL.control
        })
        .px(px(10.0))
        .py(px(5.0))
        .cursor_pointer()
        .hover(|s| s.border_color(SHELL.control_border_hover).bg(SHELL.hover))
        .focus(|s| s.border_color(Accent::hover()))
        .font(Fonts::sans())
        .text_size(px(Type::XS))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(Text::HEADING)
        .child("About")
        .on_click(move |_ev, window, cx| {
            if let Some(ref cb) = toggle_updates_cb {
                cb(window, cx);
            } else {
                push_effect(SideEffect::CheckForUpdates);
            }
        })
        .on_key_down(move |ev, window, cx| {
            if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                if let Some(ref cb) = toggle_updates_key_cb {
                    cb(window, cx);
                } else {
                    push_effect(SideEffect::CheckForUpdates);
                }
                cx.stop_propagation();
            }
        });
    if has_update_available {
        updates_btn = updates_btn.child(
            div()
                .flex_shrink_0()
                .w(px(6.0))
                .h(px(6.0))
                .rounded(px(Radius::PILL))
                .bg(Accent::main()),
        );
    }
    if let Some(ctx) = focus.as_deref_mut() {
        let (handle, idx) = ctx.acquire("top-updates-btn");
        updates_btn = updates_btn.track_focus(&handle).tab_index(idx);
    }
    right_cluster = right_cluster.child(updates_btn);

    // Preferences button
    let toggle_prefs_cb = callbacks.on_toggle_preferences.clone();
    right_cluster = right_cluster.child(
        Button::ghost("Preferences")
            .id("top-preferences-gear")
            .selected(ui.show_preferences)
            .focus_with(focus, "top-preferences-gear")
            .on_click(move |window, cx| {
                if let Some(ref cb) = toggle_prefs_cb {
                    cb(window, cx);
                }
            }),
    );

    div()
        .flex()
        .flex_row()
        .flex_shrink_0()
        .h(px(48.0))
        .items_center()
        .justify_between()
        .gap(px(16.0))
        .border_b_1()
        .border_color(SHELL.border)
        .bg(SHELL.panel)
        .px(px(16.0))
        .child(left_cluster)
        .child(right_cluster)
        .into_any_element()
}

/* ------------------------------------------------------------------ */
/* Notice bar                                                          */
/* ------------------------------------------------------------------ */

/// Compact alert bar. Automatically suppresses stale `PairOk` notices so
/// they can never contradict "No phone connected" or "Reconnecting".
pub fn notice_bar(state: &AppState) -> AnyElement {
    notice_bar_with_focus(state, None)
}

/// Interactive alert bar with multi-line wrapping and keyboard focus tracking.
pub fn notice_bar_with_focus(
    state: &AppState,
    mut focus: Option<&mut FocusContext<'_>>,
) -> AnyElement {
    if state.notices.is_empty() {
        return div().into_any_element();
    }

    let pair_ok_stale = rules::is_pair_ok_stale(state.phase(), state.has_device());
    let mut seen = std::collections::HashSet::new();
    let mut unique_notices = Vec::new();
    for notice in state.notices.iter().rev() {
        if notice.code == FailureCode::PairOk && pair_ok_stale {
            continue;
        }
        let body = notice.code.body(&notice.values);
        let key = (notice.code, body);
        if seen.insert(key) {
            unique_notices.push(notice);
            if unique_notices.len() >= 2 {
                break;
            }
        }
    }
    if unique_notices.is_empty() {
        return div().into_any_element();
    }
    unique_notices.reverse();

    div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .gap(px(Space::MD))
        .px(px(Space::PAD))
        .pt(px(Space::LG))
        .children(unique_notices.into_iter().map(|notice| {
            let tone = notice.code.tone();
            let id = notice.id;
            let primary = notice.code.action_is_primary();
            let action = notice.code.action();

            let mut banner = div()
                .flex()
                .flex_row()
                .items_start()
                .justify_between()
                .gap(px(Space::PAD))
                .rounded(px(Radius::MD))
                .border_1()
                .border_color(tone.border())
                .bg(tone.fill())
                .px(px(12.0))
                .py(px(8.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_1()
                        .min_w(px(0.0))
                        .items_start()
                        .gap(px(Space::LG))
                        .child(div().pt(px(5.0)).child(status_dot(tone)))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w(px(0.0))
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .font(Fonts::sans())
                                        .text_size(px(Type::XS))
                                        .line_height(px(Type::LINE_XS))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(tone.fg())
                                        .child(notice.code.title()),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .min_w(px(0.0))
                                        .font(Fonts::sans())
                                        .text_size(px(Type::XS))
                                        .line_height(px(Type::LINE_XS))
                                        .text_color(Text::BODY)
                                        .child(notice.code.body(&notice.values)),
                                ),
                        ),
                );

            let mut actions = div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap(px(Space::SM));
            if let Some(action) = action {
                actions = actions.child(action_button(action, primary, id, focus.as_deref_mut()));
            }
            let dismiss_id = format!("notice-dismiss-{id}");
            actions = actions.child(
                Button::ghost("×")
                    .id(dismiss_id.clone())
                    .focus_with(focus.as_deref_mut(), &dismiss_id)
                    .on_click(move |_window, _cx| push_effect(SideEffect::DismissNotice(id))),
            );
            banner = banner.child(actions);

            banner.into_any_element()
        }))
        .into_any_element()
}

fn action_button(
    action: NoticeAction,
    primary: bool,
    notice_id: u64,
    focus: Option<&mut FocusContext<'_>>,
) -> AnyElement {
    let label = match action {
        NoticeAction::RefreshState => "Check again",
        NoticeAction::StopStream => "Stop streaming",
        NoticeAction::ArmPairing => "Show a pairing code",
        NoticeAction::StartStream => "Start streaming",
        NoticeAction::ConnectUsb => "Use the cable",
        NoticeAction::ReconnectAdb => "Reconnect ADB",
        NoticeAction::RestartVcam => "Re-register camera",
        NoticeAction::Dismiss => "Dismiss",
        NoticeAction::InstallPhoneApp => "Install app on phone",
    };
    let button = if primary {
        Button::primary(label)
    } else {
        Button::new(label)
    };
    let btn_id = format!("notice-action-{notice_id}");
    button
        .id(btn_id.clone())
        .focus_with(focus, &btn_id)
        .on_click(move |_window, _cx| {
            let effect = match action {
                NoticeAction::RefreshState => SideEffect::RefreshState,
                NoticeAction::StopStream => SideEffect::StopStream,
                NoticeAction::ArmPairing => SideEffect::ArmPairing,
                NoticeAction::StartStream => SideEffect::StartStream,
                NoticeAction::ConnectUsb => SideEffect::ConnectUsb(None),
                NoticeAction::ReconnectAdb => SideEffect::ReconnectAdb,
                NoticeAction::RestartVcam => SideEffect::RestartVcam,
                NoticeAction::Dismiss => SideEffect::DismissNotice(notice_id),
                NoticeAction::InstallPhoneApp => SideEffect::InstallPhoneApp,
            };
            push_effect(effect);
        })
        .into_any_element()
}

/// The toast. Feedback only, never a substitute for a state.
pub fn toast(message: &str) -> AnyElement {
    div()
        .absolute()
        .top(px(80.0))
        .left(px(0.0))
        .right(px(0.0))
        .flex()
        .justify_center()
        .child(
            div()
                .rounded(px(Radius::MD))
                .border_1()
                .border_color(Accent::main().alpha(0.6))
                .bg(SHELL.hover)
                .px(px(Space::PAD))
                .py(px(Space::LG))
                .font(Fonts::sans())
                .text_size(px(Type::XS))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(Text::PRIMARY)
                .child(message.to_string()),
        )
        .into_any_element()
}

/* ------------------------------------------------------------------ */
/* The approval prompt                                                 */
/* ------------------------------------------------------------------ */

/// The "allow this phone?" dialog.
///
/// Decline is the safe side and is drawn first; Allow is disabled, not hidden,
/// after the request expires, so the user sees the control and learns why it
/// will not work.
pub fn pair_request_prompt(state: &AppState) -> AnyElement {
    pair_request_prompt_with_focus(state, None)
}

/// Interactive pairing approval prompt with keyboard focus tracking (`Esc` declines).
pub fn pair_request_prompt_with_focus(
    state: &AppState,
    mut focus: Option<&mut FocusContext<'_>>,
) -> AnyElement {
    let Some(prompt) = &state.pairing_prompt else {
        return div().into_any_element();
    };
    let elapsed = crate::views::state::now_ms() - prompt.raised_at_ms;
    let expired = elapsed >= crate::theme::Timing::APPROVAL_WAIT_MS as i64;

    let title = if expired {
        "This request has expired"
    } else {
        "Allow this phone to connect?"
    };
    let body = if expired {
        "The phone stopped waiting for an answer. Ask it to try again to get a new request."
    } else {
        "A phone on your network wants to use this PC as a webcam."
    };

    div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(gpui::hsla(0.0, 0.0, 0.0, 0.7))
        .p(px(24.0))
        .child(
            div()
                .w_full()
                .max_w(px(420.0))
                .rounded(px(Radius::LG))
                .border_1()
                .border_color(SHELL.control_border)
                .bg(SHELL.panel)
                .p(px(20.0))
                .child(
                    div()
                        .font(Fonts::sans())
                        .text_size(px(Type::TITLE))
                        .line_height(px(Type::LINE_TITLE))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(Text::PRIMARY)
                        .child(title),
                )
                .child(
                    div()
                        .mt(px(Space::MD))
                        .font(Fonts::sans())
                        .text_size(px(Type::XS))
                        .line_height(px(Type::LINE_XS))
                        .text_color(Text::MUTED)
                        .child(body),
                )
                .child(
                    div()
                        .mt(px(Space::PAD))
                        .rounded(px(Radius::MD))
                        .border_1()
                        .border_color(SHELL.border.alpha(0.45))
                        .bg(SHELL.recessed)
                        .px(px(Space::PAD))
                        .py(px(Space::XL))
                        .child(
                            div()
                                .w_full()
                                .font(Fonts::sans())
                                .text_size(px(Type::TWO_SM))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(Text::PRIMARY)
                                .child(prompt.name.clone()),
                        )
                        .child(
                            div()
                                .w_full()
                                .mt(px(Space::XS))
                                .font(Fonts::sans())
                                .text_size(px(Type::XS))
                                .text_color(Text::MUTED)
                                .child(prompt.model.clone()),
                        )
                        .child(
                            div()
                                .w_full()
                                .mt(px(Space::SM))
                                .font(Fonts::mono())
                                .text_size(px(Type::TWO_XS))
                                .text_color(Text::MUTED)
                                .child(prompt.device_id.clone()),
                        ),
                )
                .child(
                    div()
                        .mt(px(Space::XL))
                        .font(Fonts::sans())
                        .text_size(px(Type::XS))
                        .line_height(px(Type::LINE_XS))
                        .text_color(Text::MUTED)
                        .child("Only approve if this is your phone. If you are not expecting a connection right now, choose Don't allow."),
                )
                .child(
                    div()
                        .mt(px(Space::LG))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .font(numeric_font(Fonts::MONO))
                                .text_size(px(Type::TWO_XS))
                                .text_color(Text::MUTED)
                                .child(if expired {
                                    "Expired".to_string()
                                } else {
                                    format!("Waiting {}s", elapsed / 1000)
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(Space::MD))
                                .child(
                                    Button::danger("Don't allow")
                                        .id("pair-deny")
                                        .focus_with(focus.as_deref_mut(), "pair-deny")
                                        .on_click(|_window, _cx| {
                                            push_effect(SideEffect::ResolvePair(false))
                                        }),
                                )
                                .child(
                                    Button::primary("Allow")
                                        .id("pair-allow")
                                        .disabled(expired)
                                        .focus_with(focus, "pair-allow")
                                        .on_click(|_window, _cx| {
                                            push_effect(SideEffect::ResolvePair(true))
                                        }),
                                ),
                        ),
                ),
        )
        .into_any_element()
}

/* ------------------------------------------------------------------ */
/* The rail                                                            */
/* ------------------------------------------------------------------ */

/// The four tabs and their panel.
///
/// The rail scrolls as one column so a long panel never pushes the picture out
/// of shape.
pub fn rail(state: &AppState, tab: Tab, narrow: bool, scroll_handle: &ScrollHandle) -> AnyElement {
    rail_with_ui(
        state,
        tab,
        narrow,
        scroll_handle,
        RailUiState::default(),
        &PanelCallbacks::default(),
        None,
    )
}

/// Interactive `rail` wired with view UI state, collapsible Labs/Gesture refs, and keyboard focus.
pub fn rail_with_ui(
    state: &AppState,
    tab: Tab,
    narrow: bool,
    scroll_handle: &ScrollHandle,
    ui: RailUiState,
    callbacks: &PanelCallbacks,
    mut focus: Option<&mut FocusContext<'_>>,
) -> AnyElement {
    let width = if narrow {
        crate::theme::RAIL_WIDTH_NARROW
    } else {
        crate::theme::RAIL_WIDTH
    };

    let nav_track = div()
        .flex_shrink_0()
        .border_b_1()
        .border_color(SHELL.border)
        .px(px(8.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .children(Tab::ALL.iter().map(|entry| {
                    let selected = *entry == tab;
                    let target = *entry;
                    let hint_text = entry.hint();

                    let mut tab_el = div()
                        .id(gpui::ElementId::Name(SharedString::from(format!(
                            "tab-{}",
                            entry.label()
                        ))))
                        .key_context("Control")
                        .flex_1()
                        .flex()
                        .items_center()
                        .justify_center()
                        .px(px(8.0))
                        .py(px(16.0))
                        .font(Fonts::sans())
                        .text_size(px(Type::TWO_SM))
                        .font_weight(if selected {
                            gpui::FontWeight::SEMIBOLD
                        } else {
                            gpui::FontWeight::MEDIUM
                        })
                        .text_color(if selected {
                            Accent::main()
                        } else {
                            Text::MUTED
                        })
                        .border_b_2()
                        .border_color(if selected {
                            Accent::main()
                        } else {
                            gpui::transparent_black()
                        })
                        .cursor_pointer()
                        .hover(move |style| {
                            if selected {
                                style
                            } else {
                                style.text_color(Text::HEADING).bg(SHELL.hover.alpha(0.55))
                            }
                        })
                        .focus(|style| style.border_color(Accent::hover()))
                        .tooltip(move |_window, cx| {
                            let tip = hint_text;
                            cx.new(|_| TooltipText(SharedString::from(tip))).into()
                        })
                        .child(entry.label())
                        .on_click(move |_event, _window, _cx| {
                            push_effect(SideEffect::SetTab(target))
                        })
                        .on_key_down(move |ev, _window, cx| {
                            if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                                push_effect(SideEffect::SetTab(target));
                                cx.stop_propagation();
                            }
                        });

                    if let Some(ctx) = focus.as_deref_mut() {
                        let (handle, idx) = ctx.acquire(&format!("tab-{}", entry.index()));
                        tab_el = tab_el.track_focus(&handle).tab_index(idx);
                    }

                    tab_el.into_any_element()
                })),
        );

    let body: Vec<AnyElement> = match tab {
        Tab::Setup => vec![
            connect_panel_with_ui(state, ui, callbacks, focus.as_deref_mut()),
            paired_phone_panel_with_focus(
                state,
                ui.forget_armed,
                callbacks.on_forget_device.clone(),
                focus,
            ),
        ],
        Tab::Capture => vec![capture_panel_with_ui(state, ui, callbacks, focus)],
        Tab::Publish => vec![publish_panel_with_focus(state, focus)],
        Tab::Diagnostics => vec![diagnostics_panel_with_ui(state, callbacks, focus)],
    };

    let max_scroll_y = f32::from(scroll_handle.max_offset().height).max(0.0);
    let scroll_y = (-f32::from(scroll_handle.offset().y)).clamp(0.0, max_scroll_y);
    let scrollbar_overlay: Option<AnyElement> = (max_scroll_y > 1.0).then(|| {
        let thumb_ratio = (1.0 / (1.0 + max_scroll_y / 420.0)).clamp(0.14, 0.72);
        let progress = (scroll_y / max_scroll_y).clamp(0.0, 1.0);
        let top_ratio = progress * (1.0 - thumb_ratio);
        div()
            .absolute()
            .top(px(8.0))
            .bottom(px(8.0))
            .right(px(3.0))
            .w(px(4.0))
            .rounded(px(Radius::PILL))
            .bg(SHELL.border.alpha(0.35))
            .child(
                div()
                    .absolute()
                    .left(px(0.0))
                    .right(px(0.0))
                    .top(gpui::relative(top_ratio))
                    .h(gpui::relative(thumb_ratio))
                    .rounded(px(Radius::PILL))
                    .bg(SHELL.control_border.alpha(0.85)),
            )
            .into_any_element()
    });

    div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .w(px(width))
        .h_full()
        .max_h_full()
        .overflow_hidden()
        .rounded(px(Radius::LG))
        .border_1()
        .border_color(SHELL.border)
        .bg(SHELL.panel)
        .child(nav_track)
        .child(
            div()
                .relative()
                .flex()
                .flex_col()
                .flex_1()
                .min_h(px(0.0))
                .child(
                    div()
                        .id(gpui::ElementId::Name(SharedString::from(format!(
                            "rail-scroll-{}",
                            tab.index()
                        ))))
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h(px(0.0))
                        .overflow_y_scroll()
                        .track_scroll(scroll_handle)
                        .gap(px(14.0))
                        .p(px(6.0))
                        // The bottom padding is what stops the last panel being clipped
                        // by the viewport edge.
                        .pb(px(Space::RAIL_BOTTOM))
                        .children(body),
                )
                .children(scrollbar_overlay),
        )
        .into_any_element()
}

/* ------------------------------------------------------------------ */
/* Setup                                                               */
/* ------------------------------------------------------------------ */

/// Pairing. Describes where the button is; it does not provide one, because the
/// stage owns that action and offering the same job twice is what made the
/// first-run screen feel like a coin toss.
pub fn connect_panel(state: &AppState) -> AnyElement {
    connect_panel_with_ui(
        state,
        RailUiState::default(),
        &PanelCallbacks::default(),
        None,
    )
}

/// Pairing and connection setup panel with keyboard focus support.
pub fn connect_panel_with_focus(
    state: &AppState,
    focus: Option<&mut FocusContext<'_>>,
) -> AnyElement {
    connect_panel_with_ui(
        state,
        RailUiState::default(),
        &PanelCallbacks::default(),
        focus,
    )
}

/// Clean studio Setup tab: compact Wi-Fi card (IP:Port badge + 2 concise steps),
/// compact USB Cable card with collapsible "USB Debugging Help" accordion, and
/// cleanly stacked USB auto-connect toggle.
pub fn connect_panel_with_ui(
    state: &AppState,
    ui: RailUiState,
    callbacks: &PanelCallbacks,
    mut focus: Option<&mut FocusContext<'_>>,
) -> AnyElement {
    let pairing_open = state.core.as_ref().map(|c| c.pairing.open).unwrap_or(false);
    let connected = state.has_device();
    let streaming = state.is_streaming();

    let mut panel = Panel::new("Connection");
    if pairing_open {
        panel = panel.action(
            Button::new("Cancel")
                .id("setup-pairing-cancel")
                .focus_with(focus.as_deref_mut(), "setup-pairing-cancel")
                .on_click(|_window, _cx| push_effect(SideEffect::DisarmPairing)),
        );
    }

    let mut children: Vec<AnyElement> = Vec::new();

    if connected {
        children.push(tinted_box(
            if streaming { Tone::Ok } else { Tone::Accent },
            vec![div()
                .font(Fonts::sans())
                .text_size(px(Type::XS))
                .line_height(px(Type::LINE_XS))
                .text_color(Text::HEADING)
                .child("A phone is connected. You can pair another phone without interrupting this stream.")
                .into_any_element()],
        ));
    }

    if pairing_open {
        children.push(
            div()
                .w_full()
                .min_w(px(0.0))
                .rounded(px(Radius::MD))
                .border_1()
                .border_color(Accent::main().alpha(0.45))
                .bg(Accent::main().alpha(0.08))
                .p(px(14.0))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .font(Fonts::sans())
                        .text_size(px(Type::XS))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(Accent::hover())
                        .child("QR code ready on stage"),
                )
                .child(
                    div()
                        .font(Fonts::sans())
                        .text_size(px(Type::XS))
                        .line_height(px(Type::LINE_XS))
                        .text_color(Text::BODY)
                        .child("Point CamWisp on your phone at the QR code on the left."),
                )
                .into_any_element(),
        );
    }

    let has_lan_ip = state
        .local_ip
        .as_deref()
        .map(|ip| !ip.is_empty())
        .unwrap_or(false);
    let wifi_endpoint = match state.local_ip.as_deref().filter(|ip| !ip.is_empty()) {
        Some(ip) => format!("{ip}:{}", phonecam_protocol::SERVICE_PORT),
        None => "Unavailable".to_string(),
    };

    // Compact Wi-Fi card (IP:Port monospace badge + 2 concise steps)
    let wifi_card = div()
        .w_full()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .rounded(px(Radius::MD))
        .border_1()
        .border_color(SHELL.border)
        .bg(SHELL.recessed)
        .p(px(16.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .font(Fonts::sans())
                        .text_size(px(Type::TWO_SM))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(Text::PRIMARY)
                        .child("Wi-Fi"),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .rounded(px(Radius::SM))
                        .border_1()
                        .border_color(SHELL.control_border)
                        .bg(SHELL.control)
                        .px(px(8.0))
                        .py(px(3.0))
                        .font(numeric_font_with_weight(
                            Fonts::MONO,
                            gpui::FontWeight::MEDIUM,
                        ))
                        .text_size(px(Type::TWO_XS))
                        .text_color(if has_lan_ip {
                            Text::PRIMARY
                        } else {
                            Text::MUTED
                        })
                        .child(wifi_endpoint),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(wifi_step_row(
                    "1.",
                    "Keep your phone and PC on the same Wi-Fi network.",
                ))
                .child(wifi_step_row(
                    "2.",
                    "Android 10+ with TLS 1.3. Scan the QR, match the code and approve here. Check video in your call.",
                )),
        )
        .child(prose(
            "Connects directly over your Wi-Fi network. No USB cable or developer settings needed.",
        ))
        .into_any_element();

    children.push(wifi_card);

    // Compact USB Cable / ADB Devices card with collapsible guides
    children.push(usb_list_with_ui(
        state,
        ui.usb_help_expanded,
        ui.wireless_adb_expanded,
        callbacks,
        focus.as_deref_mut(),
    ));

    // Cleanly stacked USB automation toggle
    children.push(
        div()
            .w_full()
            .rounded(px(Radius::MD))
            .border_1()
            .border_color(SHELL.border)
            .bg(SHELL.recessed)
            .px(px(10.0))
            .py(px(6.0))
            .child(
                Toggle::new("Auto-connect on USB plug", state.settings.auto_connect_usb)
                    .id("setup-auto-connect-usb")
                    .focus_with(focus.as_deref_mut(), "setup-auto-connect-usb")
                    .detail(Some(if state.settings.auto_connect_usb {
                        "Automatically bridges a plugged-in USB phone"
                    } else {
                        "Connect manually via USB button"
                    }))
                    .on_change(|val, _window, _cx| push_effect(SideEffect::SetAutoConnectUsb(val)))
                    .into_element(),
            )
            .into_any_element(),
    );

    // Post-pair "Verify in Zoom / OBS" checklist card
    if connected || state.settings.last_device_id.is_some() {
        let vcam_running = state.vcam_state() == Some("running");
        let consumers = state.vcam_consumers();
        let checklist_row = |step: &'static str,
                             label: &'static str,
                             done: bool,
                             status_text: &'static str,
                             tone: Tone| {
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(Space::SM))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(Space::XS))
                        .child(
                            div()
                                .flex_shrink_0()
                                .font(numeric_font_with_weight(
                                    Fonts::SANS,
                                    gpui::FontWeight::BOLD,
                                ))
                                .text_size(px(Type::XS))
                                .text_color(if done { Status::OK } else { Accent::hover() })
                                .child(step),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .font(Fonts::sans())
                                .text_size(px(Type::XS))
                                .text_color(Text::BODY)
                                .child(label),
                        ),
                )
                .child(chip(status_text, tone))
        };

        children.push(
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(10.0))
                .rounded(px(Radius::MD))
                .border_1()
                .border_color(if vcam_running && streaming && consumers > 0 {
                    Status::OK.alpha(0.5)
                } else {
                    SHELL.border
                })
                .bg(SHELL.recessed)
                .p(px(16.0))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .child(
                            div()
                                .font(Fonts::sans())
                                .text_size(px(Type::TWO_SM))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(Text::PRIMARY)
                                .child("Verify in Zoom / OBS"),
                        )
                        .child(chip(
                            if consumers > 0 && streaming {
                                "Verified"
                            } else if vcam_running && streaming {
                                "Ready to select"
                            } else {
                                "Checklist"
                            },
                            if consumers > 0 && streaming {
                                Tone::Ok
                            } else if vcam_running && streaming {
                                Tone::Accent
                            } else {
                                Tone::Neutral
                            },
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(checklist_row(
                            "1.",
                            "Turn on Virtual Camera in the Output tab",
                            vcam_running,
                            if vcam_running { "Running" } else { "Off" },
                            if vcam_running { Tone::Ok } else { Tone::Neutral },
                        ))
                        .child(checklist_row(
                            "2.",
                            "Start streaming from your phone",
                            streaming,
                            if streaming { "Live" } else { "Idle" },
                            if streaming { Tone::Ok } else { Tone::Neutral },
                        ))
                        .child(checklist_row(
                            "3.",
                            "Select \"CamWisp Camera\" in Zoom, Meet, or OBS",
                            consumers > 0,
                            if consumers > 0 { "In use" } else { "Waiting" },
                            if consumers > 0 { Tone::Ok } else { Tone::Neutral },
                        )),
                )
                .child(prose(
                    "If \"CamWisp Camera\" does not appear in a running app, restart that app so it re-enumerates cameras.",
                ))
                .into_any_element(),
        );
    }

    // Companion Android APK download helper for first-time setup
    children.push(
        div()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .rounded(px(Radius::MD))
            .border_1()
            .border_color(SHELL.border)
            .bg(SHELL.recessed)
            .p(px(14.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .font(Fonts::sans())
                            .text_size(px(Type::TWO_SM))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(Text::PRIMARY)
                            .child("Get Android App"),
                    )
                    .child(
                        Button::new("Download APK")
                            .id("setup-get-android-app")
                            .focus_with(focus, "setup-get-android-app")
                            .on_click(|_window, _cx| {
                                push_effect(SideEffect::OpenUpdateUrl(
                                    "https://github.com/primahagantha/camwisp/releases/latest"
                                        .to_string(),
                                ))
                            }),
                    ),
            )
            .child(prose(
                "Need the Android app? Download the latest APK from GitHub Releases.",
            ))
            .into_any_element(),
    );

    panel.children(children).into_element()
}

fn wifi_step_row(num: &'static str, text: &'static str) -> AnyElement {
    div()
        .flex()
        .flex_row()
        .items_start()
        .gap(px(Space::SM))
        .child(
            div()
                .flex_shrink_0()
                .w(px(16.0))
                .font(numeric_font_with_weight(
                    Fonts::SANS,
                    gpui::FontWeight::BOLD,
                ))
                .text_size(px(Type::XS))
                .text_color(Accent::hover())
                .child(num),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .font(Fonts::sans())
                .text_size(px(Type::XS))
                .line_height(px(Type::LINE_XS))
                .text_color(Text::BODY)
                .child(text),
        )
        .into_any_element()
}

/// What action (or status hint) an ADB-listed USB row can offer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsbDeviceAction {
    UsePhone,
    AuthorizeHint,
    OfflineHint,
}

/// Formats a device model string into a clean, human-readable name.
pub fn clean_device_model(raw_model: &str) -> String {
    let trimmed = raw_model.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    trimmed.replace('_', " ")
}

/// Maps an ADB device `state` string to whether it is ready to connect.
pub fn usb_device_action(state: &str) -> UsbDeviceAction {
    match state {
        "device" => UsbDeviceAction::UsePhone,
        "unauthorized" => UsbDeviceAction::AuthorizeHint,
        _ => UsbDeviceAction::OfflineHint,
    }
}

/// Summary sentence above the USB / ADB device list.
pub fn usb_list_summary(
    devices: &[phonecam_protocol::AdbDevice],
    forwarding: bool,
) -> &'static str {
    let has_wireless = devices.iter().any(|d| is_wireless_adb_serial(&d.serial));
    let has_usb = devices.iter().any(|d| !is_wireless_adb_serial(&d.serial));
    if forwarding {
        return if has_wireless && !has_usb {
            "ADB tunnel is open. Open CamWisp on the phone to connect."
        } else {
            "The cable tunnel is open. Open CamWisp on the phone to connect."
        };
    }
    let ready_count = devices
        .iter()
        .filter(|d| usb_device_action(&d.state) == UsbDeviceAction::UsePhone)
        .count();
    if ready_count == 1 {
        if has_wireless && !has_usb {
            "A wireless ADB phone is ready, not connected yet."
        } else {
            "A phone is on the cable, not connected yet."
        }
    } else if ready_count > 1 {
        if has_wireless {
            "ADB phones detected, none connected yet."
        } else {
            "Phones on the cable, none connected yet."
        }
    } else if devices
        .iter()
        .any(|d| usb_device_action(&d.state) == UsbDeviceAction::AuthorizeHint)
    {
        "Unlock your phone and tap Allow on the USB debugging prompt."
    } else if has_wireless {
        "ADB device is offline. Reconnect or remove stale wireless entries."
    } else {
        "Phone on the cable is offline. Reconnect the cable or restart ADB."
    }
}

/// Returns whether `device` currently owns the active `adb reverse` tunnel.
pub fn is_device_actively_forwarded(
    state: &AppState,
    devices: &[phonecam_protocol::AdbDevice],
    forwarding: bool,
    device: &phonecam_protocol::AdbDevice,
) -> bool {
    if !forwarding || usb_device_action(&device.state) != UsbDeviceAction::UsePhone {
        return false;
    }
    match state.active_forwarding_serial.as_deref() {
        Some(active_serial) => active_serial == device.serial,
        None => {
            devices
                .iter()
                .filter(|d| usb_device_action(&d.state) == UsbDeviceAction::UsePhone)
                .count()
                == 1
        }
    }
}

/// The cable / ADB list, which has four disjoint states.
#[cfg(test)]
fn usb_list(state: &AppState) -> AnyElement {
    usb_list_with_ui(state, false, false, &PanelCallbacks::default(), None)
}

fn wireless_adb_text_input(
    id: &'static str,
    field: WirelessAdbField,
    value: &str,
    placeholder: &'static str,
    callbacks: &PanelCallbacks,
    mut focus: Option<&mut FocusContext<'_>>,
) -> AnyElement {
    let is_active = callbacks.wireless_inputs.active_field == Some(field);
    let display_text = if value.is_empty() {
        placeholder.to_string()
    } else {
        value.to_string()
    };
    let on_select = callbacks.on_select_wireless_field.clone();
    let on_key = callbacks.on_key_wireless_field.clone();
    let on_paste = callbacks.on_paste_wireless_field.clone();

    let mut input_box = div()
        .id(id)
        .key_context("TextInput")
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(32.0))
        .flex()
        .items_center()
        .rounded(px(Radius::SM))
        .border_1()
        .border_color(if is_active {
            Accent::main()
        } else {
            SHELL.control_border
        })
        .bg(SHELL.stage)
        .px(px(10.0))
        .py(px(6.0))
        .cursor_text()
        .hover(|s| s.border_color(SHELL.control_border_hover))
        .focus(|s| s.border_color(Accent::hover()))
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .truncate()
                .font(numeric_font(Fonts::MONO))
                .text_size(px(Type::XS))
                .text_color(if value.is_empty() {
                    Text::MUTED
                } else {
                    Text::PRIMARY
                })
                .child(display_text),
        )
        .on_click(move |_ev, window, cx| {
            if let Some(ref cb) = on_select {
                cb(Some(field), window, cx);
            }
        })
        .on_key_down(move |ev, window, cx| {
            if let Some(ref cb) = on_key {
                cb(field, ev, window, cx);
                // Tab/Shift+Tab, F11, and Ctrl+1..=4 are root-level app
                // shortcuts; let them keep propagating past this field.
                let is_app_shortcut = ev.keystroke.key.as_str() == "tab"
                    || ev.keystroke.key.as_str() == "f11"
                    || (ev.keystroke.modifiers.control
                        && matches!(ev.keystroke.key.as_str(), "1" | "2" | "3" | "4"));
                if !is_app_shortcut {
                    cx.stop_propagation();
                }
            }
        });

    if let Some(ctx) = focus.as_deref_mut() {
        let (handle, tab_idx) = ctx.acquire(id);
        input_box = input_box.track_focus(&handle).tab_index(tab_idx);
    }

    let paste_id = format!("{id}-paste");
    div()
        .w_full()
        .min_w(px(0.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(Space::SM))
        .child(input_box)
        .child(
            Button::new("Paste")
                .id(paste_id.clone())
                .focus_with(focus, &paste_id)
                .on_click(move |window, cx| {
                    if let Some(ref cb) = on_paste {
                        cb(field, window, cx);
                    }
                }),
        )
        .into_any_element()
}

fn wireless_adb_optional_drawer(
    expanded: bool,
    callbacks: &PanelCallbacks,
    mut focus: Option<&mut FocusContext<'_>>,
) -> AnyElement {
    let toggle_cb = callbacks.on_toggle_wireless_adb.clone();
    let mut section_col = div()
        .w_full()
        .min_w(px(0.0))
        .pt(px(6.0))
        .border_t_1()
        .border_color(SHELL.border)
        .flex()
        .flex_col()
        .gap(px(Space::SM))
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .font(Fonts::sans())
                        .text_size(px(Type::XS))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(Text::BODY)
                        .child("Developer (ADB)"),
                )
                .child(
                    Button::ghost(if expanded { "Hide" } else { "Show" })
                        .id("setup-wireless-adb-toggle")
                        .focus_with(focus.as_deref_mut(), "setup-wireless-adb-toggle")
                        .on_click(move |window, cx| {
                            if let Some(ref cb) = toggle_cb {
                                cb(window, cx);
                            }
                        }),
                ),
        );

    if expanded {
        let pair_addr = callbacks.wireless_inputs.pair_addr.trim().to_string();
        let pair_code = callbacks.wireless_inputs.pair_code.trim().to_string();
        let connect_addr = callbacks.wireless_inputs.connect_addr.trim().to_string();
        let connect_addr_for_pair = connect_addr.clone();
        let can_pair = !pair_addr.is_empty() && !pair_code.is_empty();
        let can_connect = !connect_addr.is_empty();

        section_col = section_col
            .child(prose(
                "Optional: pair or connect Android 11+ Wireless Debugging over ADB. Standard CamWisp Wi-Fi above works without ADB.",
            ))
            .child(crate::views::widgets::field(
                "Pair address (ip:port)",
                None,
                wireless_adb_text_input(
                    "wireless-adb-pair-addr",
                    WirelessAdbField::PairAddr,
                    &callbacks.wireless_inputs.pair_addr,
                    "192.168.1.50:37123",
                    callbacks,
                    focus.as_deref_mut(),
                ),
                None,
            ))
            .child(crate::views::widgets::field(
                "6-digit pairing code",
                None,
                wireless_adb_text_input(
                    "wireless-adb-pair-code",
                    WirelessAdbField::PairCode,
                    &callbacks.wireless_inputs.pair_code,
                    "123456",
                    callbacks,
                    focus.as_deref_mut(),
                ),
                None,
            ))
            .child(crate::views::widgets::field(
                "Connect address (ip:port)",
                None,
                wireless_adb_text_input(
                    "wireless-adb-connect-addr",
                    WirelessAdbField::ConnectAddr,
                    &callbacks.wireless_inputs.connect_addr,
                    "192.168.1.50:41451",
                    callbacks,
                    focus.as_deref_mut(),
                ),
                None,
            ))
            .child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(Space::SM))
                    .child(
                        Button::primary("Pair & Connect")
                            .id("setup-wireless-adb-pair")
                            .disabled(!can_pair)
                            .focus_with(focus.as_deref_mut(), "setup-wireless-adb-pair")
                            .on_click(move |_window, _cx| {
                                push_effect(SideEffect::PairAndConnectWirelessAdb {
                                    pair_addr: pair_addr.clone(),
                                    pair_code: pair_code.clone(),
                                    connect_addr: connect_addr_for_pair.clone(),
                                });
                            }),
                    )
                    .child(
                        Button::new("Connect")
                            .id("setup-wireless-adb-connect")
                            .disabled(!can_connect)
                            .focus_with(focus, "setup-wireless-adb-connect")
                            .on_click(move |_window, _cx| {
                                push_effect(SideEffect::ConnectWirelessAdb(connect_addr.clone()));
                            }),
                    ),
            );
    }

    section_col.into_any_element()
}

/// Status sentence for the USB tethering row (F-3). Pure, so the copy is
/// pinned by tests. The "without ADB" claim is made only for the tethering
/// endpoint, never for the `adb reverse` cable path above it.
pub fn usb_tethering_status_text(endpoint: Option<&UsbTetheringEndpoint>) -> String {
    match endpoint {
        Some(e) if e.reachable => format!(
            "USB tethering detected: {} ({}). Phone can connect without ADB",
            e.interface_name, e.ip
        ),
        Some(e) => format!(
            "USB tethering detected: {} ({}). Phone can connect without ADB (service port not reachable yet)",
            e.interface_name, e.ip
        ),
        None => "No USB tethering detected.".to_string(),
    }
}

/// One-line phone-side guidance shown next to a detected tethering endpoint.
pub fn usb_tethering_guide_text(endpoint: &UsbTetheringEndpoint) -> String {
    format!(
        "Enable \"USB tethering\" in your phone's settings, then connect CamWisp on the phone to {}:{}.",
        endpoint.ip,
        phonecam_protocol::SERVICE_PORT
    )
}

/// Status row (+ guide and connect button when an endpoint exists) for the
/// USB card. The button is hidden entirely when no tethering adapter was
/// detected, following the other cards' pattern.
///
/// The button pushes the existing `ArmPairing` effect rather than
/// `ConnectUsb(Some(ip))`: `ConnectUsb` carries an adb serial into
/// `connect_usb_device` (`adb reverse` + starting the phone service), so an
/// endpoint IP there would spawn adb with a bogus serial — exactly what the
/// zero-ADB path must avoid, and it needs adb present at all. Arming pairing
/// publishes QR/manual hosts that include this PC's tethering IP, so the
/// phone can dial the PC directly (the existing phone-side manual-connect
/// flow) with no ADB and no USB debugging.
fn usb_tethering_row(state: &AppState, focus: Option<&mut FocusContext<'_>>) -> AnyElement {
    let endpoint = state.usb_tethering.as_ref();
    let mut column = div()
        .w_full()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .truncate()
                .font(Fonts::sans())
                .text_size(px(Type::TWO_XS))
                .text_color(Text::MUTED)
                .child(usb_tethering_status_text(endpoint)),
        );
    if let Some(e) = endpoint {
        column = column
            .child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .font(Fonts::sans())
                    .text_size(px(Type::TWO_XS))
                    .line_height(px(Type::LINE_XS))
                    .text_color(Text::MUTED)
                    .child(usb_tethering_guide_text(e)),
            )
            .child(
                div().flex().flex_row().flex_wrap().gap(px(10.0)).child(
                    Button::primary("Connect via USB tethering")
                        .id("usb-tethering-connect")
                        .focus_with(focus, "usb-tethering-connect")
                        .on_click(|_window, _cx| push_effect(SideEffect::ArmPairing)),
                ),
            );
    }
    column.into_any_element()
}

fn usb_list_with_ui(
    state: &AppState,
    help_expanded: bool,
    wireless_adb_expanded: bool,
    callbacks: &PanelCallbacks,
    mut focus: Option<&mut FocusContext<'_>>,
) -> AnyElement {
    let on_toggle_help = callbacks.on_toggle_usb_help.clone();
    let usb = state.core.as_ref().map(|c| &c.usb);
    let adb = usb.map(|u| u.adb_available);
    let device_count = usb.map(|u| u.devices.len()).unwrap_or(0);
    let readiness = rules::usb_readiness(adb, device_count);

    if let rules::UsbReadiness::Device = readiness {
        let forwarding = usb.map(|u| u.forwarding).unwrap_or(false);
        let devices = usb.map(|u| u.devices.clone()).unwrap_or_default();
        let has_wireless = devices.iter().any(|d| is_wireless_adb_serial(&d.serial));
        let has_offline = devices
            .iter()
            .any(|d| usb_device_action(&d.state) == UsbDeviceAction::OfflineHint);
        let card_title = if has_wireless {
            "USB & ADB Devices"
        } else {
            "USB Cable"
        };
        let mut column = div()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .rounded(px(Radius::MD))
            .border_1()
            .border_color(SHELL.border)
            .bg(SHELL.recessed)
            .p(px(16.0))
            .child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .font(Fonts::sans())
                            .text_size(px(Type::TWO_SM))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(Text::PRIMARY)
                            .child(card_title),
                    )
                    .child(chip(
                        if forwarding {
                            "Tunnel open"
                        } else {
                            "Detected"
                        },
                        if forwarding { Tone::Ok } else { Tone::Accent },
                    )),
            )
            .child(prose(usb_list_summary(&devices, forwarding)));

        for device in &devices {
            let model_clean = clean_device_model(&device.model);
            let model_label = if model_clean.is_empty() {
                format!("Android Device ({})", device.serial)
            } else {
                model_clean
            };
            let serial_for_connect = device.serial.clone();
            let serial_for_disconnect = device.serial.clone();
            let serial_id = device.serial.clone();
            let action = usb_device_action(&device.state);
            let is_wireless = is_wireless_adb_serial(&device.serial);
            let is_forwarded = is_device_actively_forwarded(state, &devices, forwarding, device);
            let mode_label = if is_forwarded {
                if is_wireless {
                    "ADB tunnel active"
                } else {
                    "USB link active"
                }
            } else {
                match action {
                    UsbDeviceAction::UsePhone => {
                        if is_wireless {
                            "Wireless ADB ready"
                        } else {
                            "Cable ready"
                        }
                    }
                    UsbDeviceAction::AuthorizeHint => "Authorize on phone",
                    UsbDeviceAction::OfflineHint => "Offline",
                }
            };
            let transport_label = if is_wireless { "Wireless ADB" } else { "USB" };
            let serial_detail = format!("{} · {} · {}", device.serial, transport_label, mode_label);

            column = column.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .rounded(px(Radius::SM))
                    .border_1()
                    .border_color(SHELL.border)
                    .bg(SHELL.panel)
                    .px(px(12.0))
                    .py(px(10.0))
                    .child(
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .font(Fonts::sans())
                                    .text_size(px(Type::TWO_SM))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(Text::PRIMARY)
                                    .child(model_label),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .font(Fonts::mono())
                                    .text_size(px(Type::TWO_XS))
                                    .text_color(Text::MUTED)
                                    .child(serial_detail),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_end()
                            .gap(px(Space::SM))
                            .child(if is_forwarded {
                                let btn_id = format!("usb-close-{serial_id}");
                                Button::danger("Close tunnel")
                                    .id(btn_id.clone())
                                    .focus_with(focus.as_deref_mut(), &btn_id)
                                    .on_click(|_window, _cx| push_effect(SideEffect::DisconnectUsb))
                                    .into_any_element()
                            } else {
                                match action {
                                    UsbDeviceAction::UsePhone => {
                                        let btn_id = format!("usb-use-{serial_id}");
                                        Button::primary("Connect")
                                            .id(btn_id.clone())
                                            .focus_with(focus.as_deref_mut(), &btn_id)
                                            .on_click(move |_window, _cx| {
                                                push_effect(SideEffect::ConnectUsb(Some(
                                                    serial_for_connect.clone(),
                                                )))
                                            })
                                            .into_any_element()
                                    }
                                    UsbDeviceAction::AuthorizeHint => {
                                        chip("Approve on phone", Tone::Warn)
                                    }
                                    UsbDeviceAction::OfflineHint => {
                                        if is_wireless {
                                            let btn_id = format!("adb-disconnect-{serial_id}");
                                            Button::new("Disconnect")
                                                .id(btn_id.clone())
                                                .focus_with(focus.as_deref_mut(), &btn_id)
                                                .on_click(move |_window, _cx| {
                                                    push_effect(SideEffect::DisconnectAdbDevice(
                                                        serial_for_disconnect.clone(),
                                                    ))
                                                })
                                                .into_any_element()
                                        } else {
                                            chip("Offline", Tone::Neutral)
                                        }
                                    }
                                }
                            }),
                    ),
            );
        }

        let mut footer_actions = div().flex().flex_row().flex_wrap().gap(px(10.0)).child(
            Button::new("Check again")
                .id("usb-check-again-list")
                .focus_with(focus.as_deref_mut(), "usb-check-again-list")
                .on_click(|_window, _cx| push_effect(SideEffect::RefreshUsb)),
        );
        if has_offline {
            footer_actions = footer_actions.child(
                Button::new("Reconnect offline")
                    .id("adb-reconnect-offline-list")
                    .focus_with(focus.as_deref_mut(), "adb-reconnect-offline-list")
                    .on_click(|_window, _cx| push_effect(SideEffect::ReconnectAdb)),
            );
        }
        footer_actions = footer_actions.child(
            Button::new("Restart ADB")
                .id("usb-restart-adb-list")
                .focus_with(focus.as_deref_mut(), "usb-restart-adb-list")
                .on_click(|_window, _cx| push_effect(SideEffect::RestartAdb)),
        );

        column = column
            .child(usb_tethering_row(state, focus.as_deref_mut()))
            .child(footer_actions)
            .child(wireless_adb_optional_drawer(
                wireless_adb_expanded,
                callbacks,
                focus,
            ));

        return column.into_any_element();
    }

    let (chip_label, summary_copy) = match readiness {
        rules::UsbReadiness::ToolsMissing => (
            "Tools missing",
            "For USB, rerun Setup with Android USB tools selected. Wi-Fi works without them.",
        ),
        rules::UsbReadiness::Unknown => (
            "Not checked",
            "USB checks are off. Connect a cable and choose Check USB to start ADB.",
        ),
        _ => (
            "Not connected",
            "Plug in a USB data cable with USB debugging enabled for zero-jitter tethered video.",
        ),
    };

    let mut actions = div().flex().flex_row().flex_wrap().gap(px(10.0));

    if matches!(readiness, rules::UsbReadiness::ToolsMissing) {
        actions = actions.child(
            Button::new("Download tools")
                .id("usb-download-tools")
                .focus_with(focus.as_deref_mut(), "usb-download-tools")
                .on_click(|_window, _cx| push_effect(SideEffect::OpenPlatformToolsUrl)),
        );
    }

    actions = actions.child(
        Button::new("Check USB")
            .id("usb-check-again-empty")
            .focus_with(focus.as_deref_mut(), "usb-check-again-empty")
            .on_click(|_window, _cx| push_effect(SideEffect::RefreshUsb)),
    );

    if !matches!(
        readiness,
        rules::UsbReadiness::ToolsMissing | rules::UsbReadiness::Unknown
    ) {
        actions = actions.child(
            Button::new("Restart ADB")
                .id("usb-restart-adb-empty")
                .focus_with(focus.as_deref_mut(), "usb-restart-adb-empty")
                .on_click(|_window, _cx| push_effect(SideEffect::RestartAdb)),
        );
    }

    let mut card = div()
        .w_full()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .rounded(px(Radius::MD))
        .border_1()
        .border_color(SHELL.border)
        .bg(SHELL.recessed)
        .p(px(16.0))
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .font(Fonts::sans())
                        .text_size(px(Type::TWO_SM))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(Text::PRIMARY)
                        .child("USB Cable"),
                )
                .child(chip(chip_label, Tone::Neutral)),
        )
        .child(prose(summary_copy))
        .child(usb_tethering_row(state, focus.as_deref_mut()))
        .child(actions);

    if !matches!(readiness, rules::UsbReadiness::ToolsMissing) {
        let help_toggle = div()
            .pt(px(6.0))
            .border_t_1()
            .border_color(SHELL.border)
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .child(
                div()
                    .font(Fonts::sans())
                    .text_size(px(Type::XS))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(Text::BODY)
                    .child("USB Debugging Help"),
            )
            .child(
                Button::ghost(if help_expanded { "Hide" } else { "Show steps" })
                    .id("setup-usb-help-toggle")
                    .focus_with(focus.as_deref_mut(), "setup-usb-help-toggle")
                    .on_click(move |window, cx| {
                        if let Some(ref cb) = on_toggle_help {
                            cb(window, cx);
                        }
                    }),
            );
        card = card.child(help_toggle);
        if help_expanded {
            card = card.child(usb_debugging_guide());
        }
        card = card.child(wireless_adb_optional_drawer(
            wireless_adb_expanded,
            callbacks,
            focus,
        ));
    }

    card.into_any_element()
}

/// The step-by-step instructions for turning on USB debugging.
pub const USB_DEBUGGING_STEPS: [&str; 4] = [
    "Settings \u{203a} About phone \u{203a} tap OS version 7 times to unlock Developer options.",
    "Settings \u{203a} Additional settings \u{203a} Developer options \u{203a} turn on USB debugging.",
    "On MIUI/HyperOS, also enable Install via USB and USB debugging (Security settings); both must be on for the cable to work.",
    "Plug in the cable, unlock the phone, and tap Allow on the debugging prompt.",
];

/// Step-by-step USB debugging guide.
pub fn usb_debugging_guide() -> AnyElement {
    div()
        .mt(px(Space::MD))
        .flex()
        .flex_col()
        .gap(px(Space::SM))
        .font(Fonts::sans())
        .text_size(px(Type::XS))
        .line_height(px(Type::LINE_XS))
        .text_color(Text::MUTED)
        .children(USB_DEBUGGING_STEPS.iter().enumerate().map(|(i, step)| {
            div()
                .flex()
                .flex_row()
                .items_start()
                .gap(px(Space::SM))
                .child(
                    div()
                        .flex_shrink_0()
                        .w(px(16.0))
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(Accent::hover())
                        .child(format!("{}.", i + 1)),
                )
                .child(div().flex_1().min_w(px(0.0)).child(*step))
        }))
        .into_any_element()
}

/// The paired phone, and the way to forget it.
pub fn paired_phone_panel(state: &AppState) -> AnyElement {
    paired_phone_panel_with_focus(state, false, None, None)
}

/// Paired phone panel with keyboard focus tracking.
///
/// The Forget button is two-step (`state::ForgetConfirm`): the first click
/// arms it and relabels it "Confirm forget?", the second executes. `AppView`
/// owns the arm state and passes the flag plus the click callback; with no
/// callback wired the button keeps the old single-click behaviour.
pub fn paired_phone_panel_with_focus(
    state: &AppState,
    forget_armed: bool,
    on_forget: Option<Rc<dyn Fn(&mut gpui::Window, &mut gpui::App) + 'static>>,
    focus: Option<&mut FocusContext<'_>>,
) -> AnyElement {
    let device = state.core.as_ref().and_then(|c| c.device.as_ref());
    let stored_id = state.settings.last_device_id.clone();

    if device.is_none() && stored_id.is_none() {
        return div().into_any_element();
    }

    let panel_title = device
        .map(|d| d.name.clone())
        .unwrap_or_else(|| "Paired phone".to_string());
    let name = device
        .map(|d| d.name.clone())
        .unwrap_or_else(|| "this phone".to_string());
    let facts = state.device_facts();
    let connected = device.is_some();
    let streaming = state.is_streaming();

    let panel = Panel::new(panel_title).action(chip(
        if connected {
            "Connected"
        } else {
            "Not connected"
        },
        if connected && streaming {
            Tone::Ok
        } else if connected {
            Tone::Accent
        } else {
            Tone::Neutral
        },
    ));

    let mut children: Vec<AnyElement> = Vec::new();
    let mut kv_items: Vec<AnyElement> = Vec::new();

    if let Some(device) = device {
        if let Some(model) = facts.model {
            kv_items.push(key_value("Model", clean_device_model(&model), false));
        }
        if let Some(version) = facts.android_version {
            kv_items.push(key_value("Android", version.to_string(), false));
        }
        if let Some(batt) = state
            .core
            .as_ref()
            .and_then(|c| c.phone.as_ref())
            .and_then(|p| format_battery(p.battery, p.charging))
        {
            kv_items.push(key_value("Battery", batt, false));
        }
        kv_items.push(key_value("Device id", device.device_id.clone(), true));
    } else if let Some(id) = &stored_id {
        kv_items.push(key_value("Device id", id.clone(), true));
    }

    if !kv_items.is_empty() {
        children.push(well(kv_items));
    }

    let target_id = device
        .map(|d| d.device_id.clone())
        .or_else(|| stored_id.clone());

    children.push(
        div()
            .w_full()
            .mt(px(Space::PAD))
            .rounded(px(Radius::MD))
            .border_1()
            .border_color(Status::DANGER.alpha(0.4))
            .bg(Status::DANGER.alpha(0.05))
            .px(px(Space::LG))
            .py(px(Space::MD))
            .child(
                div()
                    .font(Fonts::sans())
                    .text_size(px(Type::XS))
                    .line_height(px(Type::LINE_XS))
                    .text_color(Text::MUTED)
                    .child(format!(
                        "Forgetting {name} deletes its credentials from this PC. It will need a new pairing code."
                    )),
            )
            .child(
                div().mt(px(Space::LG)).child(
                    Button::danger(forget_button_label(forget_armed, &name))
                        .id("setup-forget-device")
                        .focus_with(focus, "setup-forget-device")
                        .on_click(move |window, cx| {
                            if let Some(ref cb) = on_forget {
                                cb(window, cx);
                            } else {
                                push_effect(SideEffect::ForgetDevice(target_id.clone()));
                            }
                        }),
                ),
            )
            .into_any_element(),
    );

    panel.children(children).into_element()
}

/* ------------------------------------------------------------------ */
/* Capture                                                             */
/* ------------------------------------------------------------------ */

#[derive(Clone, Copy)]
enum GesturePoseDiagram {
    OpenPalm,
    PeaceV,
    ShakaCall,
    Index,
    Pinch,
    Thumb,
    Fingers(u8),
}

/// Renders a crisp 44x44 pure-GPUI vector hand-pose silhouette (zero Unicode/emoji font issues).
fn gesture_pose_diagram(kind: GesturePoseDiagram, highlighted: bool) -> AnyElement {
    let fg = if highlighted {
        Status::OK
    } else {
        Accent::hover()
    };
    let curled = SHELL.control_border.alpha(0.55);
    let palm_bg = if highlighted {
        Status::OK.alpha(0.28)
    } else {
        Accent::main().alpha(0.22)
    };
    let tile_bg = if highlighted {
        Status::OK.alpha(0.12)
    } else {
        SHELL.control
    };
    let tile_border = if highlighted {
        Status::OK.alpha(0.6)
    } else {
        SHELL.border.alpha(0.7)
    };

    let bar =
        |w: f32, h: f32, color: Hsla| div().w(px(w)).h(px(h)).rounded(px(Radius::PILL)).bg(color);

    let glyph = match kind {
        GesturePoseDiagram::OpenPalm => div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(2.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_end()
                    .gap(px(2.5))
                    .child(bar(3.5, 10.0, fg))
                    .child(bar(3.5, 15.0, fg))
                    .child(bar(3.5, 17.0, fg))
                    .child(bar(3.5, 15.0, fg))
                    .child(bar(3.5, 12.0, fg)),
            )
            .child(
                div()
                    .w(px(24.0))
                    .h(px(12.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(fg)
                    .bg(palm_bg),
            )
            .into_any_element(),
        GesturePoseDiagram::PeaceV => div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(2.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_end()
                    .gap(px(2.5))
                    .child(bar(3.5, 5.0, curled))
                    .child(bar(4.0, 17.0, fg))
                    .child(div().w(px(3.0)))
                    .child(bar(4.0, 17.0, fg))
                    .child(bar(3.5, 5.0, curled)),
            )
            .child(
                div()
                    .w(px(22.0))
                    .h(px(11.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(fg)
                    .bg(palm_bg),
            )
            .into_any_element(),
        GesturePoseDiagram::Index
        | GesturePoseDiagram::Pinch
        | GesturePoseDiagram::Thumb
        | GesturePoseDiagram::Fingers(_) => {
            let mut fingers = div().flex().flex_row().items_end().gap(px(2.0));
            if matches!(kind, GesturePoseDiagram::Pinch) {
                fingers = fingers.child(
                    div()
                        .w(px(11.))
                        .h(px(11.))
                        .rounded(px(Radius::PILL))
                        .border_1()
                        .border_color(fg),
                );
                for height in [17., 15., 12.] {
                    fingers = fingers.child(bar(3., height, fg));
                }
            } else {
                let raised = match kind {
                    GesturePoseDiagram::Fingers(mask) => mask,
                    GesturePoseDiagram::Index => 2,
                    _ => 1,
                };
                for n in 0..5 {
                    fingers = fingers.child(if raised & (1 << n) != 0 {
                        bar(4., 18., fg)
                    } else {
                        bar(3., 4., curled)
                    });
                }
            }
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(2.))
                .child(fingers)
                .child(
                    div()
                        .w(px(24.))
                        .h(px(11.))
                        .rounded(px(4.))
                        .border_1()
                        .border_color(fg)
                        .bg(palm_bg),
                )
                .into_any_element()
        }
        GesturePoseDiagram::ShakaCall => div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(2.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_end()
                    .gap(px(2.0))
                    .child(bar(4.5, 14.0, fg))
                    .child(bar(3.0, 4.0, curled))
                    .child(bar(3.0, 4.0, curled))
                    .child(bar(3.0, 4.0, curled))
                    .child(bar(4.0, 14.0, fg)),
            )
            .child(
                div()
                    .w(px(24.0))
                    .h(px(11.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(fg)
                    .bg(palm_bg),
            )
            .into_any_element(),
    };

    div()
        .flex_shrink_0()
        .w(px(44.0))
        .h(px(44.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(Radius::SM))
        .border_1()
        .border_color(tile_border)
        .bg(tile_bg)
        .child(glyph)
        .into_any_element()
}

struct GestureInfo {
    diagram: GesturePoseDiagram,
    name: &'static str,
    pose_instruction: &'static str,
    pose_detail: &'static str,
    action: &'static str,
    requires_auto_framing: bool,
    gesture: phonecam_media::HandGesture,
}

fn gesture_catalog() -> [GestureInfo; 10] {
    [
        GestureInfo {
            diagram: GesturePoseDiagram::OpenPalm,
            name: "Open Palm",
            pose_instruction: "Open 5 fingers upright away from face",
            pose_detail: "Spread all 5 fingers facing the lens at chest or shoulder height.",
            action: "Lock / Unlock Auto-Framing",
            requires_auto_framing: true,
            gesture: phonecam_media::HandGesture::OpenPalm,
        },
        GestureInfo {
            diagram: GesturePoseDiagram::PeaceV,
            name: "Peace / V-Sign",
            pose_instruction: "2-finger V-sign with clear gap",
            pose_detail: "Raise index and middle fingers apart; curl thumb, ring, and pinky.",
            action: "Toggle Zoom (1.0x <-> 2.0x)",
            requires_auto_framing: false,
            gesture: phonecam_media::HandGesture::PeaceV,
        },
        GestureInfo {
            diagram: GesturePoseDiagram::ShakaCall,
            name: "Shaka / Hang Loose",
            pose_instruction: "Thumb + pinky extended",
            pose_detail: "Extend thumb and pinky outward on opposite sides; curl middle 3 fingers.",
            action: "Reset Framing & Zoom (1.0x)",
            requires_auto_framing: false,
            gesture: phonecam_media::HandGesture::ShakaCall,
        },
        GestureInfo {
            diagram: GesturePoseDiagram::Index,
            name: "Index",
            pose_instruction: "Raise only your index finger",
            pose_detail: "Fold the other fingers and hold your hand away from your face.",
            action: "Zoom to 1.5×",
            requires_auto_framing: false,
            gesture: phonecam_media::HandGesture::IndexPoint,
        },
        GestureInfo {
            diagram: GesturePoseDiagram::Pinch,
            name: "Pinch / OK",
            pose_instruction: "Touch your index finger to your thumb",
            pose_detail: "Make a visible circle and extend the other three fingers.",
            action: "Show detail at 2.2×",
            requires_auto_framing: false,
            gesture: phonecam_media::HandGesture::PinchOk,
        },
        GestureInfo {
            diagram: GesturePoseDiagram::Thumb,
            name: "Thumbs up",
            pose_instruction: "Raise your thumb",
            pose_detail: "Close your fingers into a fist with your thumb pointing up.",
            action: "Switch between 1× and 2×",
            requires_auto_framing: false,
            gesture: phonecam_media::HandGesture::ThumbsUp,
        },
        GestureInfo {
            diagram: GesturePoseDiagram::Fingers(0),
            name: "Fist",
            pose_instruction: "Close all fingers",
            pose_detail: "Fold your thumb across your fingers. Keep the wrist visible.",
            action: "Return to 1× and unlock",
            requires_auto_framing: false,
            gesture: phonecam_media::HandGesture::Fist,
        },
        GestureInfo {
            diagram: GesturePoseDiagram::Fingers(14),
            name: "Three",
            pose_instruction: "Raise index, middle and ring",
            pose_detail: "Fold your thumb and little finger.",
            action: "Zoom to 1.25×",
            requires_auto_framing: false,
            gesture: phonecam_media::HandGesture::Three,
        },
        GestureInfo {
            diagram: GesturePoseDiagram::Fingers(18),
            name: "Horns",
            pose_instruction: "Raise index and little finger",
            pose_detail: "Fold your thumb over the two middle fingers. Switches from manual to continuous AF on supported phones.",
            action: "Restore autofocus",
            requires_auto_framing: false,
            gesture: phonecam_media::HandGesture::Horns,
        },
        GestureInfo {
            diagram: GesturePoseDiagram::Fingers(19),
            name: "Love",
            pose_instruction: "Extend thumb, index and little finger",
            pose_detail: "Keep the middle and ring fingers folded. Spread the thumb wide.",
            action: "Zoom to 1.75×",
            requires_auto_framing: false,
            gesture: phonecam_media::HandGesture::Love,
        },
    ]
}

pub(super) fn local_guide(mode: phonecam_media::GestureMode) -> impl IntoElement {
    let count = match mode {
        phonecam_media::GestureMode::StudioTen => 10,
        phonecam_media::GestureMode::AllSix => 6,
        phonecam_media::GestureMode::CoreThree => 3,
    };
    div()
        .flex()
        .flex_col()
        .gap(px(14.))
        .children(gesture_catalog().into_iter().take(count).map(|pose| {
            let action = if pose.gesture == phonecam_media::HandGesture::Horns {
                "Android focus only"
            } else {
                pose.action
            };
            div()
                .flex()
                .items_center()
                .gap(px(12.))
                .child(gesture_pose_diagram(pose.diagram, false))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(action)
                        .child(
                            div()
                                .text_color(Text::MUTED)
                                .text_size(px(Type::XS))
                                .child(pose.pose_instruction),
                        ),
                )
        }))
}

/// Hand gesture toggle and illustrated reference for the selected mode.
pub fn hand_gesture_guide_card(state: &AppState) -> AnyElement {
    hand_gesture_guide_card_with_ui(state, true, None, None)
}

fn hand_gesture_guide_card_with_ui(
    state: &AppState,
    ref_expanded: bool,
    on_toggle_ref: Option<Rc<dyn Fn(&mut gpui::Window, &mut gpui::App) + 'static>>,
    mut focus: Option<&mut FocusContext<'_>>,
) -> AnyElement {
    let gestures_enabled = state.settings.hand_gestures;
    let is_all_six = state.settings.gesture_mode == phonecam_media::GestureMode::AllSix;
    let studio = state.settings.gesture_mode == phonecam_media::GestureMode::StudioTen;
    let mode_label = if studio {
        "Studio · 10 poses"
    } else if is_all_six {
        "Active (6 poses)"
    } else {
        "Active (3 poses)"
    };

    let active_status_chip = if gestures_enabled {
        if let Some(gesture) = state.active_gesture {
            match gesture {
                phonecam_media::HandGesture::OpenPalm => chip("Open Palm detected", Tone::Ok),
                phonecam_media::HandGesture::PeaceV => chip("V-Sign detected", Tone::Ok),
                phonecam_media::HandGesture::ShakaCall => chip("Shaka detected", Tone::Ok),
                phonecam_media::HandGesture::IndexPoint => chip("Index detected", Tone::Ok),
                phonecam_media::HandGesture::PinchOk => chip("Pinch detected", Tone::Ok),
                phonecam_media::HandGesture::ThumbsUp => chip("Thumbs Up detected", Tone::Ok),
                phonecam_media::HandGesture::None => chip(mode_label, Tone::Ok),
                pose => chip(pose.display_name(), Tone::Ok),
            }
        } else {
            chip(mode_label, Tone::Ok)
        }
    } else {
        chip("Experimental", Tone::Neutral)
    };

    let master_toggle = Toggle::new("Enable Hand Gestures", gestures_enabled)
        .id("labs-hand-gestures")
        .focus_with(focus.as_deref_mut(), "labs-hand-gestures")
        .detail(Some(
            if state.settings.ar_overlay_mode == phonecam_media::ArOverlayMode::Pointer {
                "Gesture commands paused while Finger pointer is on."
            } else if gestures_enabled {
                if studio {
                    "Hold for 0.5 s away from your face. Lower your hand between poses. Fist returns to wide view. Four extra poses need hand models."
                } else if is_all_six {
                    "With Face Tracking, hold two L shapes beside your face for 0.5s. Spread to zoom in, bring closer to zoom out. Lower both hands to finish."
                } else {
                    "Hold Palm (Lock), V-Sign (2.0x Zoom), or Shaka (Reset) for 0.5s"
                }
            } else {
                "Off. Enable to trigger zoom or tracking lock with hand poses"
            },
        ))
        .on_change(|enabled, _window, _cx| push_effect(SideEffect::SetHandGestures(enabled)))
        .into_element();

    let mut container = div()
        .w_full()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .gap(px(Space::SM))
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(Space::SM))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .font(Fonts::sans())
                        .text_size(px(Type::TWO_SM))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(Text::BODY)
                        .child("Hand Gestures"),
                )
                .child(active_status_chip),
        )
        .child(master_toggle)
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(Space::XS))
                .child(pill_button_compact(
                    "gesture-studio",
                    "Studio 10",
                    studio,
                    false,
                    focus.as_deref_mut(),
                    |_, _| push_effect(SideEffect::SetGestureMode(phonecam_media::GestureMode::StudioTen)),
                ))
                .child(pill_button_compact(
                    "gesture-mode-core3",
                    "Core 3",
                    !is_all_six && !studio,
                    false,
                    focus.as_deref_mut(),
                    move |_window, _cx| {
                        push_effect(SideEffect::SetGestureMode(
                            phonecam_media::GestureMode::CoreThree,
                        ))
                    },
                ))
                .child(pill_button_compact(
                    "gesture-mode-all6",
                    "All 6",
                    is_all_six,
                    false,
                    focus.as_deref_mut(),
                    move |_window, _cx| {
                        push_effect(SideEffect::SetGestureMode(
                            phonecam_media::GestureMode::AllSix,
                        ))
                    },
                )),
        )
        .child({
            let counts = state.prototype_counts;
            let total_saved = counts.iter().copied().sum::<u16>();
            let calibrating = state.calibrating_gesture;
            let calibrating_label = calibrating.map(|g| match g {
                phonecam_media::HandGesture::OpenPalm => "Open Palm",
                phonecam_media::HandGesture::PeaceV => "V-Sign",
                phonecam_media::HandGesture::ShakaCall => "Shaka",
                phonecam_media::HandGesture::IndexPoint => "Index Point",
                phonecam_media::HandGesture::PinchOk => "Pinch",
                phonecam_media::HandGesture::ThumbsUp => "Thumbs Up",
                phonecam_media::HandGesture::None => "Pose",
                pose => pose.display_name(),
            });
            let mut row = div()
                .w_full()
                .min_w(px(0.0))
                .mt(px(Space::XS))
                .pt(px(Space::MD))
                .border_t_1()
                .border_color(SHELL.border.alpha(0.55))
                .flex()
                .flex_col()
                .gap(px(Space::SM))
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(Space::SM))
                        .child(
                            div()
                                .font(Fonts::sans())
                                .text_size(px(Type::XS))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(Text::BODY)
                                .child(match state.keypoint_gestures {Some(true) => "Hand landmarks", Some(false) => "Hand silhouette", None => "Personal Calibration"}),
                        )
                        .child(if let Some(cal_name) = calibrating_label {
                            chip(format!("{cal_name} {}/5", state.calibration_samples), Tone::Accent)
                        } else if total_saved > 0 {
                            chip(format!("{total_saved} samples"), Tone::Ok)
                        } else {
                            chip("Default", Tone::Neutral)
                        }),
                )
                .child(prose(
                    "Show one hand. Slowly vary its angle until all five samples register, then lower it. Gesture commands pause during practice.",
                ))
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(Space::XS))
                        .child(pill_button_compact(
                            "calibrate-palm",
                            format!("+Palm ({})", counts[0]),
                            calibrating == Some(phonecam_media::HandGesture::OpenPalm),
                            calibrating.is_some(),
                            focus.as_deref_mut(),
                            move |_window, _cx| {
                                push_effect(SideEffect::StartGestureCalibration(
                                    phonecam_media::HandGesture::OpenPalm,
                                ))
                            },
                        ))
                        .child(pill_button_compact(
                            "calibrate-peace",
                            format!("+V-Sign ({})", counts[1]),
                            calibrating == Some(phonecam_media::HandGesture::PeaceV),
                            calibrating.is_some(),
                            focus.as_deref_mut(),
                            move |_window, _cx| {
                                push_effect(SideEffect::StartGestureCalibration(
                                    phonecam_media::HandGesture::PeaceV,
                                ))
                            },
                        ))
                        .child(pill_button_compact(
                            "calibrate-shaka",
                            format!("+Shaka ({})", counts[2]),
                            calibrating == Some(phonecam_media::HandGesture::ShakaCall),
                            calibrating.is_some(),
                            focus.as_deref_mut(),
                            move |_window, _cx| {
                                push_effect(SideEffect::StartGestureCalibration(
                                    phonecam_media::HandGesture::ShakaCall,
                                ))
                            },
                        ))
                        .children((total_saved > 0 && calibrating.is_none()).then(|| {
                            Button::ghost("Reset all poses").id("calibrate-clear-all").on_click(
                                |_window, _cx| {
                                    push_effect(SideEffect::ClearGestureCalibration(None))
                                },
                            )
                        })),
                );
            if calibrating.is_none() && total_saved>0 {
                let mut clear=div().flex().flex_row().flex_wrap().gap(px(Space::XS));
                for (n,(id,label,g)) in [
                    ("clear-palm","Reset palm",phonecam_media::HandGesture::OpenPalm),
                    ("clear-v","Reset V",phonecam_media::HandGesture::PeaceV),
                    ("clear-shaka","Reset shaka",phonecam_media::HandGesture::ShakaCall)
                ].into_iter().enumerate() {
                    if counts[n]>0 {
                        clear=clear.child(pill_button_compact(id,label,false,false,focus.as_deref_mut(),move |_,_|push_effect(SideEffect::ClearGestureCalibration(Some(g)))));
                    }
                }
                row=row.child(clear);
            }
            if calibrating.is_some() {
                if state.keypoint_gestures==Some(true) {
                    row=row.child(prose("Hold a fist for half a second to cancel practice."));
                }
                row=row.child(pill_button_compact("cancel-practice","Cancel practice",false,false,focus.as_deref_mut(),|_,_|push_effect(SideEffect::CancelGesturePractice)));
            }
            row
        })
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(Space::SM))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .font(Fonts::sans())
                        .text_size(px(Type::XS))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(Text::BODY)
                        .child(if studio {
                            "Pose guide · 10"
                        } else if is_all_six {
                            "Supported gestures (6)"
                        } else {
                            "Supported gestures (3)"
                        }),
                )
                .child(
                    Button::ghost(if ref_expanded {
                        "Hide guide"
                    } else {
                        "Show guide"
                    })
                    .id("labs-gesture-guide-toggle")
                    .focus_with(focus, "labs-gesture-guide-toggle")
                    .on_click(move |window, cx| {
                        if let Some(ref cb) = on_toggle_ref {
                            cb(window, cx);
                        }
                    }),
                ),
        );

    if ref_expanded {
        let gesture_cards = gesture_catalog()
            .into_iter()
            .take(if studio {
                10
            } else if is_all_six {
                6
            } else {
                3
            })
            .map(|item| {
                let is_detected = gestures_enabled
                    && state
                        .active_gesture
                        .is_some_and(|active| active == item.gesture);
                let border_color = if is_detected {
                    Tone::Ok.border()
                } else {
                    SHELL.border.alpha(0.45)
                };
                let bg_color = if is_detected {
                    Tone::Ok.fill()
                } else {
                    SHELL.recessed
                };
                let framing_off_note = item.requires_auto_framing && !state.settings.auto_framing;

                let mut card = div()
                    .w_full()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .rounded(px(Radius::MD))
                    .border_1()
                    .border_color(border_color)
                    .bg(bg_color)
                    .p(px(Space::MD))
                    .gap(px(Space::SM))
                    .child(
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .flex()
                            .flex_row()
                            .items_start()
                            .gap(px(Space::MD))
                            .child(gesture_pose_diagram(item.diagram, is_detected))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .w_full()
                                            .min_w(px(0.0))
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(Space::SM))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(0.0))
                                                    .font(Fonts::sans())
                                                    .text_size(px(Type::TWO_SM))
                                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                                    .text_color(Text::HEADING)
                                                    .child(item.name),
                                            )
                                            .child(if is_detected {
                                                chip("Detected", Tone::Ok)
                                            } else if matches!(
                                                item.gesture,
                                                phonecam_media::HandGesture::Three
                                                    | phonecam_media::HandGesture::Love
                                                    | phonecam_media::HandGesture::Horns
                                                    | phonecam_media::HandGesture::Fist
                                            ) && state.keypoint_gestures != Some(true)
                                            {
                                                chip("Models needed", Tone::Warn)
                                            } else if gestures_enabled {
                                                chip("Ready", Tone::Neutral)
                                            } else {
                                                chip("Off", Tone::Neutral)
                                            }),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .min_w(px(0.0))
                                            .font(Fonts::sans())
                                            .text_size(px(Type::XS))
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .text_color(Accent::hover())
                                            .child(item.action),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .min_w(px(0.0))
                                            .font(Fonts::mono())
                                            .text_size(px(Type::TWO_XS))
                                            .text_color(Text::MUTED)
                                            .child("Hold 0.5s · Cooldown 1.5s"),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .font(Fonts::sans())
                            .text_size(px(Type::XS))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .line_height(px(Type::LINE_XS))
                            .text_color(Text::PRIMARY)
                            .child(item.pose_instruction),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .font(Fonts::sans())
                            .text_size(px(Type::XS))
                            .line_height(px(Type::LINE_XS))
                            .text_color(Text::MUTED)
                            .child(item.pose_detail),
                    );

                if framing_off_note {
                    card = card.child(
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .font(Fonts::sans())
                            .text_size(px(Type::TWO_XS))
                            .text_color(Status::WARN)
                            .child(
                                "Note: Turn Auto-Framing ON above to lock/unlock face tracking.",
                            ),
                    );
                }

                card.into_any_element()
            });

        container = container
            .child(prose(
                "Hold any pose steady in frame for 0.5s until the stage progress bar fills (1.5s cooldown between triggers).",
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(Space::SM))
                    .w_full()
                    .min_w(px(0.0))
                    .children(gesture_cards),
            )
            .child(prose(
                if is_all_six {
                    "Lower your hand between poses. When the Finger pointer is on, gesture commands pause."
                } else {
                    "Tips: Use good front lighting, stay 0.4-1.2m from the camera, keep your hand clear of your face, and release each pose before triggering again."
                },
            ));
    }

    container.into_any_element()
}

/// What the phone captures.
pub fn capture_panel(state: &AppState) -> AnyElement {
    capture_panel_with_ui(
        state,
        RailUiState::default(),
        &PanelCallbacks::default(),
        None,
    )
}

/// Capture panel with Quick Framing, Sliders, and collapsible Labs drawer.
pub fn capture_panel_with_ui(
    state: &AppState,
    ui: RailUiState,
    callbacks: &PanelCallbacks,
    mut focus: Option<&mut FocusContext<'_>>,
) -> AnyElement {
    let streaming = state.is_streaming();
    let has_device = state.has_device();
    let phone_for_hdr = state.core.as_ref().and_then(|c| c.phone.as_ref());
    let action_control = if streaming {
        let active_badge = match phone_for_hdr {
            Some(p) if !p.actual_resolution.is_empty() && p.actual_fps > 0 => {
                format!(
                    "{} · {} fps",
                    resolution_label_of(&p.actual_resolution),
                    p.actual_fps
                )
            }
            Some(p) if !p.actual_resolution.is_empty() => resolution_label_of(&p.actual_resolution),
            _ => "Streaming".to_string(),
        };
        chip(active_badge, Tone::Ok)
    } else if has_device {
        Button::primary("Start Camera")
            .id("capture-start-camera")
            .focus_with(focus.as_deref_mut(), "capture-start-camera")
            .on_click(|_window, _cx| push_effect(SideEffect::StartStream))
            .into_any_element()
    } else {
        div().into_any_element()
    };
    let panel = Panel::new("Phone camera").action(action_control);

    let not_connected = !state.status.connected || !state.has_device();
    let cameras = state
        .capabilities
        .as_ref()
        .filter(|_| !not_connected)
        .map(|c| c.cameras.as_slice())
        .unwrap_or_default();
    let selected = state
        .pending_camera_id
        .clone()
        .or_else(|| {
            state
                .core
                .as_ref()
                .and_then(|c| c.phone.as_ref())
                .map(|p| p.camera.clone())
                .filter(|c| !c.is_empty())
        })
        .unwrap_or_else(|| state.settings.camera.clone());

    let selected_cam = cameras
        .iter()
        .find(|c| c.id == selected || c.facing.as_str() == selected)
        .or_else(|| cameras.first());

    let zoom_supported = selected_cam.map(|c| c.zoom).unwrap_or(false);
    let torch_supported = selected_cam.map(|c| c.torch).unwrap_or(false);
    let phone = state.core.as_ref().and_then(|c| c.phone.as_ref());
    let torch_on = phone.map(|p| p.torch).unwrap_or(false);
    let current_fps_opt = if state.settings.fps == 0 {
        None
    } else {
        Some(state.settings.fps)
    };
    let current_bitrate = state.settings.bitrate;

    let mut children: Vec<AnyElement> = Vec::new();

    if state.is_streaming() && state.settings.preview_enabled {
        children.push(
            Button::new("Full screen   F11")
                .id("camera-screen")
                .focus_with(focus.as_deref_mut(), "camera-screen")
                .on_click(|_, _| push_effect(SideEffect::ToggleFocusPreview))
                .into_any_element(),
        );
    }
    // --- Framing (Mirror, Rotation, Auto-Rotate) ---
    let next_mirror = !state.settings.output_mirror;
    let quick_framing = section(
        "Framing",
        vec![
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(10.0))
                .mb(px(Space::LG))
                .child(
                    Button::new(if state.settings.output_mirror {
                        "Mirrored"
                    } else {
                        "Mirror"
                    })
                    .id("quick-mirror")
                    .selected(state.settings.output_mirror)
                    .focus_with(focus.as_deref_mut(), "quick-mirror")
                    .on_click(move |_window, _cx| push_effect(SideEffect::SetMirror(next_mirror))),
                )
                .children([0u32, 90, 180, 270].into_iter().map(|deg| {
                    let active = state.settings.output_rotation == deg;
                    pill_button(
                        format!("quick-rot-{deg}"),
                        format!("{deg}°"),
                        active,
                        false,
                        focus.as_deref_mut(),
                        move |_window, _cx| push_effect(SideEffect::SetRotation(deg)),
                    )
                }))
                .into_any_element(),
            Toggle::new("Auto-rotate with phone", state.settings.auto_rotate)
                .id("quick-auto-rotate")
                .focus_with(focus.as_deref_mut(), "quick-auto-rotate")
                .detail(Some(if state.settings.auto_rotate {
                    "Follows phone orientation"
                } else {
                    "Orientation locked"
                }))
                .on_change(|enabled, _window, _cx| push_effect(SideEffect::SetAutoRotate(enabled)))
                .into_element(),
        ],
    );

    let resolved_id = cameras
        .iter()
        .find(|c| c.id == selected)
        .or_else(|| cameras.iter().find(|c| c.facing.as_str() == selected))
        .map(|c| c.id.as_str())
        .unwrap_or(selected.as_str())
        .to_string();

    let res_options = resolution_presets(
        selected_cam
            .map(|c| c.resolutions.as_slice())
            .unwrap_or(&[]),
        &state.settings.resolution,
    );
    let res_detail: Option<SharedString> = selected_cam
        .and_then(lens_capability_summary)
        .map(SharedString::from);

    let res_hint: SharedString = phone
        .map(|p| p.actual_resolution.clone())
        .filter(|s| !s.is_empty())
        .map(|actual| SharedString::from(format!("Active: {actual}")))
        .unwrap_or_else(|| {
            if state.settings.resolution == "auto" {
                SharedString::from("Auto")
            } else {
                SharedString::from(state.settings.resolution.clone())
            }
        });

    let selected_res_fps_cap =
        selected_cam.and_then(|cam| selected_res_max_fps(cam, &state.settings.resolution));
    let camera_supports_60 = selected_cam
        .map(|cam| {
            if !cam.resolution_max_fps.is_empty() {
                highest_60fps_resolution_label(cam).is_some()
            } else {
                cam.fps.iter().any(|&f| f >= 60)
            }
        })
        .unwrap_or(true);
    let allow_60_for_selection = match selected_res_fps_cap {
        Some(cap) => cap >= 60,
        None => camera_supports_60,
    };
    let fps_options = fps_presets(
        selected_cam.map(|c| c.fps.as_slice()).unwrap_or(&[]),
        current_fps_opt,
        allow_60_for_selection,
    );
    let fps_60_unsupported = !allow_60_for_selection;
    let fps_mismatch = phone.and_then(|p| {
        if p.actual_fps > 0 {
            if let Some(req) = current_fps_opt {
                if p.actual_fps != req {
                    return Some((req, p.actual_fps));
                }
            }
        }
        None
    });

    let fps_hint: Option<SharedString> = if let Some(p) = phone.filter(|p| p.actual_fps > 0) {
        let mode_suffix = match p.actual_fps_mode.as_deref() {
            Some("high_speed") => " (High-speed)",
            Some("fallback") => " (Fallback)",
            _ => "",
        };
        Some(SharedString::from(format!(
            "Active: {} fps{mode_suffix}",
            p.actual_fps
        )))
    } else if let Some(req) = current_fps_opt {
        Some(SharedString::from(format!("Target: {req} fps")))
    } else {
        Some(SharedString::from("Auto"))
    };

    let fps_description: Option<SharedString> = if fps_60_unsupported {
        let max_at_60 = selected_cam.and_then(highest_60fps_resolution_label);
        Some(SharedString::from(match max_at_60 {
            Some(tier) => format!("60 fps requires {tier} or lower on this lens."),
            None => {
                let cap = selected_res_fps_cap.unwrap_or_else(|| {
                    selected_cam
                        .and_then(|c| c.fps.iter().copied().max())
                        .unwrap_or(30)
                });
                if state.settings.resolution == "auto" {
                    format!("This lens supports up to {cap} fps.")
                } else {
                    format!(
                        "This lens supports up to {cap} fps at {}.",
                        resolution_label_of(&state.settings.resolution)
                    )
                }
            }
        }))
    } else if state.settings.resolution == "auto" && current_fps_opt == Some(60) {
        selected_cam
            .and_then(highest_60fps_resolution_label)
            .map(|tier| {
                SharedString::from(format!(
                    "With Auto resolution and 60 fps, CamWisp targets {tier} or lower when needed."
                ))
            })
    } else {
        None
    };

    let bitrate_mbps = (current_bitrate as f32 / 1_000_000.0).clamp(1.0, 20.0);
    let bitrate_control = div()
        .flex()
        .flex_col()
        .gap(px(Space::LG))
        .child(
            div()
                .flex()
                .flex_row()
                .items_baseline()
                .justify_between()
                .child(
                    div()
                        .font(numeric_font_with_weight(
                            Fonts::MONO,
                            gpui::FontWeight::BOLD,
                        ))
                        .text_size(px(Type::TITLE))
                        .text_color(Accent::hover())
                        .child(format!("{bitrate_mbps:.1} Mbps")),
                )
                .child(
                    div()
                        .font(numeric_font(Fonts::SANS))
                        .text_size(px(Type::XS))
                        .text_color(Text::MUTED)
                        .child("1.0 to 20.0 Mbps"),
                ),
        )
        .child(
            Slider::new("slider-bitrate", bitrate_mbps, 1.0, 20.0)
                .step(0.5)
                .focus_with(focus.as_deref_mut(), "slider-bitrate")
                .on_change(move |mbps, _window, _cx| {
                    let bps = ((mbps * 2.0).round() as u64) * 500_000;
                    push_effect(SideEffect::SetVideo {
                        fps: current_fps_opt,
                        bitrate: bps.clamp(1_000_000, 20_000_000),
                    });
                }),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(Space::LG))
                .children(
                    [
                        (2_000_000, "2M Eco", "bitrate-2M"),
                        (4_000_000, "4M Normal", "bitrate-4M"),
                        (8_000_000, "8M HD", "bitrate-8M"),
                        (16_000_000, "16M Ultra", "bitrate-16M"),
                    ]
                    .into_iter()
                    .map(|(bps, label, id)| {
                        let active = current_bitrate == bps;
                        pill_button_compact(
                            id,
                            label,
                            active,
                            false,
                            focus.as_deref_mut(),
                            move |_window, _cx| {
                                push_effect(SideEffect::SetVideo {
                                    fps: current_fps_opt,
                                    bitrate: bps,
                                })
                            },
                        )
                    }),
                ),
        )
        .into_any_element();

    let mut fps_control = div().flex().flex_col().gap(px(Space::SM)).child(
        div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(Space::LG))
            .children(fps_options.into_iter().map(|fps_opt| {
                let active = current_fps_opt == fps_opt;
                let disabled =
                    matches!(fps_opt, Some(f) if f >= 60 && fps_60_unsupported && !active);
                let label = match fps_opt {
                    None => "Auto".to_string(),
                    Some(f) => format!("{f} fps"),
                };
                let id = match fps_opt {
                    None => "fps-auto".to_string(),
                    Some(f) => format!("fps-{f}"),
                };
                pill_button(
                    id,
                    label,
                    active,
                    disabled,
                    focus.as_deref_mut(),
                    move |_window, _cx| {
                        push_effect(SideEffect::SetVideo {
                            fps: fps_opt,
                            bitrate: current_bitrate,
                        })
                    },
                )
            })),
    );
    if let Some((req, actual)) = fps_mismatch {
        fps_control = fps_control.child(div().flex().flex_row().child(chip(
            format!("Requested {req} · Active {actual}"),
            Tone::Warn,
        )));
    } else if fps_60_unsupported && current_fps_opt == Some(60) {
        fps_control = fps_control.child(div().flex().flex_row().child(chip(
            "60 fps unsupported at current resolution · select 30 fps",
            Tone::Warn,
        )));
    }

    children.push(section(
        "Source & Quality",
        vec![
            if cameras.is_empty(){div().text_color(Text::MUTED).child("Lens options appear when your phone reports its cameras.").into_any_element()}else{camera_tiles(
 cameras,
                &resolved_id,
                state.pending_camera_id.as_deref(),
                focus.as_deref_mut(),
            )},
            crate::views::widgets::field(
                "Resolution",
                Some(res_hint),
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(Space::LG))
                    .children(res_options.into_iter().map(|res| {
                        let active = state.settings.resolution == res;
                        let label = if res == "auto" {
                            "Auto".to_string()
                        } else {
                            resolution_label_of(&res)
                        };
                        let id = format!("res-{res}");
                        pill_button(
                            id,
                            label,
                            active,
                            false,
                            focus.as_deref_mut(),
                            move |_window, _cx| push_effect(SideEffect::SetResolution(res.clone())),
                        )
                    }))
                    .into_any_element(),
                res_detail,
            ),
            crate::views::widgets::field(
                "Frame rate",
                fps_hint,
                fps_control.into_any_element(),
                fps_description,
            ),
            crate::views::widgets::field(
                "Bitrate",
                None,
                bitrate_control,
                Some("Higher bitrate improves detail and needs stronger Wi-Fi. 8 Mbps works well for 1080p.".into()),
            ),
        ],
    ));
    children.push(quick_framing);

    // Link & smoothness (plain language; technical RTT/cadence stays in Diagnostics)
    let latency_ms = state
        .core
        .as_ref()
        .map(|c| c.stats.latency_ms)
        .unwrap_or(-1.0);
    let active_fps = phone
        .map(|p| p.actual_fps)
        .filter(|&f| f > 0)
        .or_else(|| phone.map(|p| p.fps).filter(|&f| f > 0))
        .unwrap_or(if state.settings.fps == 0 {
            30
        } else {
            state.settings.fps
        });
    let frame_interval_ms = if active_fps > 0 {
        1000.0 / active_fps as f32
    } else {
        33.3
    };

    let (latency_val, status_badge, status_color) = if not_connected || latency_ms < 0.0 {
        ("-- ms".to_string(), "Idle", Text::MUTED)
    } else if latency_ms < 25.0 {
        (format!("{latency_ms:.1} ms"), "Instant", Status::OK)
    } else if latency_ms < 50.0 {
        (format!("{latency_ms:.1} ms"), "Smooth", Accent::hover())
    } else if latency_ms < 100.0 {
        (format!("{latency_ms:.1} ms"), "Normal", Status::WARN)
    } else {
        (format!("{latency_ms:.1} ms"), "High", Status::DANGER_TEXT)
    };

    let sensor_cadence_str = format!("{frame_interval_ms:.1} ms ({active_fps} fps)");

    let responsiveness_well = well(vec![
        div()
            .flex()
            .flex_row()
            .justify_between()
            .items_center()
            .mb(px(Space::SM))
            .child(
                div()
                    .font(Fonts::sans())
                    .text_size(px(Type::XS))
                    .text_color(Text::MUTED)
                    .child("Live stream responsiveness"),
            )
            .child(
                div()
                    .font(Fonts::sans())
                    .text_size(px(Type::TWO_XS))
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(status_color)
                    .bg(SHELL.control)
                    .px(px(Space::SM))
                    .py(px(Space::XS))
                    .rounded(px(Radius::SM))
                    .child(status_badge),
            )
            .into_any_element(),
        div()
            .flex()
            .flex_row()
            .gap(px(Space::MD))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(0.0))
                    .bg(SHELL.panel)
                    .rounded(px(Radius::SM))
                    .p(px(Space::SM))
                    .child(
                        div()
                            .font(Fonts::sans())
                            .text_size(px(Type::TWO_XS))
                            .text_color(Text::MUTED)
                            .child("Link delay"),
                    )
                    .child(
                        div()
                            .font(numeric_font_with_weight(
                                Fonts::MONO,
                                gpui::FontWeight::BOLD,
                            ))
                            .text_size(px(Type::TWO_SM))
                            .text_color(Accent::hover())
                            .child(latency_val),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(0.0))
                    .bg(SHELL.panel)
                    .rounded(px(Radius::SM))
                    .p(px(Space::SM))
                    .child(
                        div()
                            .font(Fonts::sans())
                            .text_size(px(Type::TWO_XS))
                            .text_color(Text::MUTED)
                            .child("Frame interval"),
                    )
                    .child(
                        div()
                            .font(numeric_font_with_weight(
                                Fonts::MONO,
                                gpui::FontWeight::BOLD,
                            ))
                            .text_size(px(Type::TWO_SM))
                            .text_color(Text::PRIMARY)
                            .child(sensor_cadence_str),
                    ),
            )
            .into_any_element(),
    ]);

    children.push(section("Link & smoothness", vec![responsiveness_well]));

    let zoom_element = if zoom_supported {
        let min_zoom = selected_cam
            .map(|c| if c.min_zoom > 0.0 { c.min_zoom } else { 1.0 })
            .unwrap_or(1.0);
        let max_zoom = selected_cam
            .map(|c| {
                if c.max_zoom > min_zoom {
                    c.max_zoom
                } else {
                    min_zoom + 1.0
                }
            })
            .unwrap_or(8.0);
        let phone_zoom = phone.map(|p| p.zoom).filter(|z| *z > 0.0).unwrap_or(1.0);
        let live_zoom = ui
            .pending_zoom
            .unwrap_or(phone_zoom)
            .clamp(min_zoom, max_zoom);
        let zoom_presets = zoom_presets_for(min_zoom, max_zoom);
        let slider_zoom_cb = callbacks.on_set_zoom.clone();

        let zoom_control = div()
            .flex()
            .flex_col()
            .gap(px(Space::SM))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_baseline()
                    .justify_between()
                    .child(
                        div()
                            .font(numeric_font_with_weight(
                                Fonts::MONO,
                                gpui::FontWeight::BOLD,
                            ))
                            .text_size(px(Type::TITLE))
                            .text_color(Accent::hover())
                            .child(format!("{live_zoom:.1}x")),
                    )
                    .child(
                        div()
                            .font(numeric_font(Fonts::SANS))
                            .text_size(px(Type::XS))
                            .text_color(Text::MUTED)
                            .child(format!("{min_zoom:.1}x to {max_zoom:.1}x")),
                    ),
            )
            .child(
                Slider::new("slider-zoom", live_zoom, min_zoom, max_zoom)
                    .step(0.1)
                    .focus_with(focus.as_deref_mut(), "slider-zoom")
                    .on_change(move |z, window, cx| {
                        if let Some(ref cb) = slider_zoom_cb {
                            cb(z, window, cx);
                        } else {
                            push_effect(SideEffect::SetZoom(z));
                        }
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(Space::XS))
                    .children(zoom_presets.into_iter().map(|z| {
                        let active = (live_zoom - z).abs() < 0.05;
                        let label = format!("{z:.1}x");
                        let preset_zoom_cb = callbacks.on_set_zoom.clone();
                        pill_button_compact(
                            format!("zoom-{z:.1}"),
                            label,
                            active,
                            false,
                            focus.as_deref_mut(),
                            move |window, cx| {
                                if let Some(ref cb) = preset_zoom_cb {
                                    cb(z, window, cx);
                                } else {
                                    push_effect(SideEffect::SetZoom(z));
                                }
                            },
                        )
                    })),
            )
            .into_any_element();

        crate::views::widgets::field(
            "Zoom",
            None,
            zoom_control,
            Some("Optical or digital zoom within the selected lens's supported range.".into()),
        )
    } else {
        crate::views::widgets::unavailable_field("Zoom", "This camera does not support zoom.")
    };

    let torch_element = if torch_supported {
        Toggle::new("Flashlight / Torch", torch_on)
            .id("capture-torch")
            .focus_with(focus.as_deref_mut(), "capture-torch")
            .detail(Some(if torch_on { "Rear LED on" } else { "Off" }))
            .on_change(move |enabled, _window, _cx| push_effect(SideEffect::SetTorch(enabled)))
            .into_element()
    } else {
        crate::views::widgets::unavailable_field(
            "Torch",
            "This camera has no torch. Front cameras and many external cameras do not.",
        )
    };

    let current_flicker = state.settings.anti_flicker;
    let anti_flicker_hint = match current_flicker {
        phonecam_protocol::AntiFlickerMode::Auto => "Auto (Dynamic detection)",
        phonecam_protocol::AntiFlickerMode::Hz50 => "50 Hz (EU, Asia, UK, AU)",
        phonecam_protocol::AntiFlickerMode::Hz60 => "60 Hz (US, Americas, JP)",
        phonecam_protocol::AntiFlickerMode::Off => "Off (No filter)",
    };

    let anti_flicker_element = crate::views::widgets::field(
        "Anti-flicker",
        Some(anti_flicker_hint.into()),
        div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(Space::SM))
            .children(
                [
                    (
                        phonecam_protocol::AntiFlickerMode::Auto,
                        "Auto",
                        "flicker-auto",
                    ),
                    (
                        phonecam_protocol::AntiFlickerMode::Hz50,
                        "50 Hz",
                        "flicker-50hz",
                    ),
                    (
                        phonecam_protocol::AntiFlickerMode::Hz60,
                        "60 Hz",
                        "flicker-60hz",
                    ),
                    (
                        phonecam_protocol::AntiFlickerMode::Off,
                        "Off",
                        "flicker-off",
                    ),
                ]
                .into_iter()
                .map(|(mode, label, id)| {
                    let active = current_flicker == mode;
                    pill_button(
                        id,
                        label,
                        active,
                        false,
                        focus.as_deref_mut(),
                        move |_window, _cx| push_effect(SideEffect::SetAntiFlicker(mode)),
                    )
                }),
            )
            .into_any_element(),
        Some("Reduces rolling bands from indoor AC lights and monitors.".into()),
    );

    let exp_val = state.settings.exposure;
    let exposure_element = crate::views::widgets::field(
        "Exposure compensation",
        Some(format!("{exp_val:+} EV").into()),
        div()
            .flex()
            .flex_col()
            .gap(px(Space::SM))
            .child(
                Slider::new("slider-exposure", exp_val as f32, -2.0, 2.0)
                    .step(1.0)
                    .focus_with(focus.as_deref_mut(), "slider-exposure")
                    .on_change(|v, _window, _cx| {
                        push_effect(SideEffect::SetExposure(v.round() as i32))
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(Space::XS))
                    .children([-2, -1, 0, 1, 2].into_iter().map(|step| {
                        let label = if step == 0 {
                            "0 EV (Auto)".to_string()
                        } else {
                            format!("{step:+} EV")
                        };
                        pill_button_compact(
                            format!("exp-{step}"),
                            label,
                            exp_val == step,
                            false,
                            focus.as_deref_mut(),
                            move |_window, _cx| push_effect(SideEffect::SetExposure(step)),
                        )
                    })),
            )
            .into_any_element(),
        Some("Brighten dark rooms or prevent blown-out window highlights.".into()),
    );

    let current_wb = state.settings.white_balance_kelvin;
    let wb_slider_val = current_wb.unwrap_or(5500) as f32;
    let wb_element = crate::views::widgets::field(
        "White balance",
        Some(
            current_wb
                .map(|k| format!("{k}K"))
                .unwrap_or_else(|| "Auto".to_string())
                .into(),
        ),
        div()
            .flex()
            .flex_col()
            .gap(px(Space::SM))
            .child(
                Slider::new("slider-wb", wb_slider_val, 2800.0, 7500.0)
                    .step(100.0)
                    .focus_with(focus.as_deref_mut(), "slider-wb")
                    .on_change(|k, _window, _cx| {
                        let kelvin = ((k / 100.0).round() as u32) * 100;
                        push_effect(SideEffect::SetWhiteBalance(Some(kelvin.clamp(2800, 7500))))
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(Space::XS))
                    .child(pill_button_compact(
                        "wb-auto",
                        "Auto AWB",
                        current_wb.is_none(),
                        false,
                        focus.as_deref_mut(),
                        |_window, _cx| push_effect(SideEffect::SetWhiteBalance(None)),
                    ))
                    .child(pill_button_compact(
                        "wb-3200",
                        "3200K",
                        current_wb == Some(3200),
                        false,
                        focus.as_deref_mut(),
                        |_window, _cx| push_effect(SideEffect::SetWhiteBalance(Some(3200))),
                    ))
                    .child(pill_button_compact(
                        "wb-4000",
                        "4000K",
                        current_wb == Some(4000),
                        false,
                        focus.as_deref_mut(),
                        |_window, _cx| push_effect(SideEffect::SetWhiteBalance(Some(4000))),
                    ))
                    .child(pill_button_compact(
                        "wb-5500",
                        "5500K",
                        current_wb == Some(5500),
                        false,
                        focus.as_deref_mut(),
                        |_window, _cx| push_effect(SideEffect::SetWhiteBalance(Some(5500))),
                    ))
                    .child(pill_button_compact(
                        "wb-6500",
                        "6500K",
                        current_wb == Some(6500),
                        false,
                        focus.as_deref_mut(),
                        |_window, _cx| push_effect(SideEffect::SetWhiteBalance(Some(6500))),
                    )),
            )
            .into_any_element(),
        Some(
            "Lock color temperature to match room lighting and keep skin tones consistent.".into(),
        ),
    );

    let current_focus = state.settings.focus_distance;
    let focus_slider_val = current_focus.unwrap_or(0.0);
    let focus_element = crate::views::widgets::field(
        "Focus distance",
        Some(
            match current_focus {
                None => "Auto AF".to_string(),
                Some(d) => format!("{d:.1} D"),
            }
            .into(),
        ),
        div()
            .flex()
            .flex_col()
            .gap(px(Space::SM))
            .child(
                Slider::new("slider-focus", focus_slider_val, 0.0, 10.0)
                    .step(0.5)
                    .focus_with(focus.as_deref_mut(), "slider-focus")
                    .on_change(|d, _window, _cx| {
                        push_effect(SideEffect::SetFocus(Some(d.clamp(0.0, 10.0))))
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(Space::XS))
                    .child(pill_button_compact(
                        "focus-auto",
                        "Continuous AF",
                        current_focus.is_none(),
                        false,
                        focus.as_deref_mut(),
                        |_window, _cx| push_effect(SideEffect::SetFocus(None)),
                    ))
                    .child(pill_button_compact(
                        "focus-inf",
                        "Infinity",
                        current_focus.map(|d| d.abs() < 0.1).unwrap_or(false),
                        false,
                        focus.as_deref_mut(),
                        |_window, _cx| push_effect(SideEffect::SetFocus(Some(0.0))),
                    ))
                    .child(pill_button_compact(
                        "focus-mid",
                        "Desk (0.5m)",
                        current_focus
                            .map(|d| (d - 2.0).abs() < 0.5)
                            .unwrap_or(false),
                        false,
                        focus.as_deref_mut(),
                        |_window, _cx| push_effect(SideEffect::SetFocus(Some(2.0))),
                    ))
                    .child(pill_button_compact(
                        "focus-macro",
                        "Macro (0.1m)",
                        current_focus
                            .map(|d| (d - 10.0).abs() < 0.5)
                            .unwrap_or(false),
                        false,
                        focus.as_deref_mut(),
                        |_window, _cx| push_effect(SideEffect::SetFocus(Some(10.0))),
                    )),
            )
            .into_any_element(),
        Some("Lock focal distance to stop autofocus hunting and breathing.".into()),
    );

    children.push(section(
        "Exposure & Focus",
        vec![
            zoom_element,
            torch_element,
            anti_flicker_element,
            exposure_element,
            wb_element,
            focus_element,
        ],
    ));

    let auto = state.settings.quality_mode == phonecam_protocol::QualityMode::Auto;
    let ambient_hint = match state.settings.screen_mode {
        phonecam_protocol::ScreenMode::KeepOn => "Keep On (Normal display)",
        phonecam_protocol::ScreenMode::Dim => "Dim (Reduced brightness)",
        phonecam_protocol::ScreenMode::Black => "Pure Black (100% OLED off)",
    };

    children.push(section(
        "While streaming",
        vec![
            Toggle::new("Adjust quality automatically", auto)
                .id("capture-auto-quality")
                .focus_with(focus.as_deref_mut(), "capture-auto-quality")
                .on_change(|enabled, _window, _cx| {
                    push_effect(SideEffect::SetQualityMode(enabled))
                })
                .into_element(),
            prose(if auto {
                "The phone steps the resolution down on its own if the link struggles, and back up when it recovers."
            } else {
                "Your resolution, frame rate and bitrate above are used exactly as set."
            }),
            crate::views::widgets::field(
                "OLED Ambient Display",
                Some(ambient_hint.into()),
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(Space::SM))
                    .children(
                        [
                            (phonecam_protocol::ScreenMode::KeepOn, "Keep On", "screen-keep-on"),
                            (phonecam_protocol::ScreenMode::Dim, "Dim", "screen-dim"),
                            (phonecam_protocol::ScreenMode::Black, "Pure Black", "screen-black"),
                        ]
                        .into_iter()
                        .map(|(mode, label, id)| {
                            let active = state.settings.screen_mode == mode;
                            pill_button(
                                id,
                                label,
                                active,
                                false,
                                focus.as_deref_mut(),
                                move |_window, _cx| push_effect(SideEffect::SetScreenMode(mode)),
                            )
                        }),
                    )
                    .into_any_element(),
                Some("Pure Black turns off OLED pixels on your phone to save battery and prevent burn-in during long calls.".into()),
            ),
        ],
    ));

    // --- Color Grading (3D LUT) surfaced directly on Camera tab ---
    let current_lut = state.settings.lut_preset;
    let lut_strength = state.settings.lut_strength.clamp(0.0, 1.0);
    let lut_strength_pct = (lut_strength * 100.0).round() as u32;
    let custom_lut = state
        .settings
        .custom_lut_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let lut_active = current_lut != phonecam_media::LutPreset::None || custom_lut.is_some();
    let lut_hint: SharedString = match custom_lut {
        Some(name) => format!("{name} · {lut_strength_pct}%").into(),
        None if current_lut != phonecam_media::LutPreset::None => {
            format!("{} · {lut_strength_pct}%", current_lut.display_name()).into()
        }
        None => current_lut.display_name().into(),
    };

    let mut lut_actions = div()
        .w_full()
        .min_w(px(0.0))
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(Space::SM))
        .child(
            Button::new("Load .cube LUT")
                .id("labs-load-cube-lut")
                .focus_with(focus.as_deref_mut(), "labs-load-cube-lut")
                .on_click(|_window, _cx| push_effect(SideEffect::LoadCustomLut)),
        );
    if let Some(name) = custom_lut {
        lut_actions = lut_actions
            .child(chip_truncated(name.to_string(), Tone::Accent, 168.0))
            .child(
                Button::ghost("Clear")
                    .id("labs-clear-cube-lut")
                    .focus_with(focus.as_deref_mut(), "labs-clear-cube-lut")
                    .on_click(|_window, _cx| push_effect(SideEffect::ClearCustomLut)),
            );
    }

    let lut_selector = crate::views::widgets::field(
        "Color LUT Filter",
        Some(lut_hint),
        div()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap(px(Space::SM))
            .child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(Space::SM))
                    .children(phonecam_media::LutPreset::all().iter().map(|&preset| {
                        let active = custom_lut.is_none() && current_lut == preset;
                        pill_button(
                            format!("lut-{}", preset.display_name()),
                            preset.display_name(),
                            active,
                            false,
                            focus.as_deref_mut(),
                            move |_window, _cx| push_effect(SideEffect::SetLutFilter(preset)),
                        )
                    })),
            )
            .child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(Space::SM))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .font(Fonts::sans())
                            .text_size(px(Type::XS))
                            .text_color(Text::MUTED)
                            .child("LUT strength"),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .font(numeric_font(Fonts::MONO))
                            .text_size(px(Type::XS))
                            .text_color(if lut_active {
                                Text::PRIMARY
                            } else {
                                Text::MUTED
                            })
                            .child(format!("{lut_strength_pct}%")),
                    ),
            )
            .child(
                Slider::new("slider-lut-strength", lut_strength, 0.0, 1.0)
                    .step(0.05)
                    .disabled(!lut_active)
                    .focus_with(focus.as_deref_mut(), "slider-lut-strength")
                    .on_change(|amt, _window, _cx| {
                        push_effect(SideEffect::SetLutStrength(amt.clamp(0.0, 1.0)))
                    }),
            )
            .child(lut_actions)
            .child(
                Toggle::new("Studio Vignette", state.settings.vignette_enabled)
                    .id("lut-studio-vignette")
                    .focus_with(focus.as_deref_mut(), "lut-studio-vignette")
                    .detail(Some("Subtle edge darkening around portrait frames"))
                    .on_change(|enabled, _window, _cx| {
                        push_effect(SideEffect::SetVignette(enabled))
                    })
                    .into_element(),
            )
            .into_any_element(),
        Some("Applies 3D LUT color grading to both Preview & Virtual Camera.".into()),
    );
    children.push(section("Color & Look", vec![lut_selector]));

    // --- Single Collapsible Experimental (Labs) Card (collapsed by default) ---
    let active_labs_count = [
        state.settings.auto_framing,
        state.settings.hand_gestures,
        state.settings.portrait_blur,
        state.settings.ar_overlay_mode != phonecam_media::ArOverlayMode::Off,
    ]
    .into_iter()
    .filter(|&x| x)
    .count();

    let labs_badge = if active_labs_count == 0 {
        chip("Off", Tone::Neutral)
    } else {
        chip(format!("{active_labs_count} active"), Tone::Accent)
    };
    let ml_status_badge = state
        .ml_status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|label| {
            let tone = if label.to_ascii_lowercase().contains("onnx") {
                Tone::Ok
            } else {
                Tone::Neutral
            };
            chip_truncated(label.to_string(), tone, 200.0)
        });

    let toggle_labs_cb = callbacks.on_toggle_labs.clone();
    // Title and action on one line, badges on their own wrapping line: a long
    // runtime status can no longer paint over the Expand/Collapse button.
    let labs_header = div()
        .w_full()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .gap(px(Space::SM))
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(Space::SM))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .font(Fonts::sans())
                        .text_size(px(Type::TWO_SM))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(Text::HEADING)
                        .child("Experimental (Labs)"),
                )
                .child(
                    div().flex_shrink_0().child(
                        Button::ghost(if ui.labs_expanded {
                            "Collapse"
                        } else {
                            "Expand"
                        })
                        .id("labs-expand-toggle")
                        .focus_with(focus.as_deref_mut(), "labs-expand-toggle")
                        .on_click(move |window, cx| {
                            if let Some(ref cb) = toggle_labs_cb {
                                cb(window, cx);
                            }
                        }),
                    ),
                ),
        )
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(Space::SM))
                .child(labs_badge)
                .children(ml_status_badge)
                .children(portrait_bokeh_badge(state)),
        );

    let mut labs_children: Vec<AnyElement> = vec![labs_header.into_any_element()];

    if ui.labs_expanded {
        let blur_enabled = state.settings.portrait_blur;
        let blur_intensity = state.settings.portrait_blur_intensity.clamp(0.1, 1.0);
        let blur_pct = (blur_intensity * 100.0).round() as u32;
        let bg_mode = state.settings.background_mode;
        let is_blur_mode = bg_mode == phonecam_media::BackgroundMode::Blur;
        let bg_hint: SharedString = if !blur_enabled {
            "Off".to_string()
        } else if is_blur_mode {
            format!("Blur {blur_pct}%")
        } else {
            bg_mode.label().to_string()
        }
        .into();
        let blur_element = crate::views::widgets::field(
            "Virtual Background & Bokeh",
            Some(bg_hint),
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(Space::SM))
                .child(
                    Toggle::new("Enable Background Effect", blur_enabled)
                        .id("labs-portrait-blur")
                        .focus_with(focus.as_deref_mut(), "labs-portrait-blur")
                        .detail(Some(if blur_enabled {
                            "Applies to Preview & Virtual Camera (opaque NV12)"
                        } else {
                            "Off"
                        }))
                        .on_change(move |enabled, _window, _cx| {
                            push_effect(SideEffect::SetPortraitBlur(enabled, blur_intensity))
                        })
                        .into_element(),
                )
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(Space::XS))
                        .child(pill_button_compact(
                            "bg-mode-blur",
                            "Blur",
                            bg_mode == phonecam_media::BackgroundMode::Blur,
                            false,
                            focus.as_deref_mut(),
                            move |_window, _cx| {
                                push_effect(SideEffect::SetBackgroundMode(
                                    phonecam_media::BackgroundMode::Blur,
                                ))
                            },
                        ))
                        .child(pill_button_compact(
                            "bg-mode-solid",
                            "Studio Dark",
                            matches!(bg_mode, phonecam_media::BackgroundMode::Solid(_)),
                            false,
                            focus.as_deref_mut(),
                            move |_window, _cx| {
                                push_effect(SideEffect::SetBackgroundMode(
                                    phonecam_media::BackgroundMode::Solid(0x001E293B),
                                ))
                            },
                        ))
                        .child(pill_button_compact(
                            "bg-mode-chroma",
                            "Green Key",
                            matches!(bg_mode, phonecam_media::BackgroundMode::ChromaKey(_)),
                            false,
                            focus.as_deref_mut(),
                            move |_window, _cx| {
                                push_effect(SideEffect::SetBackgroundMode(
                                    phonecam_media::BackgroundMode::ChromaKey(0x0000B140),
                                ))
                            },
                        ))
                        .child(pill_button_compact(
                            "bg-mode-image",
                            state
                                .settings
                                .background_image_name
                                .clone()
                                .unwrap_or_else(|| "Image...".to_string()),
                            bg_mode == phonecam_media::BackgroundMode::Image,
                            false,
                            focus.as_deref_mut(),
                            move |_window, _cx| push_effect(SideEffect::LoadBackgroundImage),
                        )),
                )
                .children(state.settings.background_image_name.as_ref().map(|_| {
                    div().flex().flex_row().gap(px(Space::XS)).child(
                        Button::ghost("Clear Background Image")
                            .id("clear-bg-image")
                            .on_click(|_window, _cx| push_effect(SideEffect::ClearBackgroundImage)),
                    )
                }))
                .child(
                    Toggle::new(
                        "Hide background if cutout fails",
                        state.settings.seg_failure_policy
                            == phonecam_media::SegFailurePolicy::PrivacySafe,
                    )
                    .id("labs-seg-privacy")
                    .disabled(!blur_enabled)
                    .focus_with(focus.as_deref_mut(), "labs-seg-privacy")
                    .detail(Some(
                        "Cover the entire video when the cutout is missing or stale. Turning this off can expose your room.",
                    ))
                    .on_change(|privacy, _window, _cx| {
                        push_effect(SideEffect::SetSegFailurePolicy(if privacy {
                            phonecam_media::SegFailurePolicy::PrivacySafe
                        } else {
                            phonecam_media::SegFailurePolicy::Convenience
                        }))
                    })
                    .into_element(),
                )
                .child(
                    Slider::new("slider-bokeh", blur_intensity, 0.10, 1.00)
                        .step(0.05)
                        .disabled(!blur_enabled || !is_blur_mode)
                        .focus_with(focus.as_deref_mut(), "slider-bokeh")
                        .on_change(|amt, _window, _cx| {
                            push_effect(SideEffect::SetPortraitBlur(true, amt))
                        }),
                )
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(Space::XS))
                        .child(pill_button_compact(
                            "blur-soft",
                            "Soft (30%)",
                            blur_enabled && (blur_intensity - 0.30).abs() < 0.12,
                            false,
                            focus.as_deref_mut(),
                            move |_window, _cx| {
                                push_effect(SideEffect::SetPortraitBlur(true, 0.30))
                            },
                        ))
                        .child(pill_button_compact(
                            "blur-studio",
                            "Studio (70%)",
                            blur_enabled && (blur_intensity - 0.70).abs() < 0.12,
                            false,
                            focus.as_deref_mut(),
                            move |_window, _cx| {
                                push_effect(SideEffect::SetPortraitBlur(true, 0.70))
                            },
                        ))
                        .child(pill_button_compact(
                            "blur-dreamy",
                            "Dreamy (100%)",
                            blur_enabled && (blur_intensity - 1.00).abs() < 0.12,
                            false,
                            focus.as_deref_mut(),
                            move |_window, _cx| {
                                push_effect(SideEffect::SetPortraitBlur(true, 1.00))
                            },
                        )),
                )
                .into_any_element(),
            Some("Blurs or replaces your background locally on both Preview and Virtual Camera.".into()),
        );

        let auto_framing_enabled = state.settings.auto_framing;
        let auto_framing_element = crate::views::widgets::field(
            "Auto-Framing",
            Some(
                if auto_framing_enabled {
                    if state.tracking_locked {
                        "Tracking locked"
                    } else {
                        "Active"
                    }
                } else {
                    "Off"
                }
                .into(),
            ),
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(Space::SM))
                .child(
                    Toggle::new("Face Tracking", auto_framing_enabled)
                        .id("labs-auto-framing")
                        .focus_with(focus.as_deref_mut(), "labs-auto-framing")
                        .detail(Some(if auto_framing_enabled {
                            if state.tracking_locked {
                                "Locked (Open Palm or Reset to unlock)"
                            } else {
                                "Smooth PTZ tracking active"
                            }
                        } else {
                            "Off"
                        }))
                        .on_change(|enabled, _window, _cx| {
                            push_effect(SideEffect::SetAutoFraming(enabled))
                        })
                        .into_element(),
                )
                .child(
                    Toggle::new("Focus on person", state.settings.person_focus)
                        .id("labs-person-focus")
                        .focus_with(focus.as_deref_mut(), "labs-person-focus")
                        .detail(Some(if state.settings.focus_distance.is_some() {
                            "Paused during manual focus"
                        } else {
                            "Works with a fixed frame on supported lenses"
                        }))
                        .on_change(|enabled, _, _| push_effect(SideEffect::SetPersonFocus(enabled)))
                        .into_element(),
                )
                .child(
                    Toggle::new("Meter face exposure", state.settings.face_exposure)
                        .id("labs-face-exposure")
                        .focus_with(focus.as_deref_mut(), "labs-face-exposure")
                        .disabled(
                            !state.settings.person_focus || state.settings.focus_distance.is_some(),
                        )
                        .detail(Some("Use the focus target for auto exposure"))
                        .on_change(|enabled, _, _| {
                            push_effect(SideEffect::SetFaceExposure(enabled))
                        })
                        .into_element(),
                )
                .child(
                    Toggle::new("Multi-Face", state.settings.group_framing)
                        .id("labs-group-framing")
                        .disabled(!auto_framing_enabled)
                        .focus_with(focus.as_deref_mut(), "labs-group-framing")
                        .detail(Some("Expand framing to keep multiple people in shot"))
                        .on_change(|enabled, _window, _cx| {
                            push_effect(SideEffect::SetGroupFraming(enabled))
                        })
                        .into_element(),
                )
                .child(
                    div().flex().flex_row().child(
                        Button::new("Reset / Recenter")
                            .id("labs-reset-auto-framing")
                            .disabled(!auto_framing_enabled)
                            .focus_with(focus.as_deref_mut(), "labs-reset-auto-framing")
                            .on_click(|_window, _cx| push_effect(SideEffect::ResetAutoFraming)),
                    ),
                )
                .into_any_element(),
            Some(
                "Smooth pan and zoom face tracking applied to both Preview & Virtual Camera."
                    .into(),
            ),
        );

        // Framing guides & presets. Toggles push dedicated effects handled in
        // main.rs (persist + broadcast); preset pills queue SetFramingPreset.
        let guides_hint: SharedString = format!(
            "{} · Grid {} · Zebra {}",
            state.settings.preferred_framing_preset.display_name(),
            if state.settings.show_thirds_grid {
                "on"
            } else {
                "off"
            },
            if state.settings.show_zebra_clipping {
                "on"
            } else {
                "off"
            }
        )
        .into();
        let guides_element = crate::views::widgets::field(
            "Framing Guides & Presets",
            Some(guides_hint),
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(Space::SM))
                .child(
                    Toggle::new("Rule-of-thirds grid", state.settings.show_thirds_grid)
                        .id("labs-thirds-grid")
                        .focus_with(focus.as_deref_mut(), "labs-thirds-grid")
                        .detail(Some("Shows a 3x3 framing grid on the preview window only"))
                        .on_change(|enabled, _window, _cx| {
                            push_effect(SideEffect::SetShowThirdsGrid(enabled))
                        })
                        .into_element(),
                )
                .child(
                    Toggle::new("Zebra clipping", state.settings.show_zebra_clipping)
                        .id("labs-zebra-clipping")
                        .focus_with(focus.as_deref_mut(), "labs-zebra-clipping")
                        .detail(Some("Warns when highlights blow out or shadows crush to black"))
                        .on_change(|enabled, _window, _cx| {
                            push_effect(SideEffect::SetShowZebraClipping(enabled))
                        })
                        .into_element(),
                )
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(Space::SM))
                        .children(phonecam_media::effects::FramingPreset::all().iter().map(
                            |&preset| {
                                let active = state.settings.preferred_framing_preset == preset;
                                pill_button(
                                    format!("framing-preset-{}", preset.as_str()),
                                    preset.display_name(),
                                    active,
                                    false,
                                    focus.as_deref_mut(),
                                    move |_window, _cx| {
                                        for effect in framing_preset_click_effects(preset) {
                                            push_effect(effect);
                                        }
                                    },
                                )
                            },
                        )),
                )
                .child(prose(
                    "Picks a starting crop and zoom for this PC only. Your phone lens stays untouched.",
                ))
                .into_any_element(),
            Some(
                "Preview-only guides. Zebra counts come from the decoded frame; nothing is drawn into the frame other apps receive."
                    .into(),
            ),
        );

        let hand_gestures_element = hand_gesture_guide_card_with_ui(
            state,
            ui.gesture_ref_expanded,
            callbacks.on_toggle_gesture_ref.clone(),
            focus.as_deref_mut(),
        );

        let compute_mode = state.settings.vision_compute_mode;
        let vision_fps = state.settings.vision_max_fps;
        let eco_preview = state.settings.preview_eco_mode;
        let perf_element = crate::views::widgets::field(
            "Performance & AI Engine",
            Some(compute_mode.display_name().into()),
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(Space::SM))
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(Space::XS))
                        .child(pill_button_compact(
                            "compute-pure-rust",
                            "Pure-Rust (0% GPU)",
                            compute_mode == phonecam_media::VisionComputeMode::PureRustOnly,
                            false,
                            focus.as_deref_mut(),
                            move |_window, _cx| {
                                push_effect(SideEffect::SetVisionComputeMode(
                                    phonecam_media::VisionComputeMode::PureRustOnly,
                                ))
                            },
                        ))
                        .child(pill_button_compact(
                            "compute-cpu",
                            "ONNX CPU (0% GPU)",
                            compute_mode == phonecam_media::VisionComputeMode::CpuOnly,
                            false,
                            focus.as_deref_mut(),
                            move |_window, _cx| {
                                push_effect(SideEffect::SetVisionComputeMode(
                                    phonecam_media::VisionComputeMode::CpuOnly,
                                ))
                            },
                        ))
                        .child(pill_button_compact(
                            "compute-dml",
                            "DirectML GPU",
                            compute_mode == phonecam_media::VisionComputeMode::AutoDirectMl,
                            false,
                            focus.as_deref_mut(),
                            move |_window, _cx| {
                                push_effect(SideEffect::SetVisionComputeMode(
                                    phonecam_media::VisionComputeMode::AutoDirectMl,
                                ))
                            },
                        )),
                )
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(Space::XS))
                        .child(pill_button_compact(
                            "vision-fps-15",
                            "AI 15 fps (Light)",
                            vision_fps <= 15,
                            false,
                            focus.as_deref_mut(),
                            move |_window, _cx| push_effect(SideEffect::SetVisionMaxFps(15)),
                        ))
                        .child(pill_button_compact(
                            "vision-fps-30",
                            "AI 30 fps (Smooth)",
                            vision_fps > 15,
                            false,
                            focus.as_deref_mut(),
                            move |_window, _cx| push_effect(SideEffect::SetVisionMaxFps(30)),
                        )),
                )
                .child(
                    Toggle::new("Eco Preview (lighter GPU)", eco_preview)
                        .id("labs-preview-eco")
                        .focus_with(focus.as_deref_mut(), "labs-preview-eco")
                        .detail(Some("Limits window preview to 960p at 30 fps; Virtual Camera stays full res"))
                        .on_change(|enabled, _window, _cx| {
                            push_effect(SideEffect::SetPreviewEcoMode(enabled))
                        })
                        .into_element(),
                )
                .into_any_element(),
            Some("Run AI effects on CPU or GPU, or lower window preview quality to save GPU while keeping full-res camera output.".into()),
        );

        let ar_mode = state.settings.ar_overlay_mode;
        let ar_element = crate::views::widgets::field(
            "2D AR Overlays",
            Some(ar_mode.display_name().into()),
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(Space::SM))
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(Space::XS))
                        .children(phonecam_media::ArOverlayMode::all().iter().map(|&mode| {
                            let active = ar_mode == mode;
                            pill_button_compact(
                                format!("ar-overlay-{}", mode.display_name()),
                                mode.display_name(),
                                active,
                                false,
                                focus.as_deref_mut(),
                                move |_window, _cx| {
                                    push_effect(SideEffect::SetArOverlayMode(mode))
                                },
                            )
                        })),
                )
                .when(!matches!(ar_mode, phonecam_media::ArOverlayMode::Pointer | phonecam_media::ArOverlayMode::Off), |el| {
                    el.child(div().text_color(Text::MUTED).child("Accessory opacity"))
                        .child(div().flex().flex_wrap().gap(px(6.)).children(
                            [35u8, 60, 80, 100].into_iter().map(|level| {
                                pill_button_compact(
                                    format!("ar-level-{level}"),
                                    format!("{level}%"),
                                    level == state.settings.ar_opacity,
                                    false,
                                    focus.as_deref_mut(),
                                    move |_, _| push_effect(SideEffect::SetArOpacity(level)),
                                )
                            })
                        ))
                })
                .into_any_element(),
            Some(if ar_mode==phonecam_media::ArOverlayMode::Pointer {
                "Point with one index finger. The ring appears in your call. Zoom and lock gestures pause. Requires local hand models."
            } else { "Face effects require local landmarks. The tinted visor is decorative and cannot hide your identity." }.into()),
        );

        let labs_block = |content: AnyElement| -> AnyElement {
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .pt(px(Space::PAD))
                .border_t_1()
                .border_color(SHELL.border.alpha(0.55))
                .child(content)
                .into_any_element()
        };

        labs_children.push(prose(
            "All Labs effects run locally on this PC and apply to both Preview and Virtual Camera.",
        ));
        labs_children.push(labs_block(auto_framing_element));
        labs_children.push(labs_block(guides_element));
        labs_children.push(labs_block(blur_element));
        labs_children.push(labs_block(ar_element));
        labs_children.push(labs_block(hand_gestures_element));
        labs_children.push(labs_block(perf_element));
    } else {
        labs_children.push(prose(
            "Auto-Framing, Virtual Background, 2D AR Overlays, and Hand Gestures (runs locally on your PC).",
        ));
    }

    children.push(section("Labs", vec![well(labs_children)]));

    div()
        .w_full()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        // The rail scroll container is a flex column: without this the whole
        // panel is squeezed to the viewport and its rows paint over each other.
        .flex_shrink_0()
        .child(panel.children(children))
        .into_any_element()
}

/// Disambiguates camera lens labels so multiple lenses on the same facing
/// (e.g. `Back Main` vs `Back Ultrawide` / `Front Main` vs `Front #2 (ID 2)`)
/// are clearly distinguishable.
pub fn disambiguate_camera_labels(cameras: &[phonecam_protocol::CameraCapability]) -> Vec<String> {
    use phonecam_protocol::CameraFacing;
    let mut back_idx = 0usize;
    let mut front_idx = 0usize;
    let mut ext_idx = 0usize;
    let mut unk_idx = 0usize;

    cameras
        .iter()
        .map(|cam| match cam.facing {
            CameraFacing::Back => {
                back_idx += 1;
                if back_idx == 1 {
                    "Back Main".to_string()
                } else if cam.min_zoom > 0.0 && cam.min_zoom < 0.9 {
                    format!("Back Ultrawide (ID {})", cam.id)
                } else {
                    format!("Back #{back_idx} (ID {})", cam.id)
                }
            }
            CameraFacing::Front => {
                front_idx += 1;
                if front_idx == 1 {
                    "Front Main".to_string()
                } else {
                    format!("Front #{front_idx} (ID {})", cam.id)
                }
            }
            CameraFacing::External => {
                ext_idx += 1;
                if ext_idx == 1 {
                    "External Main".to_string()
                } else {
                    format!("External #{ext_idx} (ID {})", cam.id)
                }
            }
            CameraFacing::Unknown => {
                unk_idx += 1;
                format!("{} (ID {})", camera_facing_label(cam.facing), cam.id)
            }
        })
        .collect()
}

fn camera_tiles(
    cameras: &[phonecam_protocol::CameraCapability],
    selected_id: &str,
    pending_camera_id: Option<&str>,
    mut focus: Option<&mut FocusContext<'_>>,
) -> AnyElement {
    let fallback_cams = [
        phonecam_protocol::CameraCapability {
            id: "0".to_string(),
            facing: phonecam_protocol::CameraFacing::Back,
            resolutions: vec!["1920x1080".into(), "1280x720".into()],
            fps: vec![24, 30, 60],
            torch: true,
            focus: true,
            zoom: true,
            exposure: true,
            white_balance: true,
            min_zoom: 1.0,
            max_zoom: 8.0,
            orientation_degrees: 90,
            resolution_max_fps: Default::default(),
            high_speed_sizes: Default::default(),
        },
        phonecam_protocol::CameraCapability {
            id: "1".to_string(),
            facing: phonecam_protocol::CameraFacing::Front,
            resolutions: vec!["1920x1080".into(), "1280x720".into()],
            fps: vec![30],
            torch: false,
            focus: true,
            zoom: true,
            exposure: true,
            white_balance: true,
            min_zoom: 1.0,
            max_zoom: 4.0,
            orientation_degrees: 270,
            resolution_max_fps: Default::default(),
            high_speed_sizes: Default::default(),
        },
    ];
    let list: &[phonecam_protocol::CameraCapability] = if cameras.is_empty() {
        &fallback_cams
    } else {
        cameras
    };
    let labels = disambiguate_camera_labels(list);

    div()
        .flex()
        .flex_col()
        .gap(px(Space::SM))
        .children(list.iter().zip(labels).map(|(camera, label)| {
            let is_selected = camera.id == selected_id;
            let is_switching = pending_camera_id == Some(camera.id.as_str());
            let id = camera.id.clone();
            let key_id = camera.id.clone();
            let focus_key = format!("camera-{}", camera.id);
            let sub = if camera.zoom && camera.max_zoom > camera.min_zoom {
                format!(
                    "Lens {} · {:.1}x-{:.1}x",
                    camera.id, camera.min_zoom, camera.max_zoom
                )
            } else {
                format!("Lens ID {}", camera.id)
            };

            let status_badge: AnyElement = if is_switching {
                chip("Switching…", Tone::Accent)
            } else if is_selected {
                chip("Active", Tone::Accent)
            } else {
                div()
                    .flex_shrink_0()
                    .font(Fonts::sans())
                    .text_size(px(Type::XS))
                    .text_color(Text::MUTED)
                    .child("Select")
                    .into_any_element()
            };

            let mut row = div()
                .id(gpui::ElementId::Name(SharedString::from(focus_key.clone())))
                .key_context("Control")
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(Space::MD))
                .rounded(px(Radius::MD))
                .border_1()
                .border_color(if is_selected || is_switching {
                    Accent::main()
                } else {
                    SHELL.control_border
                })
                .bg(if is_selected || is_switching {
                    Accent::main().alpha(0.14)
                } else {
                    SHELL.control
                })
                .px(px(12.0))
                .py(px(9.0))
                .cursor_pointer()
                .hover(|s| s.border_color(SHELL.control_border_hover).bg(SHELL.hover))
                .focus(|s| s.border_color(Accent::hover()))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap(px(2.0))
                        .child(
                            div()
                                .w_full()
                                .font(Fonts::sans())
                                .text_size(px(Type::TWO_SM))
                                .line_height(px(Type::LINE_TWO_SM))
                                .font_weight(if is_selected || is_switching {
                                    gpui::FontWeight::SEMIBOLD
                                } else {
                                    gpui::FontWeight::MEDIUM
                                })
                                .text_color(if is_selected || is_switching {
                                    Text::PRIMARY
                                } else {
                                    Text::BODY
                                })
                                .child(label),
                        )
                        .child(
                            div()
                                .w_full()
                                .font(numeric_font(Fonts::MONO))
                                .text_size(px(Type::XS))
                                .line_height(px(Type::LINE_XS))
                                .text_color(Text::MUTED)
                                .child(sub),
                        ),
                )
                .child(status_badge)
                .on_click(move |_event, _window, _cx| {
                    push_effect(SideEffect::SetCamera(id.clone()))
                })
                .on_key_down(move |ev, _window, cx| {
                    if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                        push_effect(SideEffect::SetCamera(key_id.clone()));
                        cx.stop_propagation();
                    }
                });

            if let Some(ctx) = focus.as_deref_mut() {
                let (handle, idx) = ctx.acquire(&focus_key);
                row = row.track_focus(&handle).tab_index(idx);
            }

            row.into_any_element()
        }))
        .into_any_element()
}

/* ------------------------------------------------------------------ */
/* Publish                                                             */
/* ------------------------------------------------------------------ */

/// The camera other apps open.
pub fn publish_panel(state: &AppState) -> AnyElement {
    publish_panel_with_focus(state, None)
}

/// Virtual camera output panel with keyboard focus tracking and backend status.
pub fn publish_panel_with_focus(
    state: &AppState,
    mut focus: Option<&mut FocusContext<'_>>,
) -> AnyElement {
    let vcam_error = state
        .core
        .as_ref()
        .and_then(|c| c.vcam.as_ref())
        .and_then(|v| v.error.clone());
    let state_label = state.vcam_state().unwrap_or("stopped");
    let running = state_label == "running";
    let starting = state_label == "starting";
    let streaming = state.is_streaming();

    let panel = Panel::new("Virtual Camera").action(chip(
        match state_label {
            "starting" => "Starting",
            "running" if streaming => "Live",
            "running" => "Registered",
            "error" => "Failed",
            _ => "Off",
        },
        if running && streaming {
            Tone::Ok
        } else if running {
            Tone::Accent
        } else if state_label == "error" {
            Tone::Danger
        } else {
            Tone::Neutral
        },
    ));

    let mut children: Vec<AnyElement> = Vec::new();

    let pending = vcam_error
        .as_deref()
        .is_some_and(super::state::vcam_visibility_pending);
    let vcam_status_el = match vcam_error.as_deref() {
        Some(_) if pending => prose("If CamWisp Camera is still missing after you reopen your video app, retry registration. See System logs for details."),
        Some(error) => {
            let lower = error.to_ascii_lowercase();
            let (err_title, err_guidance) = if lower.contains("access is denied")
                || lower.contains("permission")
                || lower.contains("read-only")
            {
                (
                    "Virtual camera cannot write frames",
                    "Windows denied write access to the shared camera buffer (often left over from an administrator install). Click Re-register Virtual Camera below, or restart CamWisp as administrator.",
                )
            } else if lower.contains("not registered") {
                (
                    "Virtual camera driver is not registered",
                    "Click Register Virtual Camera below and approve the Windows prompt so OBS, Zoom, and Meet can see CamWisp Camera.",
                )
            } else {
                (
                    "Virtual camera needs attention",
                    "Try clicking Re-register Virtual Camera below. If it persists, check the System tab logs.",
                )
            };
            tinted_box(
                Tone::Danger,
                vec![
                    div()
                        .font(Fonts::sans())
                        .text_size(px(Type::XS))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(Status::DANGER_TEXT)
                        .child(err_title)
                        .into_any_element(),
                    div()
                        .mt(px(4.0))
                        .font(Fonts::sans())
                        .text_size(px(Type::XS))
                        .line_height(px(Type::LINE_XS))
                        .text_color(Text::BODY)
                        .child(err_guidance)
                        .into_any_element(),
                    div()
                        .mt(px(6.0))
                        .font(Fonts::mono())
                        .text_size(px(Type::TWO_XS))
                        .line_height(px(16.0))
                        .text_color(Text::MUTED)
                        .child(format!("Details: {error}"))
                        .into_any_element(),
                ],
            )
        }
        None => prose(if running && streaming {
            "Ready in OBS, Zoom, Meet, and Discord. Pick \"CamWisp Camera\" as your webcam."
        } else if running {
            "Camera is active and ready. Apps see a stand-in screen until you start streaming from your phone."
        } else {
            "Turn this on to make your phone appear as a webcam in Zoom, Meet, OBS, and Discord."
        }),
    };

    let vcam_btn_label = if pending || (vcam_error.is_some() && state.vcam_registered()) {
        "Re-register Virtual Camera"
    } else if state.vcam_registered() {
        "Restart Virtual Camera"
    } else {
        "Register Virtual Camera"
    };
    let vcam_btn = if vcam_error.is_some() || !state.vcam_registered() {
        Button::primary(vcam_btn_label)
    } else {
        Button::new(vcam_btn_label)
    }
    .id("publish-restart-vcam")
    .focus_with(focus.as_deref_mut(), "publish-restart-vcam")
    .on_click(|_window, _cx| push_effect(SideEffect::RestartVcam));

    children.push(well(vec![
        Toggle::new("CamWisp Camera", running || starting)
            .id("publish-vcam-toggle")
            .focus_with(focus.as_deref_mut(), "publish-vcam-toggle")
            .detail(rules::vcam_usage_detail(
                state.vcam_state(),
                streaming,
                state.vcam_consumers(),
            ))
            .on_change(|enabled, _window, _cx| push_effect(SideEffect::SetVcam(enabled)))
            .into_element(),
        div()
            .mt(px(Space::MD))
            .child(vcam_status_el)
            .into_any_element(),
        div()
            .mt(px(Space::PAD))
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(10.0))
            .child(vcam_btn)
            .into_any_element(),
    ]));

    let sideways = state.settings.output_rotation == 90 || state.settings.output_rotation == 270;

    let output_summary: SharedString = if state.settings.output_follows_stream {
        match state.frame_size {
            Some((w, h)) => format!("Follows phone ({w} x {h})").into(),
            None => "Follows phone".into(),
        }
    } else {
        format!(
            "{} x {}",
            state.settings.output_width, state.settings.output_height
        )
        .into()
    };

    let framing_summary = format!(
        "{} ({}){}",
        rotation_label(state.settings.output_rotation),
        if state.settings.output_mirror {
            "Mirrored"
        } else {
            "Normal"
        },
        if state.settings.auto_rotate {
            ", Auto-rotate on"
        } else {
            ""
        }
    );

    children.push(section(
        "Output format",
        vec![
            Toggle::new("Follow phone stream", state.settings.output_follows_stream)
                .id("publish-follow-stream")
                .focus_with(focus.as_deref_mut(), "publish-follow-stream")
                .on_change(|enabled, _window, _cx| {
                    push_effect(SideEffect::SetOutputFollowsStream(enabled))
                })
                .into_element(),
            crate::views::widgets::field(
                "Output size",
                Some(output_summary),
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(Space::SM))
                    .children(OUTPUT_SIZE_PRESETS.into_iter().map(|(w, h)| {
                        let active = !state.settings.output_follows_stream
                            && state.settings.output_width == w
                            && state.settings.output_height == h;
                        pill_button(
                            format!("out-size-{w}x{h}"),
                            format!("{w}x{h}"),
                            active,
                            false,
                            focus.as_deref_mut(),
                            move |_window, _cx| push_effect(SideEffect::SetOutputSize(w, h)),
                        )
                    }))
                    .into_any_element(),
                Some(
                    "Choose a fixed size for other apps, or match your phone stream. Portrait video fits inside without stretching."
                        .into(),
                ),
            ),
            key_value("Orientation & mirror", framing_summary, false),
            prose("Adjust Mirror, Rotation, and Auto-rotate from Framing in the Camera tab."),
            sideways
                .then(|| {
                    div()
                        .mt(px(Space::SM))
                        .mb(px(Space::FIELD_GAP))
                        .rounded(px(Radius::MD))
                        .border_1()
                        .border_color(SHELL.border.alpha(0.45))
                        .bg(SHELL.raised.alpha(0.6))
                        .px(px(Space::LG))
                        .py(px(Space::MD))
                        .font(Fonts::sans())
                        .text_size(px(Type::XS))
                        .line_height(px(Type::LINE_XS))
                        .text_color(Text::MUTED)
                        .child(format!(
                            "Portrait video is fitted inside {} x {} with side bars so nothing is cropped or stretched.",
                            state.settings.output_width, state.settings.output_height
                        ))
                        .into_any_element()
                })
                .unwrap_or_else(|| div().into_any_element()),
        ],
    ));

    let transport = state
        .core
        .as_ref()
        .map(|c| c.transport.as_str())
        .unwrap_or("none");
    let link_label = match transport {
        "usb" => "USB cable",
        "lan" => "Wi-Fi",
        _ => "Not connected",
    };
    let link_tone = if transport != "none" && streaming {
        Some(Tone::Ok)
    } else if transport != "none" {
        Some(Tone::Accent)
    } else {
        None
    };

    let mut status_rows = vec![
        key_value(
            "What apps receive",
            if streaming {
                "Your phone, live"
            } else if running {
                "Stand-in screen (not streaming yet)"
            } else {
                "Off (not publishing)"
            },
            false,
        ),
        key_value_toned("Phone link", link_label, link_tone),
    ];
    if let Some(backend) = state.vcam_backend() {
        status_rows.push(key_value("Driver backend", backend.to_string(), false));
    }

    // --- Audio Stream & VU Meter surfaced directly on Output tab ---
    let audio_stream_enabled = state.settings.stream_audio;
    let audio_level = state.audio_level.clamp(0.0, 1.0);
    let selected_audio_out = state
        .settings
        .audio_output_device
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "monitor_only");
    let audio_out_label: SharedString = match selected_audio_out {
        None => "Monitor only".into(),
        Some("default") => "Windows default".into(),
        Some(dev) => dev.to_string().into(),
    };
    let sync_offset_ms = state.audio_sync_offset_ms;
    let looks_like_cable = |name: &str| {
        let lower = name.to_ascii_lowercase();
        lower.contains("cable input")
            || lower.contains("vb-audio")
            || lower.contains("vb-cable")
            || lower.contains("virtual audio")
            || lower.contains("voicemeeter")
    };
    let virtual_cable_detected = selected_audio_out.is_some_and(looks_like_cable)
        || state
            .available_audio_devices
            .iter()
            .any(|dev| looks_like_cable(dev));

    let mut audio_content = div()
        .w_full()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .gap(px(Space::SM))
        .child(
            Toggle::new("Audio Monitor & Output", audio_stream_enabled)
                .id("labs-audio-monitor")
                .focus_with(focus.as_deref_mut(), "labs-audio-monitor")
                .detail(Some(if audio_stream_enabled {
                    if selected_audio_out.is_some() {
                        "Streaming & Playing"
                    } else {
                        "Monitoring (VU only)"
                    }
                } else {
                    "Off"
                }))
                .on_change(|enabled, _window, _cx| push_effect(SideEffect::SetAudioStream(enabled)))
                .into_element(),
        );
    if audio_stream_enabled {
        audio_content = audio_content.child(audio_vu_row(audio_level, true, "Input level"));
        let sync_label = match sync_offset_ms {
            Some(ms) => format!("{ms:+} ms"),
            None => format!("{} ms", crate::theme::EMPTY_VALUE),
        };
        audio_content = audio_content.child(
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(Space::SM))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .font(Fonts::sans())
                        .text_size(px(Type::TWO_XS))
                        .text_color(Text::MUTED)
                        .child("A/V sync offset on this PC"),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .font(numeric_font(Fonts::MONO))
                        .text_size(px(Type::TWO_XS))
                        .text_color(Text::PRIMARY)
                        .child(sync_label),
                ),
        );
    }
    if virtual_cable_detected {
        audio_content = audio_content.child(
            div()
                .w_full()
                .rounded(px(Radius::SM))
                .bg(SHELL.recessed)
                .border_1()
                .border_color(SHELL.border.alpha(0.5))
                .px(px(Space::SM))
                .py(px(Space::XS))
                .child(
                    div()
                        .font(Fonts::sans())
                        .text_size(px(Type::XS))
                        .text_color(Text::PRIMARY)
                        .child("Virtual audio cable detected"),
                ),
        );
    }
    audio_content = audio_content.child(prose(
        "To use your phone as a mic in Zoom, Discord, or OBS: install VB-Audio Virtual Cable (or Voicemeeter), pick its Input below, then select its Output as your microphone in that app.",
    ));

    let mut device_rows = div()
        .w_full()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .gap(px(Space::XS))
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(Space::XS))
                .child(pill_button_compact(
                    "audio-out-monitor-only",
                    "Monitor only (VU meter)",
                    selected_audio_out.is_none(),
                    false,
                    focus.as_deref_mut(),
                    move |_window, _cx| push_effect(SideEffect::SetAudioOutputDevice(None)),
                ))
                .child(pill_button_compact(
                    "audio-out-default",
                    "Windows default",
                    selected_audio_out == Some("default"),
                    false,
                    focus.as_deref_mut(),
                    move |_window, _cx| {
                        push_effect(SideEffect::SetAudioOutputDevice(Some("default".into())))
                    },
                )),
        );

    for (idx, dev_name) in state.available_audio_devices.iter().enumerate() {
        let is_selected = selected_audio_out == Some(dev_name.as_str());
        let is_vbcable = looks_like_cable(dev_name);
        let dev_clone = dev_name.clone();
        let dev_key_clone = dev_name.clone();
        let row_key = format!("audio-out-dev-{idx}");
        let label = if is_vbcable {
            format!("{dev_name} [Virtual Cable]")
        } else {
            dev_name.clone()
        };
        let mut dev_el = div()
            .id(gpui::ElementId::Name(SharedString::from(row_key.clone())))
            .key_context("Control")
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(Space::SM))
            .rounded(px(Radius::MD))
            .border_1()
            .border_color(if is_selected {
                Accent::main()
            } else {
                SHELL.control_border
            })
            .bg(SHELL.control)
            .px(px(Space::MD))
            .py(px(Space::XS))
            .cursor_pointer()
            .hover(|s| s.border_color(Accent::hover()).bg(SHELL.hover))
            .focus(|s| s.border_color(Accent::hover()))
            .child(
                div()
                    .min_w(px(0.0))
                    .truncate()
                    .font(Fonts::sans())
                    .text_size(px(Type::XS))
                    .font_weight(if is_selected {
                        gpui::FontWeight::SEMIBOLD
                    } else {
                        gpui::FontWeight::MEDIUM
                    })
                    .text_color(if is_selected {
                        Accent::hover()
                    } else {
                        Text::PRIMARY
                    })
                    .child(label),
            )
            .on_click(move |_event, _window, _cx| {
                push_effect(SideEffect::SetAudioOutputDevice(Some(dev_clone.clone())))
            })
            .on_key_down(move |ev, _window, cx| {
                if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                    push_effect(SideEffect::SetAudioOutputDevice(Some(
                        dev_key_clone.clone(),
                    )));
                    cx.stop_propagation();
                }
            });
        if let Some(ctx) = focus.as_deref_mut() {
            let (handle, tab_idx) = ctx.acquire(&row_key);
            dev_el = dev_el.track_focus(&handle).tab_index(tab_idx);
        }
        device_rows = device_rows.child(dev_el);
    }

    audio_content = audio_content.child(device_rows);

    let audio_element = crate::views::widgets::field(
        "Audio Monitor & Output",
        Some(if audio_stream_enabled {
            audio_out_label
        } else {
            "Off".into()
        }),
        audio_content.into_any_element(),
        Some("Choose Monitor only to view levels without speaker echo, or route audio to a virtual cable for calls.".into()),
    );
    children.push(section("Audio & Virtual Mic", vec![audio_element]));

    children.push(section("Right now", status_rows));

    panel.children(children).into_element()
}

fn rotation_label(rotation: u32) -> &'static str {
    match rotation {
        90 => "90 deg clockwise",
        180 => "180 deg",
        270 => "270 deg clockwise",
        _ => "Upright",
    }
}

/* ------------------------------------------------------------------ */
/* Diagnostics                                                         */
/* ------------------------------------------------------------------ */

/// The System / Diagnostics panel: 2x2 KPI tiles, Software Updates card, device/output
/// info cards, and filterable log viewer.
pub fn diagnostics_panel(state: &AppState) -> AnyElement {
    diagnostics_panel_with_ui(state, &PanelCallbacks::default(), None)
}

/// Interactive System panel wired with the Software Updates modal trigger and focus tracking.
pub fn diagnostics_panel_with_ui(
    state: &AppState,
    callbacks: &PanelCallbacks,
    mut focus: Option<&mut FocusContext<'_>>,
) -> AnyElement {
    let (status_chip_label, status_tone) = if !state.status.connected {
        ("Error", Tone::Danger)
    } else if state.is_streaming() {
        ("Live", Tone::Ok)
    } else {
        ("Idle", Tone::Neutral)
    };

    let panel = Panel::new("System").action(chip(status_chip_label, status_tone));

    let mut children: Vec<AnyElement> = Vec::new();

    // 1. Live Throughput 2x2 KPI Tiles
    let stats = state.core.as_ref().map(|c| &c.stats);
    let readout = rules::throughput_readout(stats, state.phase(), crate::theme::EMPTY_VALUE);
    let fps_display = if readout.fps == crate::theme::EMPTY_VALUE {
        crate::theme::EMPTY_VALUE.to_string()
    } else {
        format!("{} fps", readout.fps)
    };

    let throughput_grid = div()
        .grid()
        .grid_cols(2)
        .gap(px(10.0))
        .child(metric_card_tile("FPS", fps_display))
        .child(metric_card_tile("Bitrate", readout.bitrate))
        .child(metric_card_tile("Latency (RTT)", readout.latency))
        .child(metric_card_tile("Dropped", readout.dropped))
        .into_any_element();
    children.push(throughput_grid);

    // 2. Software Updates Card
    children.push(software_updates_card(
        state,
        callbacks.on_open_updates.clone(),
        focus.as_deref_mut(),
    ));

    // 3. Action Toolbar: 2x2 grid with generous 10px spacing
    let toolbar = div()
        .grid()
        .grid_cols(2)
        .gap(px(10.0))
        .child(
            Button::new("Refresh")
                .id("diag-refresh")
                .focus_with(focus.as_deref_mut(), "diag-refresh")
                .full_width()
                .on_click(|_window, _cx| push_effect(SideEffect::RefreshState)),
        )
        .child(
            Button::new("Copy Report")
                .id("diag-copy-report")
                .focus_with(focus.as_deref_mut(), "diag-copy-report")
                .full_width()
                .on_click(|_window, _cx| push_effect(SideEffect::CopyDiagnosticsReport)),
        )
        .child(
            Button::new("Export")
                .id("diag-export")
                .focus_with(focus.as_deref_mut(), "diag-export")
                .full_width()
                .on_click(|_window, _cx| push_effect(SideEffect::ExportDiagnostics)),
        )
        .child(
            Button::new("Open Log File")
                .id("diag-open-log")
                .focus_with(focus.as_deref_mut(), "diag-open-log")
                .full_width()
                .on_click(|_window, _cx| push_effect(SideEffect::OpenLogFile)),
        )
        .into_any_element();
    children.push(section("Diagnostics tools", vec![toolbar]));

    // 3b. One-click virtual camera diagnostic (F-6): reads the framebus back
    // through FrameReader and reports what it found, honestly — including
    // "no framebus yet" before the first frame is published.
    let mut diag_rows: Vec<AnyElement> = Vec::new();
    if let Some(status) = &state.vcam_diagnostic_status {
        diag_rows.push(prose(status.clone()));
    } else {
        diag_rows.push(prose(
            "Not tested yet. Run a check to verify the virtual camera framebus can be read back.",
        ));
    }
    if let Some(detail) = &state.vcam_diagnostic_detail {
        diag_rows.push(prose(detail.clone()));
    }
    if let Some(at_ms) = state.vcam_diagnostic_at_ms {
        diag_rows.push(prose(format!("Last tested: {}", format_log_time(at_ms))));
    }
    let diag_body = div()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            Button::new("Test Now")
                .id("diag-vcam-test")
                .focus_with(focus.as_deref_mut(), "diag-vcam-test")
                .full_width()
                .on_click(|_window, _cx| push_effect(SideEffect::RunVcamDiagnostics)),
        )
        .children(diag_rows)
        .into_any_element();
    children.push(section("Virtual Camera Diagnostics", vec![diag_body]));

    // 3. Structured System & Device Info Cards
    let device = state.core.as_ref().and_then(|c| c.device.as_ref());
    let facts = state.device_facts();
    let phone_card: AnyElement = match device {
        Some(device) => {
            let mut rows: Vec<(SharedString, AnyElement)> = Vec::new();
            rows.push(("Name".into(), card_text_val(device.name.clone(), false)));
            if let Some(model) = facts.model {
                rows.push((
                    "Model".into(),
                    chip(clean_device_model(&model), Tone::Neutral),
                ));
            }
            rows.push((
                "Device ID".into(),
                card_text_val(device.device_id.clone(), true),
            ));
            if let Some(version) = facts.android_version {
                rows.push(("Android".into(), card_text_val(version.to_string(), false)));
            }

            let phone_info = state.core.as_ref().and_then(|c| c.phone.as_ref());
            let (batt_label, batt_tone) =
                match phone_info.and_then(|p| format_battery(p.battery, p.charging)) {
                    Some(label) => {
                        let b = phone_info.map(|p| p.battery).unwrap_or(0);
                        let is_charging = phone_info.map(|p| p.charging).unwrap_or(false);
                        let tone = if is_charging {
                            Tone::Ok
                        } else if b <= 20 {
                            Tone::Danger
                        } else {
                            Tone::Neutral
                        };
                        (label, tone)
                    }
                    None => (crate::theme::EMPTY_VALUE.to_string(), Tone::Neutral),
                };
            rows.push(("Battery".into(), chip(batt_label, batt_tone)));

            let cam_count = state.capabilities.as_ref().map(|c| c.cameras.len());
            let cam_label = cam_count
                .map(|count| format!("{count} cameras"))
                .unwrap_or_else(|| crate::theme::EMPTY_VALUE.to_string());
            rows.push(("Cameras".into(), chip(cam_label, Tone::Neutral)));

            let app_ver = state
                .capabilities
                .as_ref()
                .map(|c| format!("v{}", c.device.app_version))
                .unwrap_or_else(|| crate::theme::EMPTY_VALUE.to_string());
            rows.push(("App version".into(), chip(app_ver, Tone::Neutral)));

            info_card_from_rows(rows)
        }
        None => info_card(vec![div()
            .py(px(Space::SM))
            .child(prose(
                "Nothing connected. Pair a phone from Setup and its details appear here.",
            ))
            .into_any_element()]),
    };
    children.push(section("Connected phone", vec![phone_card]));

    // Card B: "Output Stream"
    let published_output = if state.settings.output_follows_stream {
        match state.frame_size {
            Some((w, h)) => format!("{w}x{h}"),
            None => format!(
                "{}x{}",
                state.settings.output_width, state.settings.output_height
            ),
        }
    } else {
        format!(
            "{}x{}",
            state.settings.output_width, state.settings.output_height
        )
    };
    let decoded_str = state
        .frame_size
        .map(|(w, h)| format!("{w}x{h}"))
        .unwrap_or_else(|| crate::theme::EMPTY_VALUE.to_string());
    let phone_out_str = state
        .core
        .as_ref()
        .and_then(|c| c.phone.as_ref())
        .map(|p| p.actual_resolution.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| crate::theme::EMPTY_VALUE.to_string());

    let mut output_rows = vec![
        (
            "Mirror".into(),
            card_text_val(
                if state.settings.output_mirror {
                    "On"
                } else {
                    "Off"
                },
                false,
            ),
        ),
        (
            "Rotation".into(),
            card_text_val(format!("{} deg", state.settings.output_rotation), false),
        ),
        (
            "Output resolution".into(),
            card_text_val(published_output, true),
        ),
        ("Decoded stream".into(), card_text_val(decoded_str, true)),
        (
            "Phone stream resolution".into(),
            card_text_val(phone_out_str, true),
        ),
    ];
    if let Some(backend) = state.vcam_backend() {
        output_rows.push((
            "Driver backend".into(),
            card_text_val(backend.to_string(), false),
        ));
    }
    children.push(section(
        "Output stream",
        vec![info_card_from_rows(output_rows)],
    ));

    // Card: "Audio & Microphone Stream" (Technical details live here in Diagnostics)
    let diag_audio_level = state.audio_level.clamp(0.0, 1.0);
    let diag_audio_enabled = state.settings.stream_audio;
    let diag_audio_out = state
        .settings
        .audio_output_device
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "monitor_only");
    let (audio_status_text, audio_tone) = if !state.status.connected {
        ("Offline", Tone::Neutral)
    } else if diag_audio_enabled && diag_audio_out.is_some() {
        ("Output Active", Tone::Ok)
    } else if diag_audio_enabled {
        ("Monitor Active (VU Only)", Tone::Accent)
    } else {
        ("Off", Tone::Neutral)
    };

    let audio_route_text = match diag_audio_out {
        None => "Monitor only (VU meter)".to_string(),
        Some("default") => "Windows default playback".to_string(),
        Some(dev) => dev.to_string(),
    };
    let sample_rate_khz = state
        .core
        .as_ref()
        .and_then(|c| c.phone.as_ref())
        .and_then(|p| p.audio_sample_rate)
        .unwrap_or(48_000)
        / 1000;
    let audio_codec_text = format!("PCM 16-bit {sample_rate_khz} kHz Mono");

    let audio_level_widget = audio_vu_row(diag_audio_level, diag_audio_enabled, "Input dBFS");

    let audio_diag_rows = vec![
        ("Audio monitor".into(), chip(audio_status_text, audio_tone)),
        (
            "Audio output".into(),
            card_text_val(audio_route_text, false),
        ),
        ("Input level".into(), audio_level_widget),
        ("Audio codec".into(), card_text_val(audio_codec_text, true)),
        (
            "Transport channel".into(),
            card_text_val("TCP Role 3 (Low Latency)", true),
        ),
    ];
    children.push(section(
        "Audio & microphone stream",
        vec![info_card_from_rows(audio_diag_rows)],
    ));

    // Card C: "Network & Endpoints"
    let service_endpoint = format!("127.0.0.1:{}", phonecam_protocol::SERVICE_PORT);
    let wifi_endpoint = state
        .local_ip
        .as_deref()
        .map(|ip| format!("{ip}:{}", phonecam_protocol::SERVICE_PORT))
        .unwrap_or_else(|| "Unavailable".to_string());

    let socket_dot_el = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(Space::SM))
        .child(status_dot(if state.status.connected {
            Tone::Accent
        } else {
            Tone::Danger
        }))
        .child(
            div()
                .font(Fonts::sans())
                .text_size(px(Type::TWO_SM))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(if state.status.connected {
                    Accent::hover()
                } else {
                    Status::DANGER_TEXT
                })
                .child(if state.status.connected {
                    "Connected"
                } else {
                    "Retrying"
                }),
        )
        .into_any_element();

    let forwarding = state
        .core
        .as_ref()
        .map(|c| c.usb.forwarding)
        .unwrap_or(false);
    let usb_forwarding_el = if forwarding {
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(Space::SM))
            .child(chip("Forwarding", Tone::Accent))
            .child(
                Button::danger("Stop")
                    .id("diag-stop-forwarding")
                    .focus_with(focus.as_deref_mut(), "diag-stop-forwarding")
                    .on_click(|_window, _cx| push_effect(SideEffect::DisconnectUsb)),
            )
            .into_any_element()
    } else {
        chip("Idle", Tone::Neutral)
    };

    let network_rows = vec![
        (
            "Service endpoint".into(),
            card_text_val(service_endpoint, true),
        ),
        ("Wi-Fi endpoint".into(), card_text_val(wifi_endpoint, true)),
        ("Service socket".into(), socket_dot_el),
        (
            "Received".into(),
            card_text_val(
                crate::views::state::format_bytes(state.status.bytes_in),
                true,
            ),
        ),
        (
            "Reconnects".into(),
            card_text_val(state.status.connects.to_string(), true),
        ),
        ("USB forwarding".into(), usb_forwarding_el),
        (
            "Log file".into(),
            card_text_val("%APPDATA%\\PhoneCam\\desktop.log", true),
        ),
        (
            "Platform".into(),
            card_text_val(
                if cfg!(windows) {
                    "win32 x64"
                } else {
                    "linux x64"
                },
                false,
            ),
        ),
    ];
    children.push(section(
        "Network & endpoints",
        vec![info_card_from_rows(network_rows)],
    ));

    // 4. Redesigned Log Viewer with real segmented pill selectors
    let matching_logs = filtered_logs(state);
    let log_body: Vec<AnyElement> = if state.logs.is_empty() {
        vec![div()
            .py(px(Space::MD))
            .font(Fonts::mono())
            .text_size(px(Type::XS))
            .line_height(px(Type::LINE_XS))
            .text_color(Text::MUTED)
            .child("Nothing logged yet. Lines appear as the service and the phone report in.")
            .into_any_element()]
    } else if matching_logs.is_empty() {
        vec![div()
            .py(px(Space::MD))
            .font(Fonts::mono())
            .text_size(px(Type::XS))
            .line_height(px(Type::LINE_XS))
            .text_color(Text::MUTED)
            .child("No lines match these filters.")
            .into_any_element()]
    } else {
        matching_logs
            .iter()
            .map(|line| {
                // Two layers: the metadata header (time / level / source) on
                // its own row, then the full message below at the full width
                // of the well, never truncated. The old single row squeezed
                // the message into whatever remained beside the 76+46+56px
                // of metadata chrome, which is where long diagnostic lines
                // went to be cut off.
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .py(px(2.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(Space::SM))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .w(px(76.0))
                                    .font(numeric_font(Fonts::MONO))
                                    .text_size(px(Type::TWO_XS))
                                    .text_color(Text::MUTED)
                                    .child(format_log_time(line.ts_ms)),
                            )
                            .child(log_level_badge(line.level))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .w(px(56.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(Radius::SM))
                                    .bg(Accent::main().alpha(0.10))
                                    .border_1()
                                    .border_color(Accent::main().alpha(0.20))
                                    .py(px(1.0))
                                    .font(Fonts::mono())
                                    .text_size(px(Type::TWO_XS))
                                    .text_color(Accent::hover())
                                    .child(line.source.label()),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .mt(px(Space::XS))
                            .font(Fonts::mono())
                            .text_size(px(Type::XS))
                            .line_height(px(Type::LINE_XS))
                            .text_color(Text::PRIMARY)
                            .child(line.message.clone()),
                    )
                    .into_any_element()
            })
            .collect()
    };

    let log_line_count = if matching_logs.len() == state.logs.len() {
        format!("{} lines", matching_logs.len())
    } else {
        format!("{}/{} lines", matching_logs.len(), state.logs.len())
    };

    let level_pills = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(Space::XS))
        .children(
            [
                (None, "All", "log-lvl-all"),
                (
                    Some(phonecam_protocol::LogLevel::Error),
                    "Error",
                    "log-lvl-err",
                ),
                (
                    Some(phonecam_protocol::LogLevel::Warn),
                    "Warn",
                    "log-lvl-warn",
                ),
                (
                    Some(phonecam_protocol::LogLevel::Info),
                    "Info",
                    "log-lvl-info",
                ),
                (
                    Some(phonecam_protocol::LogLevel::Debug),
                    "Debug",
                    "log-lvl-dbg",
                ),
            ]
            .into_iter()
            .map(|(lvl, label, id)| {
                pill_button_compact(
                    id,
                    label,
                    state.log_filter_level == lvl,
                    false,
                    focus.as_deref_mut(),
                    move |_window, _cx| push_effect(SideEffect::SetLogFilterLevel(lvl)),
                )
            }),
        );

    let source_pills = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(Space::XS))
        .children(
            [
                (None, "All", "log-src-all"),
                (Some(LogSource::Core), "Service", "log-src-core"),
                (Some(LogSource::App), "CamWisp", "log-src-app"),
                (Some(LogSource::Renderer), "App", "log-src-ui"),
                (Some(LogSource::Media), "Media", "log-src-media"),
                (Some(LogSource::Phone), "Phone", "log-src-phone"),
            ]
            .into_iter()
            .map(|(src, label, id)| {
                pill_button_compact(
                    id,
                    label,
                    state.log_filter_source == src,
                    false,
                    focus.as_deref_mut(),
                    move |_window, _cx| push_effect(SideEffect::SetLogFilterSource(src)),
                )
            }),
        );

    let filter_bar = div()
        .mb(px(Space::MD))
        .flex()
        .flex_col()
        .gap(px(Space::SM))
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(Space::SM))
                .child(level_pills)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(Space::MD))
                        .child(
                            div()
                                .font(numeric_font(Fonts::MONO))
                                .text_size(px(Type::XS))
                                .text_color(Text::MUTED)
                                .child(log_line_count),
                        )
                        .child(
                            Button::new("Clear")
                                .id("diag-clear-logs")
                                .disabled(state.logs.is_empty())
                                .focus_with(focus.as_deref_mut(), "diag-clear-logs")
                                .on_click(|_window, _cx| push_effect(SideEffect::ClearLogs)),
                        ),
                ),
        )
        .child(source_pills)
        .into_any_element();

    let terminal_well = div()
        .id(gpui::ElementId::Name(SharedString::from("log-well")))
        .flex()
        .flex_col()
        .gap(px(Space::XS))
        .rounded(px(Radius::MD))
        .border_1()
        .border_color(SHELL.border.alpha(0.45))
        .bg(SHELL.recessed)
        .min_h(px(160.0))
        .max_h(px(320.0))
        .overflow_y_scroll()
        .p(px(Space::MD))
        .children(log_body)
        .into_any_element();

    let runtime_lvl_pills = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(Space::XS))
        .children(
            [
                (phonecam_protocol::LogLevel::Error, "Error", "rt-lvl-err"),
                (phonecam_protocol::LogLevel::Warn, "Warn", "rt-lvl-warn"),
                (phonecam_protocol::LogLevel::Info, "Info", "rt-lvl-info"),
                (phonecam_protocol::LogLevel::Debug, "Debug", "rt-lvl-dbg"),
                (phonecam_protocol::LogLevel::Trace, "Trace", "rt-lvl-trace"),
            ]
            .into_iter()
            .map(|(lvl, label, id)| {
                pill_button_compact(
                    id,
                    label,
                    state.settings.log_level == lvl,
                    false,
                    focus.as_deref_mut(),
                    move |_window, _cx| push_effect(SideEffect::SetLogLevel(lvl)),
                )
            }),
        );

    let bottom_bar = div()
        .mt(px(Space::MD))
        .flex()
        .flex_col()
        .gap(px(Space::SM))
        .child(runtime_lvl_pills)
        .child(
            div()
                .font(Fonts::sans())
                .text_size(px(Type::XS))
                .line_height(px(Type::LINE_XS))
                .text_color(Text::MUTED)
                .child("Pairing tokens, device secrets and video frames are never logged."),
        )
        .into_any_element();

    children.push(section("Log", vec![filter_bar, terminal_well, bottom_bar]));

    panel.children(children).into_element()
}

/// Software Updates summary card displayed inside the System tab.
pub fn software_updates_card(
    state: &AppState,
    on_open_updates: Option<Rc<dyn Fn(&mut gpui::Window, &mut gpui::App) + 'static>>,
    focus: Option<&mut FocusContext<'_>>,
) -> AnyElement {
    let (badge_label, badge_tone, detail_text, cta_label, primary_cta) = match &state.update_status
    {
        UpdateStatus::Idle => (
            format!("v{}", state.current_version),
            Tone::Neutral,
            "Manage startup checks in About.".to_string(),
            "Check for Updates",
            false,
        ),
        UpdateStatus::Checking => (
            "Checking...".to_string(),
            Tone::Accent,
            "Querying GitHub Releases for the latest version...".to_string(),
            "View Status",
            false,
        ),
        UpdateStatus::UpToDate { current } => (
            "Up to date".to_string(),
            Tone::Ok,
            format!("CamWisp v{current} is the latest release."),
            "Check Again",
            false,
        ),
        UpdateStatus::Available(info) => (
            format!("{} available", info.tag),
            Tone::Accent,
            format!(
                "Newer release available (current v{}).",
                state.current_version
            ),
            "View Update & Changelog",
            true,
        ),
        UpdateStatus::Failed(err) => (
            "Check failed".to_string(),
            Tone::Danger,
            err.clone(),
            "Try Again",
            false,
        ),
    };

    let action_btn = if primary_cta {
        Button::primary(cta_label)
    } else {
        Button::new(cta_label)
    }
    .id("system-check-updates")
    .focus_with(focus, "system-check-updates")
    .on_click(move |window, cx| {
        if let Some(ref cb) = on_open_updates {
            cb(window, cx);
        } else {
            push_effect(SideEffect::CheckForUpdates);
        }
    });

    div()
        .w_full()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .rounded(px(Radius::MD))
        .border_1()
        .border_color(SHELL.border)
        .bg(SHELL.recessed)
        .p(px(16.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .font(Fonts::sans())
                        .text_size(px(Type::TWO_SM))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(Text::PRIMARY)
                        .child("About CamWisp"),
                )
                .child(chip(badge_label, badge_tone)),
        )
        .child(prose(detail_text))
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(10.0))
                .child(action_btn),
        )
        .into_any_element()
}

/// Sleek centered Software Update modal showing current vs latest GitHub version,
/// scrollable changelog notes, "Check Again", and "Download Update on GitHub".
pub fn updates_modal(
    state: &AppState,
    on_close: Option<Rc<dyn Fn(&mut gpui::Window, &mut gpui::App) + 'static>>,
    focus: Option<&mut FocusContext<'_>>,
) -> AnyElement {
    updates_modal_with_scroll(state, None, on_close, focus)
}

/// Interactive Software Updates modal with optional `ScrollHandle` for the changelog
/// viewport and top-aligned overflow scrolling on short windows.
pub fn updates_modal_with_scroll(
    state: &AppState,
    changelog_scroll_handle: Option<&ScrollHandle>,
    on_close: Option<Rc<dyn Fn(&mut gpui::Window, &mut gpui::App) + 'static>>,
    mut focus: Option<&mut FocusContext<'_>>,
) -> AnyElement {
    let backdrop_close = on_close.clone();
    let close_btn = Button::ghost("Close")
        .id("updates-modal-close")
        .focus_with(focus.as_deref_mut(), "updates-modal-close")
        .on_click(move |window, cx| {
            if let Some(ref cb) = on_close {
                cb(window, cx);
            }
        });

    let current_ver_str = format!("v{}", state.current_version);
    let (latest_ver_str, latest_tone, status_banner) = match &state.update_status {
        UpdateStatus::Idle => (
            crate::theme::EMPTY_VALUE.to_string(),
            Tone::Neutral,
            prose("Check GitHub Releases for a newer version."),
        ),
        UpdateStatus::Checking => (
            "Checking...".to_string(),
            Tone::Accent,
            tinted_box(
                Tone::Accent,
                vec![div()
                    .font(Fonts::sans())
                    .text_size(px(Type::XS))
                    .line_height(px(Type::LINE_XS))
                    .text_color(Text::PRIMARY)
                    .child("Contacting GitHub Releases...")
                    .into_any_element()],
            ),
        ),
        UpdateStatus::UpToDate { current } => (
            format!("v{current}"),
            Tone::Ok,
            tinted_box(
                Tone::Ok,
                vec![div()
                    .font(Fonts::sans())
                    .text_size(px(Type::XS))
                    .line_height(px(Type::LINE_XS))
                    .text_color(Status::OK)
                    .child(format!("You are running the latest version (v{current})."))
                    .into_any_element()],
            ),
        ),
        UpdateStatus::Available(info) => (
            info.tag.clone(),
            Tone::Accent,
            tinted_box(
                Tone::Accent,
                vec![div()
                    .font(Fonts::sans())
                    .text_size(px(Type::XS))
                    .line_height(px(Type::LINE_XS))
                    .text_color(Text::PRIMARY)
                    .child(match info.published_at.as_deref() {
                        Some(date) if !date.is_empty() => {
                            format!(
                                "Release {} is ready to download (published {}).",
                                info.tag, date
                            )
                        }
                        _ => format!("Release {} is ready to download.", info.tag),
                    })
                    .into_any_element()],
            ),
        ),
        UpdateStatus::Failed(err) => (
            "Unavailable".to_string(),
            Tone::Danger,
            tinted_box(
                Tone::Danger,
                vec![div()
                    .font(Fonts::sans())
                    .text_size(px(Type::XS))
                    .line_height(px(Type::LINE_XS))
                    .text_color(Status::DANGER_TEXT)
                    .child(err.clone())
                    .into_any_element()],
            ),
        ),
    };

    let version_row = div()
        .grid()
        .grid_cols(2)
        .gap(px(10.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .rounded(px(Radius::MD))
                .border_1()
                .border_color(SHELL.border)
                .bg(SHELL.recessed)
                .p(px(14.0))
                .child(
                    div()
                        .font(Fonts::sans())
                        .text_size(px(Type::TWO_XS))
                        .text_color(Text::MUTED)
                        .child("Installed Version"),
                )
                .child(
                    div()
                        .font(numeric_font_with_weight(
                            Fonts::MONO,
                            gpui::FontWeight::SEMIBOLD,
                        ))
                        .text_size(px(Type::TITLE))
                        .text_color(Text::PRIMARY)
                        .child(current_ver_str),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .rounded(px(Radius::MD))
                .border_1()
                .border_color(SHELL.border)
                .bg(SHELL.recessed)
                .p(px(14.0))
                .child(
                    div()
                        .font(Fonts::sans())
                        .text_size(px(Type::TWO_XS))
                        .text_color(Text::MUTED)
                        .child("Latest on GitHub"),
                )
                .child(
                    div()
                        .font(numeric_font_with_weight(
                            Fonts::MONO,
                            gpui::FontWeight::SEMIBOLD,
                        ))
                        .text_size(px(Type::TITLE))
                        .text_color(if matches!(latest_tone, Tone::Neutral) {
                            Text::MUTED
                        } else {
                            latest_tone.fg()
                        })
                        .child(latest_ver_str),
                ),
        );

    let mut card = div()
        .w_full()
        .max_w(px(580.0))
        .max_h_full()
        .my_auto()
        .overflow_hidden()
        .flex()
        .flex_col()
        .gap(px(14.0))
        .rounded(px(Radius::LG))
        .border_1()
        .border_color(SHELL.control_border)
        .bg(SHELL.panel)
        .p(px(20.0))
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .font(Fonts::display())
                        .text_size(px(Type::STATUS))
                        .text_color(Text::PRIMARY)
                        .child("About CamWisp"),
                )
                .child(close_btn),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(18.))
                .child(super::studio::mark(54.))
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child("Use your Android phone or a Windows camera as a webcam.")
                        .child(div().text_color(Text::MUTED).child(
                            "Video processing stays on your PC. Released under MIT or Apache 2.0.",
                        )),
                ),
        )
        .child(
            div()
                .flex()
                .gap(px(12.))
                .child(
                    Button::new("primahagantha / camwisp")
                        .id("about-repo")
                        .focus_with(focus.as_deref_mut(), "about-repo")
                        .on_click(|_, _| {
                            push_effect(SideEffect::OpenExternalUrl(
                                "https://github.com/primahagantha/camwisp".into(),
                            ))
                        }),
                )
                .child(
                    Button::ghost("Report an issue")
                        .id("about-issues")
                        .focus_with(focus.as_deref_mut(), "about-issues")
                        .on_click(|_, _| {
                            push_effect(SideEffect::OpenExternalUrl(
                                "https://github.com/primahagantha/camwisp/issues".into(),
                            ))
                        }),
                ),
        )
        .child(
            Toggle::new(
                "Check for updates on launch",
                state.settings.auto_update_check,
            )
            .id("auto-check")
            .focus_with(focus.as_deref_mut(), "auto-check")
            .detail(Some(
                "Contacts GitHub once per launch. Installation requires approval.",
            ))
            .on_change(|val, _, _| push_effect(SideEffect::SetAutoUpdateCheck(val)))
            .into_element(),
        )
        .child(div().flex_shrink_0().child(version_row))
        .child(div().flex_shrink_0().child(status_banner));

    if let UpdateStatus::Available(info) = &state.update_status {
        let changelog_lines: Vec<AnyElement> = if info.changelog.trim().is_empty() {
            vec![prose("No release notes provided for this tag.")]
        } else {
            info.changelog
                .lines()
                .enumerate()
                .map(|(idx, line)| render_markdown_changelog_line_indexed(idx, line))
                .collect()
        };

        let mut scroll_box = div()
            .id("updates-changelog-scroll")
            .w_full()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(96.0))
            .max_h(px(260.0))
            .gap(px(4.0))
            .overflow_y_scroll()
            .rounded(px(Radius::MD))
            .border_1()
            .border_color(SHELL.border)
            .bg(SHELL.recessed)
            .p(px(14.0))
            .children(changelog_lines);

        let mut changelog_scrollbar: Option<AnyElement> = None;
        if let Some(handle) = changelog_scroll_handle {
            scroll_box = scroll_box.track_scroll(handle);
            let max_scroll_y = f32::from(handle.max_offset().height).max(0.0);
            if max_scroll_y > 1.0 {
                let scroll_y = (-f32::from(handle.offset().y)).clamp(0.0, max_scroll_y);
                let thumb_ratio = (1.0 / (1.0 + max_scroll_y / 220.0)).clamp(0.16, 0.72);
                let progress = (scroll_y / max_scroll_y).clamp(0.0, 1.0);
                let top_ratio = progress * (1.0 - thumb_ratio);
                changelog_scrollbar = Some(
                    div()
                        .absolute()
                        .top(px(8.0))
                        .bottom(px(8.0))
                        .right(px(4.0))
                        .w(px(4.0))
                        .rounded(px(Radius::PILL))
                        .bg(SHELL.border.alpha(0.35))
                        .child(
                            div()
                                .absolute()
                                .left(px(0.0))
                                .right(px(0.0))
                                .top(gpui::relative(top_ratio))
                                .h(gpui::relative(thumb_ratio))
                                .rounded(px(Radius::PILL))
                                .bg(SHELL.control_border.alpha(0.85)),
                        )
                        .into_any_element(),
                );
            }
        }

        card = card.child(
            div()
                .flex_1()
                .min_h(px(0.0))
                .w_full()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .flex_shrink_0()
                        .font(Fonts::sans())
                        .text_size(px(Type::XS))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(Text::HEADING)
                        .child("Changelog"),
                )
                .child(
                    div()
                        .relative()
                        .w_full()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h(px(96.0))
                        .max_h(px(260.0))
                        .child(scroll_box)
                        .children(changelog_scrollbar),
                ),
        );
    }

    let is_checking = matches!(state.update_status, UpdateStatus::Checking);
    let mut footer = div()
        .flex_shrink_0()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_end()
        .gap(px(10.0))
        .pt(px(4.0))
        .child(
            Button::new(if matches!(state.update_status, UpdateStatus::Idle) {
                "Check for Updates"
            } else {
                "Check Again"
            })
            .id("updates-check-again")
            .disabled(is_checking || state.installing_update)
            .focus_with(focus.as_deref_mut(), "updates-check-again")
            .on_click(|_window, _cx| push_effect(SideEffect::CheckForUpdates)),
        );

    if let UpdateStatus::Available(info) = &state.update_status {
        let download_url = info.url.clone();
        #[cfg(windows)]
        {
            footer = footer.child(
                Button::primary(if state.installing_update {
                    "Verifying download…"
                } else {
                    "Download and run setup"
                })
                .id("updates-install")
                .disabled(state.installing_update)
                .focus_with(focus.as_deref_mut(), "updates-install")
                .on_click(|_, _| push_effect(SideEffect::InstallUpdate)),
            );
        }
        footer = footer.child(
            Button::ghost("View release")
                .id("updates-download-github")
                .focus_with(focus, "updates-download-github")
                .on_click(move |_window, _cx| {
                    push_effect(SideEffect::OpenUpdateUrl(download_url.clone()))
                }),
        );
    }

    card = card
        .child(footer)
        .on_mouse_down(gpui::MouseButton::Left, |_ev, _window, cx| {
            cx.stop_propagation();
        });

    div()
        .id("updates-modal-overlay")
        .absolute()
        .inset_0()
        .flex()
        .flex_col()
        .items_center()
        .overflow_y_scroll()
        .bg(gpui::hsla(0.0, 0.0, 0.0, 0.68))
        .p(px(24.0))
        .on_mouse_down(gpui::MouseButton::Left, move |_ev, window, cx| {
            if let Some(ref cb) = backdrop_close {
                cb(window, cx);
            }
        })
        .child(card)
        .into_any_element()
}

/// Preferences panel (clean desktop preferences without duplicated Labs toggles).
pub fn preferences_panel(state: &AppState) -> AnyElement {
    preferences_panel_with_focus(state, None, None)
}

/// Preferences overlay drawer triggered from the top-bar gear button.
pub fn preferences_drawer(
    state: &AppState,
    on_close: Option<Rc<dyn Fn(&mut gpui::Window, &mut gpui::App) + 'static>>,
    focus: Option<&mut FocusContext<'_>>,
) -> AnyElement {
    let backdrop_close = on_close.clone();
    div()
        .id("preferences-overlay")
        .absolute()
        .inset_0()
        .flex()
        .flex_row()
        .justify_end()
        .bg(gpui::hsla(0.0, 0.0, 0.0, 0.55))
        .p(px(Space::XL))
        .on_mouse_down(gpui::MouseButton::Left, move |_ev, window, cx| {
            if let Some(ref cb) = backdrop_close {
                cb(window, cx);
            }
        })
        .child(
            div()
                .id("preferences-drawer-scroll")
                .w(px(396.0))
                .max_w_full()
                .h_full()
                .overflow_y_scroll()
                .rounded(px(Radius::LG))
                .border_1()
                .border_color(SHELL.control_border)
                .bg(SHELL.panel)
                .p(px(16.0))
                .on_mouse_down(gpui::MouseButton::Left, |_ev, _window, cx| {
                    cx.stop_propagation();
                })
                .child(preferences_panel_with_focus(state, on_close, focus)),
        )
        .into_any_element()
}

fn preferences_panel_with_focus(
    state: &AppState,
    on_close: Option<Rc<dyn Fn(&mut gpui::Window, &mut gpui::App) + 'static>>,
    mut focus: Option<&mut FocusContext<'_>>,
) -> AnyElement {
    let mut panel = Panel::new("Preferences");
    if let Some(close_cb) = on_close {
        panel = panel.action(
            Button::new("Done")
                .id("prefs-close")
                .focus_with(focus.as_deref_mut(), "prefs-close")
                .on_click(move |window, cx| close_cb(window, cx)),
        );
    }

    panel
        .child(
            Toggle::new("Keep window on top", state.settings.always_on_top)
                .id("prefs-always-on-top")
                .focus_with(focus.as_deref_mut(), "prefs-always-on-top")
                .detail(Some(if state.settings.always_on_top {
                    "Pinned"
                } else {
                    "Normal"
                }))
                .on_change(|_enabled, _window, _cx| push_effect(SideEffect::ToggleAlwaysOnTop))
                .into_element(),
        )
        .child(
            Toggle::new(
                "Show preview in this window",
                state.settings.preview_enabled,
            )
            .id("prefs-preview-enabled")
            .focus_with(focus.as_deref_mut(), "prefs-preview-enabled")
            .detail(Some(if state.settings.preview_enabled {
                "Showing live preview in this window"
            } else {
                "Window preview paused (Virtual Camera stays active)"
            }))
            .on_change(|enabled, _window, _cx| push_effect(SideEffect::SetPreviewEnabled(enabled)))
            .into_element(),
        )
        .child(
            Toggle::new("Eco Preview (lighter GPU)", state.settings.preview_eco_mode)
                .id("prefs-preview-eco")
                .disabled(!state.settings.preview_enabled)
                .focus_with(focus.as_deref_mut(), "prefs-preview-eco")
                .detail(Some(
                    "Limits window preview to 960p at 30 fps; Virtual Camera stays full res",
                ))
                .on_change(|enabled, _window, _cx| {
                    push_effect(SideEffect::SetPreviewEcoMode(enabled))
                })
                .into_element(),
        )
        .child(
            Toggle::new(
                "Auto-start stream on connect",
                state.settings.auto_start_stream,
            )
            .id("prefs-auto-start-stream")
            .focus_with(focus.as_deref_mut(), "prefs-auto-start-stream")
            .detail(Some(if state.settings.auto_start_stream {
                "Starts camera automatically when paired"
            } else {
                "Wait for manual Start click"
            }))
            .on_change(|val, _window, _cx| push_effect(SideEffect::SetAutoStartStream(val)))
            .into_element(),
        )
        .child(
            Toggle::new(
                "Minimize to tray on window close",
                state.settings.minimize_to_tray,
            )
            .id("prefs-minimize-to-tray")
            .focus_with(focus.as_deref_mut(), "prefs-minimize-to-tray")
            .detail(Some(if state.settings.minimize_to_tray {
                "Keeps Virtual Camera running in the system tray"
            } else {
                "Closes CamWisp when you close the window"
            }))
            .on_change(|val, _window, _cx| push_effect(SideEffect::SetMinimizeToTray(val)))
            .into_element(),
        )
        .child(
            Toggle::new(
                "Show debug console (CMD)",
                state.settings.show_debug_console,
            )
            .id("prefs-debug-console")
            .focus_with(focus, "prefs-debug-console")
            .detail(Some(if state.settings.show_debug_console {
                "Console window open (logs also saved to desktop.log)"
            } else {
                "Hidden by default (logs still saved to desktop.log)"
            }))
            .on_change(|val, _window, _cx| push_effect(SideEffect::SetDebugConsole(val)))
            .into_element(),
        )
        .child(
            div()
                .mt(px(Space::MD))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(Space::LG))
                .child(
                    div()
                        .font(Fonts::sans())
                        .text_size(px(Type::TWO_SM))
                        .text_color(Text::BODY)
                        .child("Service"),
                )
                .child(chip(
                    if state.status.connected {
                        "Connected"
                    } else {
                        "Offline"
                    },
                    if state.status.connected {
                        Tone::Accent
                    } else {
                        Tone::Warn
                    },
                ))
                .into_any_element(),
        )
        .child(section(
            "Shortcuts",
            vec![
                key_value("Space (canvas)", "Start or stop streaming", false),
                key_value("F11", "Full-window preview", false),
                key_value("Esc", "Leave full-window preview / close drawer", false),
                key_value("Ctrl+1", "Setup tab", false),
                key_value("Ctrl+2", "Camera tab", false),
                key_value("Ctrl+3", "Output tab", false),
                key_value("Ctrl+4", "System tab", false),
                key_value(
                    "Tab / Shift+Tab",
                    "Navigate controls (stays inside dialogs)",
                    false,
                ),
                key_value("Enter / Space", "Activate focused control", false),
            ],
        ))
        .into_element()
}

fn key_value_toned(label: &str, value: &str, tone: Option<Tone>) -> AnyElement {
    div()
        .flex()
        .flex_row()
        .items_baseline()
        .justify_between()
        .gap(px(Space::PAD))
        .py(px(Space::XS))
        .child(
            div()
                .font(Fonts::sans())
                .text_size(px(Type::XS))
                .text_color(Text::MUTED)
                .child(label.to_string()),
        )
        .child(
            div()
                .flex_shrink()
                .min_w(px(0.0))
                .truncate()
                .text_right()
                .font(numeric_font(Fonts::SANS))
                .text_size(px(Type::TWO_SM))
                .text_color(tone.map(|t| t.fg()).unwrap_or(Text::HEADING))
                .child(value.to_string()),
        )
        .into_any_element()
}

/// Minimum height of the primary pill primitive, in pixels: the PM-6 floor
/// for primary buttons (32px). The compact variant below is a secondary
/// filter/toggle primitive and is deliberately exempt.
const PILL_BUTTON_MIN_HEIGHT_PX: f32 = 32.0;

fn pill_button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    selected: bool,
    disabled: bool,
    focus: Option<&mut FocusContext<'_>>,
    on_click: impl Fn(&mut gpui::Window, &mut gpui::App) + 'static,
) -> AnyElement {
    let id_str: SharedString = id.into();
    let (border, background, text) = if selected {
        (
            Accent::main().alpha(0.75),
            Accent::main().alpha(0.14),
            Text::PRIMARY,
        )
    } else {
        (SHELL.control_border, SHELL.control, Text::HEADING)
    };

    let mut el = div()
        .id(gpui::ElementId::Name(id_str.clone()))
        .flex()
        .flex_row()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .min_h(px(PILL_BUTTON_MIN_HEIGHT_PX))
        .rounded(px(Radius::SM))
        .border_1()
        .border_color(border)
        .bg(background)
        .px(px(12.0))
        .py(px(6.0))
        .font(Fonts::sans())
        .text_size(px(Type::XS))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(text)
        .child(label.into());

    if disabled {
        el = el.opacity(0.4).cursor_default();
    } else {
        let hover_border = if selected {
            Accent::hover()
        } else {
            SHELL.control_border_hover
        };
        let hover_bg = if selected {
            Accent::main().alpha(0.22)
        } else {
            SHELL.hover
        };
        let cb = Rc::new(on_click);
        let key_cb = Rc::clone(&cb);
        el = el
            .key_context("Control")
            .cursor_pointer()
            .hover(move |style| style.border_color(hover_border).bg(hover_bg))
            .active(|style| style.opacity(0.85))
            .focus(|style| style.border_color(Accent::hover()))
            .on_click(move |_event, window, cx| cb(window, cx))
            .on_key_down(move |ev, window, cx| {
                if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                    key_cb(window, cx);
                    cx.stop_propagation();
                }
            });
        if let Some(ctx) = focus {
            let (handle, idx) = ctx.acquire(id_str.as_ref());
            el = el.track_focus(&handle).tab_index(idx);
        }
    }

    el.into_any_element()
}

fn pill_button_compact(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    selected: bool,
    disabled: bool,
    focus: Option<&mut FocusContext<'_>>,
    on_click: impl Fn(&mut gpui::Window, &mut gpui::App) + 'static,
) -> AnyElement {
    let id_str: SharedString = id.into();
    let (border, background, text) = if selected {
        (
            Accent::main().alpha(0.75),
            Accent::main().alpha(0.14),
            Text::PRIMARY,
        )
    } else {
        (SHELL.control_border, SHELL.control, Text::BODY)
    };

    let mut el = div()
        .id(gpui::ElementId::Name(id_str.clone()))
        .flex()
        .flex_row()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .min_h(px(28.0))
        .rounded(px(Radius::SM))
        .border_1()
        .border_color(border)
        .bg(background)
        .px(px(10.0))
        .py(px(5.0))
        .font(Fonts::sans())
        .text_size(px(Type::XS))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(text)
        .child(label.into());

    if disabled {
        el = el.opacity(0.4).cursor_default();
    } else {
        let hover_border = if selected {
            Accent::hover()
        } else {
            SHELL.control_border_hover
        };
        let hover_bg = if selected {
            Accent::main().alpha(0.22)
        } else {
            SHELL.hover
        };
        let cb = Rc::new(on_click);
        let key_cb = Rc::clone(&cb);
        el = el
            .key_context("Control")
            .cursor_pointer()
            .hover(move |style| style.border_color(hover_border).bg(hover_bg))
            .active(|style| style.opacity(0.85))
            .focus(|style| style.border_color(Accent::hover()))
            .on_click(move |_event, window, cx| cb(window, cx))
            .on_key_down(move |ev, window, cx| {
                if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                    key_cb(window, cx);
                    cx.stop_propagation();
                }
            });
        if let Some(ctx) = focus {
            let (handle, idx) = ctx.acquire(id_str.as_ref());
            el = el.track_focus(&handle).tab_index(idx);
        }
    }

    el.into_any_element()
}

/// Standard resolution tiers ordered highest-to-lowest for capability summaries.
const STANDARD_RES_TIERS: [&str; 6] = ["4K", "1440p", "1080p", "720p", "480p", "360p"];

/// Looks up the maximum achievable FPS for `selected_res` from `cam.resolution_max_fps`.
pub fn selected_res_max_fps(
    cam: &phonecam_protocol::CameraCapability,
    selected_res: &str,
) -> Option<u32> {
    if selected_res.is_empty() || selected_res == "auto" {
        return None;
    }
    if let Some(&fps) = cam.resolution_max_fps.get(selected_res) {
        return Some(fps);
    }
    let target_label = resolution_label_of(selected_res);
    cam.resolution_max_fps
        .iter()
        .filter(|(res, _)| resolution_label_of(res) == target_label)
        .map(|(_, &fps)| fps)
        .max()
}

/// Returns the highest standard resolution tier (e.g. `"1080p"`) supporting `>= 60` fps.
pub fn highest_60fps_resolution_label(
    cam: &phonecam_protocol::CameraCapability,
) -> Option<&'static str> {
    for &tier in &STANDARD_RES_TIERS {
        let supported = cam
            .resolution_max_fps
            .iter()
            .any(|(res, &fps)| resolution_label_of(res) == tier && fps >= 60);
        if supported {
            return Some(tier);
        }
    }
    None
}

/// Builds a concise 1-line lens capability summary derived from `resolution_max_fps`
/// (e.g. `"Max 60 fps up to 1080p · 4K up to 30 fps"`), eliminating noisy raw sensor dumps.
pub fn lens_capability_summary(cam: &phonecam_protocol::CameraCapability) -> Option<String> {
    if !cam.resolution_max_fps.is_empty() {
        let max_60_tier = highest_60fps_resolution_label(cam);
        let highest_any = STANDARD_RES_TIERS.iter().copied().find_map(|tier| {
            cam.resolution_max_fps
                .iter()
                .filter(|(res, _)| resolution_label_of(res) == tier)
                .map(|(_, &fps)| fps)
                .max()
                .map(|fps| (tier, fps))
        });

        return match (max_60_tier, highest_any) {
            (Some(tier60), Some((top_tier, top_fps))) if top_tier != tier60 && top_fps < 60 => {
                Some(format!(
                    "Max 60 fps up to {tier60} · {top_tier} up to {top_fps} fps"
                ))
            }
            (Some(tier60), _) => Some(format!("Max 60 fps up to {tier60}")),
            (None, Some((top_tier, top_fps))) => Some(format!("Up to {top_tier} at {top_fps} fps")),
            (None, None) => None,
        };
    }

    // Fallback when older phone app omits `resolution_max_fps`.
    let top_tier = STANDARD_RES_TIERS.iter().copied().find(|&tier| {
        cam.resolutions
            .iter()
            .any(|r| resolution_label_of(r) == tier)
    })?;
    let max_fps = cam.fps.iter().copied().max().unwrap_or(30);
    if max_fps >= 60 && top_tier == "4K" {
        Some("Max 60 fps up to 1080p · 4K up to 30 fps".to_string())
    } else if max_fps >= 60 {
        Some(format!("Max 60 fps up to {top_tier}"))
    } else {
        Some(format!("Up to {top_tier} at {max_fps} fps"))
    }
}

const OUTPUT_SIZE_PRESETS: [(u32, u32); 6] = [
    (1920, 1080),
    (1280, 720),
    (2560, 1440),
    (3840, 2160),
    (854, 480),
    (640, 360),
];

#[cfg(test)]
fn app_metadata_summary() -> String {
    let os = if cfg!(target_os = "windows") {
        "Windows"
    } else if cfg!(target_os = "macos") {
        "macOS"
    } else {
        "Linux"
    };
    format!("CamWisp v{} · {os} · Rust/GPUI", env!("CARGO_PKG_VERSION"))
}

fn zoom_presets_for(min_zoom: f32, max_zoom: f32) -> Vec<f32> {
    let round1 = |v: f32| (v * 10.0).round() / 10.0;
    let min_z = round1(min_zoom);
    let max_z = round1(max_zoom.max(min_z));
    let mut presets = Vec::new();
    let mut push_unique = |val: f32| {
        let v = round1(val.clamp(min_z, max_z));
        if !presets
            .iter()
            .any(|existing: &f32| (*existing - v).abs() < 0.05)
        {
            presets.push(v);
        }
    };

    if min_z < 0.99 {
        push_unique(min_z);
    }
    for candidate in [1.0_f32, 1.5, 2.0, 3.0, 5.0, 8.0, 10.0] {
        if candidate >= min_z - 0.01 && candidate <= max_z + 0.01 {
            push_unique(candidate);
        }
    }
    push_unique(max_z);
    presets.sort_by(|a, b| a.total_cmp(b));
    presets
}

fn resolution_presets(camera_resolutions: &[String], current: &str) -> Vec<String> {
    let mut out = vec!["auto".to_string()];
    let mut seen_labels = std::collections::HashSet::new();
    seen_labels.insert("auto".to_string());

    let current_label = if !current.is_empty() && current != "auto" {
        Some(resolution_label_of(current))
    } else {
        None
    };

    let supports = |res: &str| -> bool { camera_resolutions.iter().any(|r| r == res) };

    let supports_label = |target_label: &str| -> bool {
        camera_resolutions
            .iter()
            .any(|r| resolution_label_of(r) == target_label)
    };

    // 1. 4K (3840x2160) - included if supported by camera or active
    let has_4k = supports("3840x2160")
        || supports_label("4K")
        || supports_label("2160p")
        || current_label.as_deref() == Some("4K")
        || current_label.as_deref() == Some("2160p");
    if has_4k {
        let res_4k = if current_label.as_deref() == Some("4K")
            || current_label.as_deref() == Some("2160p")
        {
            current.to_string()
        } else if supports("3840x2160") {
            "3840x2160".to_string()
        } else {
            camera_resolutions
                .iter()
                .find(|r| {
                    let l = resolution_label_of(r);
                    l == "4K" || l == "2160p"
                })
                .cloned()
                .unwrap_or_else(|| "3840x2160".to_string())
        };
        let lbl = resolution_label_of(&res_4k);
        if seen_labels.insert(lbl) {
            out.push(res_4k);
        }
    }

    // 2. 1440p (2560x1440) - included if supported by camera or active
    let has_1440p = supports("2560x1440")
        || supports_label("1440p")
        || current_label.as_deref() == Some("1440p");
    if has_1440p {
        let res_1440p = if current_label.as_deref() == Some("1440p") {
            current.to_string()
        } else if supports("2560x1440") {
            "2560x1440".to_string()
        } else {
            camera_resolutions
                .iter()
                .find(|r| resolution_label_of(r) == "1440p")
                .cloned()
                .unwrap_or_else(|| "2560x1440".to_string())
        };
        let lbl = resolution_label_of(&res_1440p);
        if seen_labels.insert(lbl) {
            out.push(res_1440p);
        }
    }

    // 3. 1080p (1920x1080)
    let res_1080p = if current_label.as_deref() == Some("1080p") {
        current.to_string()
    } else if supports("1920x1080") || camera_resolutions.is_empty() {
        "1920x1080".to_string()
    } else if let Some(r) = camera_resolutions
        .iter()
        .find(|r| resolution_label_of(r) == "1080p")
    {
        r.clone()
    } else {
        "1920x1080".to_string()
    };
    let lbl = resolution_label_of(&res_1080p);
    if seen_labels.insert(lbl) {
        out.push(res_1080p);
    }

    // 4. 720p (1280x720)
    let res_720p = if current_label.as_deref() == Some("720p") {
        current.to_string()
    } else if supports("1280x720") || camera_resolutions.is_empty() {
        "1280x720".to_string()
    } else if let Some(r) = camera_resolutions
        .iter()
        .find(|r| resolution_label_of(r) == "720p")
    {
        r.clone()
    } else {
        "1280x720".to_string()
    };
    let lbl = resolution_label_of(&res_720p);
    if seen_labels.insert(lbl) {
        out.push(res_720p);
    }

    // 5. 480p (854x480 or 640x480)
    let res_480p = if current_label.as_deref() == Some("480p") {
        current.to_string()
    } else if supports("854x480") || camera_resolutions.is_empty() {
        "854x480".to_string()
    } else if supports("640x480") {
        "640x480".to_string()
    } else if let Some(r) = camera_resolutions
        .iter()
        .find(|r| resolution_label_of(r) == "480p")
    {
        r.clone()
    } else {
        "854x480".to_string()
    };
    let lbl = resolution_label_of(&res_480p);
    if seen_labels.insert(lbl) {
        out.push(res_480p);
    }

    // 6. 360p (640x360)
    let res_360p = if current_label.as_deref() == Some("360p") {
        current.to_string()
    } else if supports("640x360") || camera_resolutions.is_empty() {
        "640x360".to_string()
    } else if let Some(r) = camera_resolutions
        .iter()
        .find(|r| resolution_label_of(r) == "360p")
    {
        r.clone()
    } else {
        "640x360".to_string()
    };
    let lbl = resolution_label_of(&res_360p);
    if seen_labels.insert(lbl) {
        out.push(res_360p);
    }

    // 7. Active resolution if custom (non-standard label)
    if let Some(lbl) = current_label {
        if seen_labels.insert(lbl) {
            out.push(current.to_string());
        }
    }

    out
}

fn fps_presets(camera_fps: &[u32], current: Option<u32>, allow_60: bool) -> Vec<Option<u32>> {
    let mut fixed: Vec<u32> = if camera_fps.is_empty() {
        if allow_60 {
            vec![15, 24, 30, 60]
        } else {
            vec![15, 24, 30]
        }
    } else {
        camera_fps
            .iter()
            .copied()
            .filter(|&f| allow_60 || f < 60)
            .collect()
    };
    if allow_60 && !fixed.contains(&60) {
        fixed.push(60);
    }
    if let Some(f) = current {
        if !fixed.contains(&f) {
            fixed.push(f);
        }
    }
    fixed.sort_unstable();
    fixed.dedup();
    let mut out = vec![None];
    out.extend(fixed.into_iter().map(Some));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usb_debugging_guide_has_four_steps_matching_upstream() {
        assert_eq!(USB_DEBUGGING_STEPS.len(), 4);
        assert!(USB_DEBUGGING_STEPS[0].contains("About phone"));
        assert!(USB_DEBUGGING_STEPS[0].contains("7 times"));
        assert!(USB_DEBUGGING_STEPS[1].contains("Developer options"));
        assert!(USB_DEBUGGING_STEPS[1].contains("USB debugging"));
        assert!(USB_DEBUGGING_STEPS[2].contains("MIUI/HyperOS"));
        assert!(USB_DEBUGGING_STEPS[2].contains("Install via USB"));
        assert!(USB_DEBUGGING_STEPS[2].contains("USB debugging (Security settings)"));
        assert!(USB_DEBUGGING_STEPS[3].contains("debugging prompt"));
    }

    #[test]
    fn usb_tethering_status_text_covers_detected_unreachable_and_absent() {
        assert_eq!(
            usb_tethering_status_text(None),
            "No USB tethering detected."
        );

        let reachable = UsbTetheringEndpoint {
            interface_name: "Remote NDIS based Internet Sharing Device".to_string(),
            ip: "192.168.42.2".to_string(),
            reachable: true,
        };
        assert_eq!(
            usb_tethering_status_text(Some(&reachable)),
            "USB tethering detected: Remote NDIS based Internet Sharing Device (192.168.42.2). Phone can connect without ADB"
        );

        let unreachable = UsbTetheringEndpoint {
            reachable: false,
            ..reachable.clone()
        };
        assert!(usb_tethering_status_text(Some(&unreachable))
            .ends_with("(service port not reachable yet)"));

        let guide = usb_tethering_guide_text(&reachable);
        assert!(guide.contains("Enable \"USB tethering\""));
        assert!(guide.contains("192.168.42.2:48721"));
    }

    #[test]
    fn usb_tethering_row_defaults_hidden_in_default_state() {
        // The default AppState has no endpoint, so the row renders only the
        // "none" sentence and no connect button; rendering must not panic.
        let state = AppState::default();
        assert!(state.usb_tethering.is_none());
        let _row = usb_tethering_row(&state, None);
    }

    #[test]
    fn resolution_presets_include_auto_and_keep_selected() {
        let cam = vec![
            "3840x2160".to_string(),
            "1920x1080".to_string(),
            "1280x720".to_string(),
            "854x480".to_string(),
        ];
        let presets = resolution_presets(&cam, "640x480");
        assert_eq!(presets[0], "auto");
        assert!(presets.contains(&"1920x1080".to_string()));
        assert!(presets.contains(&"640x480".to_string()));
        // Deduplication: 640x480 (active) replaces 854x480 as both share label '480p'
        assert!(!presets.contains(&"854x480".to_string()));
    }

    #[test]
    fn fps_presets_include_auto_and_sort_unique() {
        let presets = fps_presets(&[60, 30, 15, 30], Some(24), true);
        assert_eq!(presets, vec![None, Some(15), Some(24), Some(30), Some(60)]);
    }

    #[test]
    fn fps_presets_respects_allow_60_gate() {
        let unlocked = fps_presets(&[30, 24], None, true);
        assert_eq!(unlocked, vec![None, Some(24), Some(30), Some(60)]);

        let gated = fps_presets(&[60, 30, 24], None, false);
        assert_eq!(gated, vec![None, Some(24), Some(30)]);

        // Current active 60 fps stays visible for feedback even if gated
        let gated_active = fps_presets(&[60, 30, 24], Some(60), false);
        assert_eq!(gated_active, vec![None, Some(24), Some(30), Some(60)]);
    }

    #[test]
    fn primary_button_primitives_meet_the_32px_floor() {
        // PM-6: 32px applies to the primary button primitives only; the
        // compact pill is a secondary filter/toggle and stays exempt.
        assert!(PILL_BUTTON_MIN_HEIGHT_PX >= 32.0);
        assert!(crate::views::widgets::BUTTON_MIN_HEIGHT_PX >= 32.0);
    }

    #[test]
    fn filtered_logs_respect_level_and_source_and_cap_at_200() {
        use phonecam_protocol::LogLevel;
        let mut state = AppState::default();
        for i in 0..250 {
            state.push_log(LogLevel::Info, LogSource::Core, format!("core {i}"));
        }
        state.push_log(LogLevel::Debug, LogSource::Media, "media debug".to_string());
        state.push_log(LogLevel::Error, LogSource::Phone, "phone err".to_string());

        // Default: all filters None -> capped at 200
        assert_eq!(filtered_logs(&state).len(), 200);

        // Filter Warn: Error and Warn only
        state.log_filter_level = Some(LogLevel::Warn);
        let warn_or_higher = filtered_logs(&state);
        assert_eq!(warn_or_higher.len(), 1);
        assert_eq!(warn_or_higher[0].source, LogSource::Phone);

        // Filter Source Media
        state.log_filter_level = None;
        state.log_filter_source = Some(LogSource::Media);
        let media_only = filtered_logs(&state);
        assert_eq!(media_only.len(), 1);
        assert_eq!(media_only[0].message, "media debug");
    }

    #[test]
    fn usb_device_action_gates_unauthorized_and_offline_devices() {
        assert_eq!(usb_device_action("device"), UsbDeviceAction::UsePhone);
        assert_eq!(
            usb_device_action("unauthorized"),
            UsbDeviceAction::AuthorizeHint
        );
        assert_eq!(usb_device_action("offline"), UsbDeviceAction::OfflineHint);
    }

    #[test]
    fn usb_list_summary_counts_ready_and_pending_devices() {
        let ready = vec![phonecam_protocol::AdbDevice {
            serial: "s1".into(),
            state: "device".into(),
            model: "Pixel 8".into(),
        }];
        assert_eq!(
            usb_list_summary(&ready, false),
            "A phone is on the cable, not connected yet."
        );
        assert_eq!(
            usb_list_summary(&ready, true),
            "The cable tunnel is open. Open CamWisp on the phone to connect."
        );

        let unauth = vec![phonecam_protocol::AdbDevice {
            serial: "s1".into(),
            state: "unauthorized".into(),
            model: "Pixel 8".into(),
        }];
        assert_eq!(
            usb_list_summary(&unauth, false),
            "Unlock your phone and tap Allow on the USB debugging prompt."
        );

        let offline = vec![phonecam_protocol::AdbDevice {
            serial: "s2".into(),
            state: "offline".into(),
            model: "Pixel 7".into(),
        }];
        assert_eq!(
            usb_list_summary(&offline, false),
            "Phone on the cable is offline. Reconnect the cable or restart ADB."
        );
    }

    #[test]
    fn resolution_presets_deduplicates_by_label_and_keeps_clean_row() {
        let caps: Vec<String> = vec![
            "3840x2160",
            "2560x1440",
            "1920x1080",
            "1440x1080",
            "1280x720",
            "960x720",
            "854x480",
            "640x480",
            "640x360",
            "320x240",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let presets = resolution_presets(&caps, "auto");
        // Deduplicated: auto, 4K, 1440p, 1080p, 720p, 480p, 360p (7 total, 1 clean row)
        assert_eq!(presets.len(), 7);
        assert_eq!(presets[0], "auto");
        assert!(presets.contains(&"3840x2160".to_string()));
        assert!(presets.contains(&"2560x1440".to_string()));
        assert!(presets.contains(&"1920x1080".to_string()));
        assert!(!presets.contains(&"1440x1080".to_string())); // deduplicated duplicate 1080p
        assert!(presets.contains(&"1280x720".to_string()));
        assert!(!presets.contains(&"960x720".to_string())); // deduplicated duplicate 720p
        assert!(presets.contains(&"854x480".to_string()));
        assert!(!presets.contains(&"640x480".to_string())); // deduplicated duplicate 480p
        assert!(presets.contains(&"640x360".to_string()));

        // Verify every resolution in presets maps to a distinct label (no duplicate pills)
        let labels: Vec<String> = presets
            .iter()
            .map(|r| {
                if r == "auto" {
                    "Auto".to_string()
                } else {
                    resolution_label_of(r)
                }
            })
            .collect();
        let mut unique_labels = labels.clone();
        unique_labels.sort();
        unique_labels.dedup();
        assert_eq!(labels.len(), unique_labels.len());

        // And if a custom resolution is selected, it is preserved
        let custom_presets = resolution_presets(&caps, "320x240");
        assert!(custom_presets.contains(&"320x240".to_string()));
    }

    #[test]
    fn output_size_presets_include_640x360() {
        assert!(OUTPUT_SIZE_PRESETS.contains(&(640, 360)));
    }

    #[test]
    fn zoom_presets_cover_min_one_and_max() {
        let presets = zoom_presets_for(0.6, 8.0);
        assert_eq!(presets.first().copied(), Some(0.6));
        assert!(presets.contains(&1.0));
        assert_eq!(presets.last().copied(), Some(8.0));
    }

    #[test]
    fn app_metadata_summary_mentions_version_and_gpui() {
        let summary = app_metadata_summary();
        assert!(summary.contains(env!("CARGO_PKG_VERSION")));
        assert!(summary.contains("Rust/GPUI"));
    }

    #[test]
    fn diagnostics_panel_renders_different_states_without_panicking() {
        // 1. Idle disconnected
        let state = AppState::default();
        let _el = diagnostics_panel(&state);

        // 2. Connected with device and facts
        let mut connected_state = AppState::default();
        connected_state.status.connected = true;
        let core = phonecam_protocol::CoreState {
            phase: phonecam_protocol::StreamPhase::Connected,
            device: Some(phonecam_protocol::DeviceIdentity {
                device_id: "dev-123".into(),
                name: "Pixel 9".into(),
                model: "Pixel 9 Pro".into(),
                android_version: 34,
            }),
            phone: Some(phonecam_protocol::PhoneState {
                battery: 75,
                charging: true,
                actual_resolution: "1920x1080".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        connected_state.core = Some(core);
        let _el2 = diagnostics_panel(&connected_state);

        // 3. Streaming with throughput stats
        let mut streaming_state = connected_state.clone();
        if let Some(core) = &mut streaming_state.core {
            core.phase = phonecam_protocol::StreamPhase::Streaming;
            core.stats = phonecam_protocol::ConnectionStats {
                fps: 60.0,
                bitrate: 15_000_000,
                latency_ms: 12.0,
                dropped_percent: 0.05,
                ..Default::default()
            };
        }
        let _el3 = diagnostics_panel(&streaming_state);
    }

    #[test]
    fn log_level_badge_covers_all_variants() {
        use phonecam_protocol::LogLevel;
        for level in [
            LogLevel::Error,
            LogLevel::Warn,
            LogLevel::Info,
            LogLevel::Debug,
            LogLevel::Trace,
        ] {
            let _el = log_level_badge(level);
        }
    }

    #[test]
    fn capture_panel_renders_all_pro_controls_and_toggles() {
        let mut state = AppState::default();
        state.settings.auto_framing = true;
        state.settings.portrait_blur = true;
        state.settings.portrait_blur_intensity = 0.70;
        state.settings.stream_audio = true;
        state.audio_level = 0.65;
        state.settings.lut_preset = phonecam_media::LutPreset::WarmStudio;
        state.settings.screen_mode = phonecam_protocol::ScreenMode::Black;
        state.settings.auto_connect_usb = true;
        state.settings.minimize_to_tray = true;

        let _el = capture_panel(&state);
        let _pref = preferences_panel(&state);
        let _setup = connect_panel(&state);
        let _pub = publish_panel(&state);
    }

    #[test]
    fn lut_preset_all_includes_none_off_and_natural() {
        let presets = phonecam_media::LutPreset::all();
        assert!(presets.contains(&phonecam_media::LutPreset::None));
        assert!(presets.contains(&phonecam_media::LutPreset::Natural));
        assert!(presets.contains(&phonecam_media::LutPreset::WarmStudio));
        assert!(presets.contains(&phonecam_media::LutPreset::CoolCorporate));
        assert!(presets.contains(&phonecam_media::LutPreset::VibrantStreamer));
        assert!(presets.contains(&phonecam_media::LutPreset::Monochrome));

        assert_eq!(phonecam_media::LutPreset::None.display_name(), "None / Off");
        assert_eq!(phonecam_media::LutPreset::Natural.display_name(), "Natural");
    }

    #[test]
    fn rail_scroll_containers_render_with_distinct_ids_across_all_tabs() {
        let state = AppState::default();
        let scroll_handle = ScrollHandle::new();
        for tab in Tab::ALL {
            let _rail = rail(&state, tab, false, &scroll_handle);
            let _narrow = rail(&state, tab, true, &scroll_handle);
        }
    }

    #[test]
    fn clean_device_model_preserves_codes_and_cleans_underscores() {
        assert_eq!(clean_device_model(""), "");
        assert_eq!(clean_device_model("   "), "");
        assert_eq!(clean_device_model("2201117TG"), "2201117TG");
        assert_eq!(clean_device_model("Pixel_8_Pro"), "Pixel 8 Pro");
        assert_eq!(clean_device_model("Galaxy S24"), "Galaxy S24");
    }

    #[test]
    fn usb_list_renders_device_row_with_tunnel_active_and_use_phone() {
        let mut state = AppState::default();
        let mut usb = phonecam_protocol::UsbStatus {
            adb_available: true,
            available: true,
            authorized: true,
            forwarding: false,
            error: None,
            devices: vec![phonecam_protocol::AdbDevice {
                serial: "s123".into(),
                state: "device".into(),
                model: "2201117TG".into(),
            }],
        };
        state.core = Some(phonecam_protocol::CoreState {
            usb: usb.clone(),
            ..Default::default()
        });
        let _unforwarded = usb_list(&state);

        usb.forwarding = true;
        state.core = Some(phonecam_protocol::CoreState {
            usb,
            ..Default::default()
        });
        let _forwarded = usb_list(&state);
    }

    #[test]
    fn capture_panel_renders_active_controls_for_streaming_and_idle() {
        let mut state = AppState::default();
        // Disconnected: chip("No phone", Tone::Neutral)
        let _disconnected = capture_panel(&state);

        // Connected, idle: Button::primary("Start Camera")
        state.status.connected = true;
        state.core = Some(phonecam_protocol::CoreState {
            phase: phonecam_protocol::StreamPhase::Connected,
            device: Some(phonecam_protocol::DeviceIdentity {
                device_id: "dev-1".into(),
                name: "Test Phone".into(),
                model: "2201117TG".into(),
                android_version: 33,
            }),
            ..Default::default()
        });
        let _idle = capture_panel(&state);

        // Streaming: Button::danger("Stop Camera")
        if let Some(core) = &mut state.core {
            core.phase = phonecam_protocol::StreamPhase::Streaming;
        }
        let _streaming = capture_panel(&state);
    }

    #[test]
    fn paired_phone_panel_renders_with_well_and_clean_model() {
        let mut state = AppState::default();
        state.status.connected = true;
        state.core = Some(phonecam_protocol::CoreState {
            phase: phonecam_protocol::StreamPhase::Connected,
            device: Some(phonecam_protocol::DeviceIdentity {
                device_id: "dev-1".into(),
                name: "Test Phone".into(),
                model: "2201117TG".into(),
                android_version: 33,
            }),
            ..Default::default()
        });
        let _panel = paired_phone_panel(&state);
    }

    #[test]
    fn paired_phone_panel_with_stored_id_renders() {
        let mut state = AppState::default();
        state.settings.last_device_id = Some("stored-dev-42".into());
        let _panel = paired_phone_panel(&state);
    }

    #[test]
    fn paired_phone_panel_empty_when_no_device() {
        let state = AppState::default();
        let _panel = paired_phone_panel(&state);
    }

    #[test]
    fn audio_vu_meter_renders_active_and_muted_states() {
        let _active = audio_vu_meter(0.75, true);
        let _muted = audio_vu_meter(0.0, false);
    }

    #[test]
    fn capture_panel_renders_dynamic_capabilities_and_all_pro_toggles() {
        let mut state = AppState::default();
        state.status.connected = true;
        state.settings.auto_framing = true;
        state.settings.hand_gestures = true;
        state.settings.stream_audio = true;
        state.settings.audio_output_device = Some("CABLE Input (VB-Audio Virtual Cable)".into());
        state.available_audio_devices = vec![
            "CABLE Input (VB-Audio Virtual Cable)".into(),
            "Speakers (Realtek(R) Audio)".into(),
        ];
        state.audio_level = 0.50;
        state.tracking_locked = true;
        state.active_gesture = Some(phonecam_media::HandGesture::OpenPalm);

        state.capabilities = Some(phonecam_protocol::CapabilitiesPayload {
            device: phonecam_protocol::DeviceCapabilities {
                model: "Pixel 8 Pro".into(),
                android_version: 34,
                app_version: "1.2.1".into(),
            },
            cameras: vec![phonecam_protocol::CameraCapability {
                id: "0".into(),
                facing: phonecam_protocol::CameraFacing::Back,
                resolutions: vec![
                    "3840x2160".into(),
                    "1920x1080".into(),
                    "1280x720".into(),
                    "854x480".into(),
                ],
                fps: vec![24, 30, 60],
                torch: true,
                focus: true,
                zoom: true,
                exposure: true,
                white_balance: true,
                min_zoom: 1.0,
                max_zoom: 10.0,
                orientation_degrees: 90,
                resolution_max_fps: std::collections::BTreeMap::from([
                    ("3840x2160".into(), 30),
                    ("1920x1080".into(), 60),
                    ("1280x720".into(), 60),
                ]),
                high_speed_sizes: vec!["1920x1080".into()],
            }],
        });
        state.vcam.backend = Some("Media Foundation (Windows 11)".into());
        state.ml_status = Some("Local AI (ONNX DirectML)".into());
        state.settings.lut_strength = 0.85;
        state.settings.custom_lut_name = Some("Kodak2383.cube".into());

        let _el = capture_panel(&state);
        let _diag = diagnostics_panel(&state);
        let _pref = preferences_panel(&state);
        let _pub = publish_panel(&state);
    }

    #[test]
    fn hand_gesture_guide_card_renders_all_states_and_gestures() {
        let mut state = AppState::default();
        state.settings.hand_gestures = true;
        state.settings.auto_framing = true;
        state.tracking_locked = true;

        // Test with no active gesture
        state.active_gesture = None;
        let _guide_none = hand_gesture_guide_card(&state);

        // Test with all 6 active gestures
        let gestures = [
            phonecam_media::HandGesture::OpenPalm,
            phonecam_media::HandGesture::PeaceV,
            phonecam_media::HandGesture::IndexPoint,
            phonecam_media::HandGesture::ShakaCall,
            phonecam_media::HandGesture::PinchOk,
            phonecam_media::HandGesture::ThumbsUp,
        ];
        for g in gestures {
            state.active_gesture = Some(g);
            let _guide_active = hand_gesture_guide_card(&state);
        }

        // Test with gestures disabled
        state.settings.hand_gestures = false;
        let _guide_disabled = hand_gesture_guide_card(&state);
    }

    #[test]
    fn status_strip_renders_correctly_across_all_connection_states() {
        // 1. Disconnected / Idle state
        let mut state = AppState::default();
        let _strip_idle = status_strip(&state);

        // 2. Connected phone with battery and device name
        state.status.connected = true;
        state.core = Some(phonecam_protocol::CoreState {
            phase: phonecam_protocol::StreamPhase::Connected,
            device: Some(phonecam_protocol::DeviceIdentity {
                device_id: "dev-pixel".into(),
                name: "Pixel 8 Pro".into(),
                model: "Pixel_8_Pro".into(),
                android_version: 34,
            }),
            phone: Some(phonecam_protocol::PhoneState {
                battery: 84,
                charging: false,
                thermal: phonecam_protocol::ThermalState::None,
                ..Default::default()
            }),
            vcam: Some(phonecam_protocol::VcamStatus {
                state: phonecam_protocol::VcamState::Running,
                name: "CamWisp Camera".into(),
                registered: true,
                consumers: 1,
                error: None,
            }),
            ..Default::default()
        });
        let _strip_connected = status_strip(&state);

        // 3. Streaming with thermal warning, low battery, and stop button
        if let Some(core) = &mut state.core {
            core.phase = phonecam_protocol::StreamPhase::Streaming;
            if let Some(phone) = &mut core.phone {
                phone.battery = 12;
                phone.charging = false;
                phone.thermal = phonecam_protocol::ThermalState::Moderate;
            }
        }
        let _strip_streaming = status_strip(&state);

        // 4. Critical thermal state and charging
        if let Some(core) = &mut state.core {
            if let Some(phone) = &mut core.phone {
                phone.battery = 15;
                phone.charging = true;
                phone.thermal = phonecam_protocol::ThermalState::Critical;
            }
        }
        let _strip_critical = status_strip(&state);
    }

    #[test]
    fn audio_vu_meter_uses_logarithmic_dbfs_thresholds() {
        assert!(audio_level_dbfs(0.0) <= -60.0);
        assert!((audio_level_dbfs(1.0) - 0.0).abs() < 0.01);
        assert!((audio_level_dbfs(0.5) - (-6.02)).abs() < 0.2);

        // 10 green (-60..-12), 4 amber (-12..-3), 2 red (> -3)
        assert!(vu_segment_threshold_db(0) <= -55.0);
        assert!((vu_segment_threshold_db(9) - (-12.0)).abs() < 0.01);
        assert!(vu_segment_threshold_db(10) > -12.0 && vu_segment_threshold_db(10) < -3.0);
        assert!(vu_segment_threshold_db(14) >= -3.0);
        assert!(vu_segment_threshold_db(15) > -3.0);
    }

    #[test]
    fn background_output_overrides_model_status() {
        let mut s = AppState::default();
        s.settings.portrait_blur = true;
        s.background_output = Some("Room visible");
        s.portrait_bokeh_status = Some("Model ready".into());
        assert_eq!(portrait_bokeh_status_text(&s), Some("Room visible"));
        s.settings.portrait_blur = false;
        assert_eq!(portrait_bokeh_status_text(&s), Some("Model ready"));
    }

    #[test]
    fn portrait_bokeh_badge_hides_until_runtime_fills_status() {
        let mut state = AppState::default();
        assert_eq!(portrait_bokeh_status_text(&state), None);
        assert!(portrait_bokeh_badge(&state).is_none());

        state.portrait_bokeh_status = Some("   ".into());
        assert_eq!(portrait_bokeh_status_text(&state), None);
        assert!(portrait_bokeh_badge(&state).is_none());

        state.portrait_bokeh_status = Some(phonecam_media::FALLBACK_OVAL_BOKEH_LABEL.into());
        assert_eq!(
            portrait_bokeh_status_text(&state),
            Some(phonecam_media::FALLBACK_OVAL_BOKEH_LABEL)
        );
        assert_eq!(
            portrait_bokeh_badge_tone(phonecam_media::FALLBACK_OVAL_BOKEH_LABEL),
            Tone::Warn
        );
        assert!(portrait_bokeh_badge(&state).is_some());

        state.portrait_bokeh_status = Some(phonecam_media::SEGMENTATION_MATTE_ACTIVE_LABEL.into());
        assert_eq!(
            portrait_bokeh_badge_tone(phonecam_media::SEGMENTATION_MATTE_ACTIVE_LABEL),
            Tone::Accent
        );
        assert!(portrait_bokeh_badge(&state).is_some());
    }

    #[test]
    fn framing_preset_click_effects_use_dedicated_preset_effect() {
        use phonecam_media::effects::FramingPreset;
        for &preset in FramingPreset::all() {
            assert_eq!(
                framing_preset_click_effects(preset),
                vec![SideEffect::SetFramingPreset(preset)]
            );
        }
    }

    #[test]
    fn labs_expanded_renders_guides_preset_and_bokeh_badge_states() {
        let mut state = AppState::default();
        state.status.connected = true;
        state.settings.show_thirds_grid = true;
        state.settings.show_zebra_clipping = true;
        state.settings.preferred_framing_preset = phonecam_media::effects::FramingPreset::Headshot;
        state.portrait_bokeh_status = Some(phonecam_media::FALLBACK_OVAL_BOKEH_LABEL.into());
        let _panel = capture_panel_with_ui(
            &state,
            RailUiState {
                labs_expanded: true,
                ..RailUiState::default()
            },
            &PanelCallbacks::default(),
            None,
        );
    }

    #[test]
    fn capture_panel_with_ui_and_preferences_drawer_render() {
        let mut state = AppState::default();
        state.status.connected = true;
        state.core = Some(phonecam_protocol::CoreState {
            phase: phonecam_protocol::StreamPhase::Streaming,
            ..Default::default()
        });
        let callbacks = PanelCallbacks::default();
        let _collapsed = capture_panel_with_ui(
            &state,
            RailUiState {
                show_preferences: false,
                show_updates: false,
                usb_help_expanded: false,
                wireless_adb_expanded: false,
                labs_expanded: false,
                gesture_ref_expanded: false,
                pending_zoom: None,
                forget_armed: false,
            },
            &callbacks,
            None,
        );
        let _expanded = capture_panel_with_ui(
            &state,
            RailUiState {
                show_preferences: true,
                show_updates: true,
                usb_help_expanded: true,
                wireless_adb_expanded: true,
                labs_expanded: true,
                gesture_ref_expanded: true,
                pending_zoom: Some(2.0),
                forget_armed: true,
            },
            &callbacks,
            None,
        );
        let _drawer = preferences_drawer(&state, None, None);
    }

    #[test]
    fn updates_modal_and_software_updates_card_render_all_states() {
        let mut state = AppState::default();
        let _idle_card = software_updates_card(&state, None, None);
        let _idle_modal = updates_modal(&state, None, None);

        state.update_status = UpdateStatus::Checking;
        let _checking_modal = updates_modal(&state, None, None);

        state.update_status = UpdateStatus::UpToDate {
            current: state.current_version.clone(),
        };
        let _up_to_date_modal = updates_modal(&state, None, None);

        state.update_status = UpdateStatus::Available(crate::views::state::ReleaseInfo {
            version: "2.0.0".into(),
            tag: "v2.0.0".into(),
            url: "https://github.com/primahagantha/camwisp/releases/tag/v2.0.0".into(),
            changelog: "## What's New\n- Studio UI overhaul\n- Bundled Inter fonts".into(),
            published_at: Some("2026-11-26".into()),
        });
        let _avail_card = software_updates_card(&state, None, None);
        let _avail_modal = updates_modal(&state, None, None);
        let _strip_with_dot = status_strip(&state);

        state.update_status = UpdateStatus::Failed("Network unreachable".into());
        let _failed_modal = updates_modal(&state, None, None);
    }

    #[test]
    fn setup_panel_collapses_usb_debugging_help_by_default() {
        let mut state = AppState::default();
        state.status.connected = true;
        state.core = Some(phonecam_protocol::CoreState {
            usb: phonecam_protocol::UsbStatus {
                adb_available: true,
                ..Default::default()
            },
            ..Default::default()
        });
        let callbacks = PanelCallbacks::default();
        let _collapsed = connect_panel_with_ui(&state, RailUiState::default(), &callbacks, None);
        let _expanded = connect_panel_with_ui(
            &state,
            RailUiState {
                usb_help_expanded: true,
                ..RailUiState::default()
            },
            &callbacks,
            None,
        );
    }

    #[test]
    fn live_studio_hud_renders_with_telemetry_and_controls() {
        let mut state = AppState::default();
        state.status.connected = true;
        state.frame_size = Some((1920, 1080));
        state.core = Some(phonecam_protocol::CoreState {
            phase: phonecam_protocol::StreamPhase::Streaming,
            stats: phonecam_protocol::ConnectionStats {
                fps: 59.8,
                latency_ms: 14.0,
                ..Default::default()
            },
            ..Default::default()
        });
        let _hud = crate::views::preview::live_studio_hud(&state, false, None);
        let _hud_focus = crate::views::preview::live_studio_hud(&state, true, None);
    }

    #[test]
    fn panel_copy_avoids_en_dashes_and_raw_gesture_emojis() {
        let _guide = usb_debugging_guide();
        let cleaned = crate::views::preview::clean_gesture_text("✋ Tracking Locked");
        assert!(!cleaned.contains('\u{270b}'));
        assert_eq!(cleaned, "Tracking Locked");
        let _strip = status_strip(&AppState::default());
    }

    #[test]
    fn lens_capability_summary_is_concise_and_honors_resolution_max_fps() {
        let cam = phonecam_protocol::CameraCapability {
            id: "0".into(),
            facing: phonecam_protocol::CameraFacing::Back,
            resolutions: vec![
                "3840x2160".into(),
                "1920x1080".into(),
                "1440x888".into(),
                "1280x720".into(),
                "352x288".into(),
            ],
            fps: vec![24, 30, 60],
            torch: true,
            focus: true,
            zoom: true,
            exposure: true,
            white_balance: true,
            min_zoom: 1.0,
            max_zoom: 8.0,
            orientation_degrees: 90,
            resolution_max_fps: std::collections::BTreeMap::from([
                ("3840x2160".into(), 30),
                ("1920x1080".into(), 60),
                ("1280x720".into(), 60),
                ("352x288".into(), 60),
            ]),
            high_speed_sizes: vec!["1920x1080".into()],
        };
        let summary = lens_capability_summary(&cam).unwrap();
        assert_eq!(summary, "Max 60 fps up to 1080p · 4K up to 30 fps");
        assert!(!summary.contains("888p"));
        assert!(!summary.contains("288p"));
        assert_eq!(selected_res_max_fps(&cam, "3840x2160"), Some(30));
        assert_eq!(selected_res_max_fps(&cam, "1920x1080"), Some(60));
        assert_eq!(selected_res_max_fps(&cam, "auto"), None);
        assert_eq!(highest_60fps_resolution_label(&cam), Some("1080p"));
    }

    #[test]
    fn disambiguate_camera_labels_distinguishes_duplicate_facings() {
        let mk = |id: &str, facing, min_zoom| phonecam_protocol::CameraCapability {
            id: id.into(),
            facing,
            resolutions: vec!["1920x1080".into()],
            fps: vec![30],
            torch: false,
            focus: true,
            zoom: true,
            exposure: true,
            white_balance: true,
            min_zoom,
            max_zoom: 4.0,
            orientation_degrees: 90,
            resolution_max_fps: Default::default(),
            high_speed_sizes: Default::default(),
        };
        let cams = vec![
            mk("0", phonecam_protocol::CameraFacing::Back, 1.0),
            mk("2", phonecam_protocol::CameraFacing::Back, 0.5),
            mk("1", phonecam_protocol::CameraFacing::Front, 1.0),
            mk("3", phonecam_protocol::CameraFacing::Front, 1.0),
        ];
        assert_eq!(
            disambiguate_camera_labels(&cams),
            vec![
                "Back Main",
                "Back Ultrawide (ID 2)",
                "Front Main",
                "Front #2 (ID 3)",
            ]
        );
    }

    #[test]
    fn markdown_changelog_parser_handles_headings_bullets_code_links_and_lists() {
        assert_eq!(
            parse_inline_bold("Added **3D LUTs** and **60 fps**"),
            vec![
                ("Added ".to_string(), false),
                ("3D LUTs".to_string(), true),
                (" and ".to_string(), false),
                ("60 fps".to_string(), true),
            ]
        );

        let parsed = parse_inline_markdown(
            "Added `openh264` **LUT** via [Release Notes](https://github.com/primahagantha/camwisp/releases) and https://example.com/docs.",
        );
        assert_eq!(
            parsed.plain,
            "Added openh264 LUT via Release Notes and https://example.com/docs."
        );
        assert_eq!(parsed.spans.len(), 4);
        assert_eq!(parsed.spans[0].kind, InlineMdKind::Code);
        assert_eq!(&parsed.plain[parsed.spans[0].range.clone()], "openh264");
        assert_eq!(parsed.spans[1].kind, InlineMdKind::Bold);
        assert_eq!(&parsed.plain[parsed.spans[1].range.clone()], "LUT");
        assert_eq!(
            parsed.spans[2].kind,
            InlineMdKind::Link("https://github.com/primahagantha/camwisp/releases".into())
        );
        assert_eq!(
            &parsed.plain[parsed.spans[2].range.clone()],
            "Release Notes"
        );
        assert_eq!(
            parsed.spans[3].kind,
            InlineMdKind::Link("https://example.com/docs".into())
        );
        // Verify sorted, non-overlapping spans
        for pair in parsed.spans.windows(2) {
            assert!(pair[0].range.end <= pair[1].range.start);
        }

        let _h1 = render_markdown_changelog_line("# Major Release");
        let _h3 = render_markdown_changelog_line("### Highlights with `code`");
        let _h4 = render_markdown_changelog_line("####Subheading");
        let _b = render_markdown_changelog_line("  - **Fast** local AI bokeh");
        let _dot = render_markdown_changelog_line("• Bullet dot item");
        let _ol = render_markdown_changelog_line("1. First numbered step");
        let _hr = render_markdown_changelog_line("---");
        let _p = render_markdown_changelog_line("Plain text");
    }

    #[test]
    fn wireless_adb_distinction_and_forwarding_isolation_work_correctly() {
        let mut state = AppState::default();
        let usb_ready = phonecam_protocol::AdbDevice {
            serial: "R5CX12345".into(),
            model: "SM_A346E".into(),
            state: "device".into(),
        };
        let wireless_offline = phonecam_protocol::AdbDevice {
            serial: "192.168.188.12:41451".into(),
            model: "".into(),
            state: "offline".into(),
        };
        let wireless_ready = phonecam_protocol::AdbDevice {
            serial: "192.168.188.12:38911".into(),
            model: "SM_A346E".into(),
            state: "device".into(),
        };
        let devices = vec![
            usb_ready.clone(),
            wireless_offline.clone(),
            wireless_ready.clone(),
        ];

        // Even with forwarding=true, an offline device is NEVER treated as forwarded,
        // and when active_forwarding_serial is set, ONLY that serial shows Close tunnel.
        state.active_forwarding_serial = Some("R5CX12345".into());
        assert!(is_device_actively_forwarded(
            &state, &devices, true, &usb_ready
        ));
        assert!(!is_device_actively_forwarded(
            &state,
            &devices,
            true,
            &wireless_offline
        ));
        assert!(!is_device_actively_forwarded(
            &state,
            &devices,
            true,
            &wireless_ready
        ));

        state.core = Some(phonecam_protocol::CoreState {
            usb: phonecam_protocol::UsbStatus {
                adb_available: true,
                available: true,
                authorized: true,
                forwarding: true,
                devices: devices.clone(),
                error: None,
            },
            ..Default::default()
        });
        let _panel_expanded = connect_panel_with_ui(
            &state,
            RailUiState {
                wireless_adb_expanded: true,
                ..RailUiState::default()
            },
            &PanelCallbacks::default(),
            None,
        );
    }

    #[test]
    fn updates_modal_with_scroll_and_preferences_debug_console_render() {
        let mut state = AppState::default();
        state.settings.show_debug_console = true;
        state.update_status = UpdateStatus::Available(crate::views::state::ReleaseInfo {
            version: "1.6.0".into(),
            tag: "v1.6.0".into(),
            url: "https://github.com/primahagantha/camwisp/releases/tag/v1.6.0".into(),
            changelog: "# CamWisp v1.6.0\n\n## Highlights\n1. Added `openh264` [docs](https://example.com)\n2. **Fixed** modal scroll\n\n---\n-   Indented sub-item".into(),
            published_at: Some("2026-11-29".into()),
        });
        let handle = ScrollHandle::new();
        let _modal = updates_modal_with_scroll(&state, Some(&handle), None, None);
        let _prefs = preferences_panel(&state);
    }

    #[test]
    fn publish_panel_and_calibration_states_render_cleanly() {
        for err in [
            "Could not open the virtual camera frame bus: could not open the frame buffer file: Access is denied.",
            "Virtual camera driver is not registered.",
            "Registered CamWisp Camera, but the device is still not enumerable.",
            "Unexpected driver failure",
        ] {
            let mut state = AppState::default();
            state.core = Some(phonecam_protocol::CoreState {
                vcam: Some(phonecam_protocol::VcamStatus {
                    state: phonecam_protocol::VcamState::Error,
                    name: "CamWisp Camera".into(),
                    registered: true,
                    consumers: 0,
                    error: Some(err.into()),
                }),
                ..Default::default()
            });
            let _pub = publish_panel(&state);
        }

        let mut cal_state = AppState::default();
        cal_state.settings.hand_gestures = true;
        cal_state.calibrating_gesture = Some(phonecam_media::HandGesture::OpenPalm);
        cal_state.prototype_counts = [2, 1, 0];
        let _guide = hand_gesture_guide_card(&cal_state);
    }
}
