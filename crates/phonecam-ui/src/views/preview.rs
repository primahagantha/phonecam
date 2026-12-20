//! The preview stage: the picture, the pairing code, and the telemetry.
//!
//! Three things in here are deliberate and look like omissions:
//!
//! * **The code renders at 264px in the stage, not in the rail.** It is the only
//!   asset a second device has to *read*, and at sidebar size it was a
//!   business-card thumbnail while 65% of the window showed nothing.
//! * **The empty aperture is the true output aspect**, not a fixed 16:9, so the
//!   frame the user sees is the frame other apps receive.
//! * **The output size is stated only once a phone is present**, because on an
//!   unpaired screen it asserted a stream that did not exist.
//!
//! The picture itself is drawn by the window's own image view, which owns one
//! image handle for the lifetime of the window. That is the GPUI equivalent of
//! the shipped "exactly one canvas, never remounted" rule: a preview that swaps
//! its target paints into a detached surface and shows nothing while the core
//! decodes happily.

use gpui::prelude::*;
use gpui::{div, px, AnyElement, IntoElement};

use crate::theme::{Fonts, Radius, Space, Status, Text, Tone, Type, EMPTY_VALUE, SHELL};
use crate::views::effects::{push_effect, SideEffect};
use crate::views::state::AppState;
use crate::views::widgets::{chip, numeric_font, Button, FocusContext};

/// What the stage should draw.
#[derive(Debug, Clone, PartialEq)]
pub enum StageContent {
    /// The live picture.
    Picture,
    /// The pairing code, at hero size.
    Pairing {
        payload: String,
        expires_in_ms: Option<i64>,
        expired: bool,
        /// One entry per reachable network, so the user can pick the one their
        /// phone is on. Picking wrong is the most common reason a scan appears
        /// to do nothing.
        networks: Vec<String>,
        selected: usize,
        no_phone_broadcasting: bool,
    },
    /// Nothing yet: the aperture and the next step.
    Empty {
        title: String,
        body: String,
        action: EmptyAction,
        /// Shown only when a phone is present.
        output_note: Option<String>,
    },
}

/// The one primary control of the empty state.
#[derive(Debug, Clone, PartialEq)]
pub enum EmptyAction {
    WaitingForService,
    StartStreaming {
        enabled: bool,
        title: Option<String>,
    },
    ShowPairingCode {
        remembered: bool,
    },
}

/// Decides what the stage draws.
///
/// Pairing yields to any problem state: while a code is on screen there is
/// nothing else the user can usefully do, but it must not cover a reconnecting
/// session — the old build showed a scannable code over a dropping phone and
/// hid the sentence explaining it.
pub fn stage_content(state: &AppState, pairing_selected: usize) -> StageContent {
    let streaming = state.is_streaming();
    if streaming {
        return StageContent::Picture;
    }

    let has_device = state.has_device();
    let summary = state.status_summary();
    let pairing = state.core.as_ref().map(|c| &c.pairing);
    let pairing_open =
        pairing.map(|p| p.open).unwrap_or(false) && !summary.attention && !has_device;

    if pairing_open {
        let expires_at = pairing.and_then(|p| p.expires_at);
        let now = crate::views::state::now_ms();
        let expires_in_ms = expires_at.map(|at| (at - now).max(0));
        let expired = expires_in_ms.map(|ms| ms <= 0).unwrap_or(false);
        let payloads = pairing.map(|p| p.qr_payloads.clone()).unwrap_or_default();
        let hosts: Vec<String> = payloads
            .iter()
            .map(|p| network_host(p).unwrap_or_else(|| "Network".to_string()))
            .collect();
        let selected = if payloads.is_empty() {
            0
        } else {
            pairing_selected.min(payloads.len() - 1)
        };
        let payload = payloads.get(selected).cloned().unwrap_or_default();
        let nearby_empty = state
            .core
            .as_ref()
            .map(|c| c.nearby_phones.is_empty())
            .unwrap_or(true);

        return StageContent::Pairing {
            payload,
            expires_in_ms,
            expired,
            networks: hosts,
            selected,
            no_phone_broadcasting: nearby_empty,
        };
    }

    let connected = state.status.connected;
    let has_device = state.has_device();

    let title = if !connected {
        "Starting PhoneCam"
    } else if state.phase() == "reconnecting" {
        "Reconnecting to your phone"
    } else if has_device {
        "Ready to stream"
    } else {
        "Pair a phone to begin"
    };

    let body = if !connected {
        "Starting local PhoneCam service. This usually takes a moment."
    } else if state.phase() == "reconnecting" {
        "Your virtual camera holds the last frame while PhoneCam reconnects."
    } else if has_device {
        "Your phone is connected and ready to stream."
    } else {
        "Scan the QR code with PhoneCam on your phone, or plug in a USB cable."
    };

    let action = if !connected {
        EmptyAction::WaitingForService
    } else if has_device {
        EmptyAction::StartStreaming {
            enabled: connected,
            title: (!connected)
                .then(|| "The PhoneCam service is not connected".to_string())
                .or_else(|| (!has_device).then(|| "No phone is connected".to_string())),
        }
    } else {
        EmptyAction::ShowPairingCode {
            remembered: state.settings.last_device_id.is_some(),
        }
    };

    let output_note = has_device.then(|| {
        let mut note = format!(
            "{} x {}",
            state.settings.output_width, state.settings.output_height
        );
        if state.settings.output_mirror {
            note.push_str(" · mirrored");
        }
        if state.settings.output_rotation != 0 {
            note.push_str(&format!(" · {}°", state.settings.output_rotation));
        }
        note
    });

    StageContent::Empty {
        title: title.into(),
        body: body.into(),
        action,
        output_note,
    }
}

// --- Portrait-aware main preview + PiP (F-6, display-only) ---
//
// DISPLAY-ONLY: nothing here touches the frame sent to the virtual camera.
// The framebus feed OBS/Zoom receive is unchanged; only how this local
// preview draws the already-decoded frame changes. Both the main picture
// and the PiP inset draw the *same* `Arc<gpui::RenderImage>` texture, so
// there is no second decode (single-decode invariant). No browser/MJPEG
// server is involved (single native process, no loopback servers).

/// Aspect ratio the portrait main picture is centre-cropped to: 16:9.
pub(crate) const PREVIEW_TARGET_ASPECT: f32 = 16.0 / 9.0;

/// Sources within this relative distance of the target already count as
/// "matches the target" and keep the pre-existing fast path (no crop, no PiP).
const PREVIEW_TARGET_TOLERANCE: f32 = 0.01;

/// A centre crop of the source frame, in source pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CenterCrop {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Centre crop that brings a narrower-than-target source to the 16:9 target
/// without stretching: full source width, height trimmed symmetrically.
///
/// Returns `None` (the fast path: draw exactly as before, no PiP) when the
/// source is zero-sized or its aspect already matches/exceeds the target
/// within [`PREVIEW_TARGET_TOLERANCE`]. Decision is purely from the actual
/// frame dimensions already flowing to the preview; no new state is read.
pub(crate) fn portrait_center_crop(src_w: u32, src_h: u32) -> Option<CenterCrop> {
    if src_w == 0 || src_h == 0 {
        return None;
    }
    let src_aspect = src_w as f32 / src_h as f32;
    if src_aspect >= PREVIEW_TARGET_ASPECT * (1.0 - PREVIEW_TARGET_TOLERANCE) {
        return None;
    }
    // Integer form of `src_w / PREVIEW_TARGET_ASPECT`, clamped to the source.
    let height = ((src_w as u64 * 9) / 16).min(src_h as u64) as u32;
    if height == 0 {
        return None;
    }
    Some(CenterCrop {
        x: 0,
        y: (src_h - height) / 2,
        width: src_w,
        height,
    })
}

/// PiP inset size as `(width_frac, height_frac)` of the 16:9 main box.
///
/// The inset keeps the full source aspect, so its box aspect equals the
/// source aspect: `width_frac * TARGET / height_frac == src_aspect`.
/// Width is capped by `PIP_WIDTH_FRAC` of the main box and height by
/// `PIP_MAX_HEIGHT_FRAC`, whichever binds first. `None` exactly when
/// [`portrait_center_crop`] is `None` (single decision source).
pub(crate) const PIP_WIDTH_FRAC: f32 = 0.22;
pub(crate) const PIP_MAX_HEIGHT_FRAC: f32 = 0.42;

pub(crate) fn pip_rect_frac(src_w: u32, src_h: u32) -> Option<(f32, f32)> {
    portrait_center_crop(src_w, src_h)?;
    let src_aspect = src_w as f32 / src_h as f32;
    if !src_aspect.is_finite() || src_aspect <= 0.0 {
        return None;
    }
    let mut width_frac = PIP_WIDTH_FRAC;
    let mut height_frac = width_frac * PREVIEW_TARGET_ASPECT / src_aspect;
    if height_frac > PIP_MAX_HEIGHT_FRAC {
        height_frac = PIP_MAX_HEIGHT_FRAC;
        width_frac = height_frac * src_aspect / PREVIEW_TARGET_ASPECT;
    }
    Some((width_frac, height_frac))
}

/// Draws the live picture for the stage from the frame texture already
/// installed on the view.
///
/// * Source already at/above the 16:9 target (or unknown size): the exact
///   pre-existing drawing — full frame, `ObjectFit::Contain`, no overlay.
/// * Narrower (portrait) source: the main picture is centre-cropped to
///   16:9 and a bottom-right PiP inset re-draws the same texture `Contain`,
///   i.e. the full frame, at a small proportional size.
///
/// The crop itself is GPUI's `ObjectFit::Cover`, which centres the scaled
/// image in its bounds (cropping the overflow symmetrically) — the same
/// centre crop [`portrait_center_crop`] computes, with no buffer copy or
/// offset arithmetic in our code. The bounds are pinned to 16:9 via the
/// style's `aspect_ratio` so the crop ratio is the target, not whatever
/// shape the window happens to be.
pub fn portrait_aware_picture(
    image: std::sync::Arc<gpui::RenderImage>,
    src_w: u32,
    src_h: u32,
) -> AnyElement {
    portrait_aware_picture_with_eco(image, src_w, src_h, false)
}

/// Renders the preview picture, skipping the second PiP backdrop draw when `eco_mode` is enabled.
pub fn portrait_aware_picture_with_eco(
    image: std::sync::Arc<gpui::RenderImage>,
    src_w: u32,
    src_h: u32,
    eco_mode: bool,
) -> AnyElement {
    if eco_mode {
        return div()
            .flex_1()
            .min_h(px(0.0))
            .child(
                gpui::img(image)
                    .w_full()
                    .h_full()
                    .object_fit(gpui::ObjectFit::Contain),
            )
            .into_any_element();
    }
    let Some((pip_w, pip_h)) = pip_rect_frac(src_w, src_h) else {
        // Fast path, unchanged from before this feature.
        return div()
            .flex_1()
            .min_h(px(0.0))
            .child(
                gpui::img(image)
                    .w_full()
                    .h_full()
                    .object_fit(gpui::ObjectFit::Contain),
            )
            .into_any_element();
    };

    let main_img = gpui::img(image.clone())
        .w_full()
        .h_full()
        .object_fit(gpui::ObjectFit::Cover);
    let pip_img = gpui::img(image)
        .w_full()
        .h_full()
        .object_fit(gpui::ObjectFit::Contain);

    let mut main_box = div()
        .relative()
        .w_full()
        .max_w_full()
        .max_h_full()
        .rounded(px(Radius::LG))
        .overflow_hidden()
        .child(main_img);
    main_box.style().aspect_ratio = Some(PREVIEW_TARGET_ASPECT);

    let pip = div()
        .absolute()
        .right(px(12.0))
        .bottom(px(12.0))
        .w(gpui::relative(pip_w))
        .h(gpui::relative(pip_h))
        .rounded(px(Radius::SM))
        .border_1()
        .border_color(SHELL.border)
        .bg(SHELL.stage)
        .overflow_hidden()
        .child(pip_img);

    div()
        .flex()
        .flex_1()
        .min_h(px(0.0))
        .min_w(px(0.0))
        .items_center()
        .justify_center()
        .child(main_box.child(pip))
        .into_any_element()
}

/// Pulls `host` out of a QR payload without trusting its shape.
fn network_host(payload: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(payload).ok()?;
    value.get("host")?.as_str().map(|s| s.to_string())
}

/// Renders the stage chrome around the empty state.
pub fn stage_frame(content: &StageContent) -> AnyElement {
    stage_frame_with_focus(content, None)
}

/// Renders the stage chrome around the empty state with optional keyboard focus tracking.
pub fn stage_frame_with_focus(
    content: &StageContent,
    focus: Option<&mut FocusContext<'_>>,
) -> AnyElement {
    let inner: AnyElement = match content {
        StageContent::Pairing { .. } => div().into_any_element(),
        StageContent::Empty { .. } => empty_body(content, focus),
        StageContent::Picture => div().into_any_element(),
    };

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .items_center()
        .justify_center()
        .rounded(px(Radius::LG))
        .border_1()
        .border_color(SHELL.border)
        .bg(SHELL.stage)
        .p(px(20.0))
        .child(inner)
        .into_any_element()
}

/// The pairing stage, with the code already rendered.
pub fn pairing_stage(
    content: &StageContent,
    qr: Option<&std::sync::Arc<gpui::RenderImage>>,
) -> AnyElement {
    pairing_stage_with_context(content, qr, 840.0, None)
}

/// Responsive, scrollable pairing stage with viewport height awareness and focus tracking.
pub fn pairing_stage_with_context(
    content: &StageContent,
    qr: Option<&std::sync::Arc<gpui::RenderImage>>,
    viewport_height: f32,
    mut focus: Option<&mut FocusContext<'_>>,
) -> AnyElement {
    let StageContent::Pairing {
        payload,
        expires_in_ms,
        expired,
        networks,
        selected,
        no_phone_broadcasting,
    } = content
    else {
        return div().into_any_element();
    };

    let title = if *expired {
        "Pairing code expired"
    } else {
        "Scan QR code with PhoneCam"
    };
    let sub = if *expired {
        "Codes work once and last five minutes.".to_string()
    } else {
        match expires_in_ms {
            Some(ms) => {
                format!(
                    "Single-use code · expires in {}",
                    crate::views::state::format_duration(*ms)
                )
            }
            None => "Single-use code".to_string(),
        }
    };

    let qr_display_size = if viewport_height < 740.0 {
        200.0
    } else {
        248.0
    };

    let code: AnyElement = match qr {
        Some(image) => div()
            .mt(px(Space::PAD))
            .rounded(px(Radius::MD))
            .bg(gpui::rgb(0xf8fafc))
            .p(px(Space::XL))
            .child(
                gpui::img(image.clone())
                    .w(px(qr_display_size))
                    .h(px(qr_display_size)),
            )
            .into_any_element(),
        None => div()
            .mt(px(Space::PAD))
            .w(px(qr_display_size))
            .h(px(qr_display_size))
            .rounded(px(Radius::MD))
            .bg(SHELL.recessed)
            .into_any_element(),
    };

    let mut card = div()
        .w_full()
        .max_w(px(420.0))
        .my_auto()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .items_center()
        .rounded(px(Radius::LG))
        .border_1()
        .border_color(SHELL.border)
        .bg(SHELL.panel)
        .p(px(24.0))
        .child(
            div()
                .font(Fonts::display())
                .text_size(px(Type::STATUS))
                .line_height(px(26.0))
                .text_center()
                .text_color(Text::PRIMARY)
                .child(title),
        )
        .child(
            div()
                .mt(px(Space::MD))
                .font(numeric_font(Fonts::MONO))
                .text_size(px(Type::XS))
                .text_color(Text::MUTED)
                .child(sub),
        )
        .child(code);

    if networks.len() > 1 {
        card = card
            .child(
                div()
                    .mt(px(Space::PAD))
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .justify_center()
                    .gap(px(Space::MD))
                    .children(networks.iter().enumerate().map(|(index, host)| {
                        let key = format!("pairing-net-{index}");
                        let mut net_el = div()
                            .id(gpui::ElementId::Name(gpui::SharedString::from(key.clone())))
                            .key_context("Control")
                            .rounded(px(Radius::SM))
                            .border_1()
                            .border_color(gpui::transparent_black())
                            .focus(|s| s.border_color(crate::theme::Accent::HOVER))
                            .cursor_pointer()
                            .on_click(move |_event, _window, _cx| {
                                crate::views::effects::push_effect(
                                    crate::views::effects::SideEffect::SelectPairingNetwork(index),
                                );
                            })
                            .on_key_down(move |ev, _window, cx| {
                                if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                                    crate::views::effects::push_effect(
                                        crate::views::effects::SideEffect::SelectPairingNetwork(
                                            index,
                                        ),
                                    );
                                    cx.stop_propagation();
                                }
                            })
                            .child(chip(
                                host.clone(),
                                if index == *selected {
                                    Tone::Accent
                                } else {
                                    Tone::Neutral
                                },
                            ));
                        if let Some(ctx) = focus.as_deref_mut() {
                            let (handle, idx) = ctx.acquire(&key);
                            net_el = net_el.track_focus(&handle).tab_index(idx);
                        }
                        net_el.into_any_element()
                    })),
            )
            .child(
                div()
                    .mt(px(Space::LG))
                    .font(Fonts::sans())
                    .text_size(px(Type::XS))
                    .line_height(px(Type::LINE_XS))
                    .text_center()
                    .text_color(Text::MUTED)
                    .child("Multiple networks detected. Select the Wi-Fi your phone is on."),
            );
    }

    if !expired && *no_phone_broadcasting {
        card = card.child(
            div()
                .mt(px(Space::PAD))
                .w_full()
                .child(crate::views::widgets::tinted_box(
                    Tone::Warn,
                    vec![div()
                        .font(Fonts::sans())
                        .text_size(px(Type::XS))
                        .line_height(px(Type::LINE_XS))
                        .text_color(Status::WARN)
                        .child("No phone is broadcasting on this network yet. Open PhoneCam on your phone and confirm both devices share the same Wi-Fi.")
                        .into_any_element()],
                )),
        );
    }

    let copy_btn = (!*expired && !payload.is_empty()).then(|| {
        Button::new("Copy Pairing Code")
            .id("pairing-copy-code")
            .focus_with(focus.as_deref_mut(), "pairing-copy-code")
            .on_click(|_window, _cx| {
                crate::views::effects::push_effect(
                    crate::views::effects::SideEffect::CopyPairingPayload,
                )
            })
            .into_any_element()
    });

    let primary_btn = if *expired {
        Button::primary("Show New Code")
            .id("pairing-new-code")
            .focus_with(focus.as_deref_mut(), "pairing-new-code")
            .on_click(|_window, _cx| {
                crate::views::effects::push_effect(crate::views::effects::SideEffect::ArmPairing)
            })
            .into_any_element()
    } else {
        Button::new("Cancel")
            .id("pairing-cancel")
            .focus_with(focus, "pairing-cancel")
            .on_click(|_window, _cx| {
                crate::views::effects::push_effect(crate::views::effects::SideEffect::DisarmPairing)
            })
            .into_any_element()
    };

    card = card.child(
        div()
            .mt(px(Space::SECTION))
            .flex()
            .flex_row()
            .flex_wrap()
            .justify_center()
            .gap(px(Space::LG))
            .children(copy_btn)
            .child(primary_btn),
    );

    div()
        .id("pairing-stage-scroll")
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.0))
        .min_w(px(0.0))
        .overflow_y_scroll()
        .items_center()
        .rounded(px(Radius::LG))
        .border_1()
        .border_color(SHELL.border)
        .bg(SHELL.stage)
        .p(px(20.0))
        .child(card)
        .into_any_element()
}

fn empty_body(content: &StageContent, mut focus: Option<&mut FocusContext<'_>>) -> AnyElement {
    let StageContent::Empty {
        title,
        body,
        action,
        output_note,
    } = content
    else {
        return div().into_any_element();
    };

    let action_element: AnyElement = match action {
        EmptyAction::WaitingForService => div()
            .mt(px(Space::SECTION))
            .child(chip("Waiting for local service", Tone::Warn))
            .into_any_element(),
        EmptyAction::StartStreaming { enabled, .. } => div()
            .mt(px(Space::SECTION))
            .flex()
            .flex_row()
            .flex_wrap()
            .justify_center()
            .gap(px(Space::LG))
            .child(
                Button::primary("Start Streaming")
                    .id("stage-start-stream")
                    .focus_with(focus.as_deref_mut(), "stage-start-stream")
                    .disabled(!enabled)
                    .on_click(|_window, _cx| push_effect(SideEffect::StartStream))
                    .into_any_element(),
            )
            .child(
                Button::new("Pair Another Phone")
                    .id("stage-pair-another")
                    .focus_with(focus.as_deref_mut(), "stage-pair-another")
                    .on_click(|_window, _cx| push_effect(SideEffect::ArmPairing))
                    .into_any_element(),
            )
            .into_any_element(),
        EmptyAction::ShowPairingCode { remembered } => div()
            .mt(px(Space::SECTION))
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(Space::PAD))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .justify_center()
                    .gap(px(Space::LG))
                    .child(
                        Button::primary("Show QR Pairing Code")
                            .id("stage-show-pairing")
                            .focus_with(focus.as_deref_mut(), "stage-show-pairing")
                            .on_click(|_window, _cx| push_effect(SideEffect::ArmPairing))
                            .into_any_element(),
                    )
                    .child(
                        Button::new("Connect via USB")
                            .id("stage-connect-usb")
                            .focus_with(focus, "stage-connect-usb")
                            .on_click(|_window, _cx| push_effect(SideEffect::ConnectUsb(None)))
                            .into_any_element(),
                    ),
            )
            .child(
                div()
                    .font(Fonts::sans())
                    .text_size(px(Type::XS))
                    .line_height(px(Type::LINE_XS))
                    .text_center()
                    .text_color(Text::MUTED)
                    .child(if *remembered {
                        "This PC remembers your phone. Open PhoneCam on it to reconnect automatically."
                    } else {
                        "Once connected, pick \"PhoneCam Camera\" in OBS, Zoom, Meet, or Discord."
                    }),
            )
            .into_any_element(),
    };

    div()
        .w_full()
        .max_w(px(420.0))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .rounded(px(Radius::LG))
        .border_1()
        .border_color(SHELL.border)
        .bg(SHELL.panel)
        .p(px(24.0))
        .child(
            div()
                .font(Fonts::display())
                .text_size(px(Type::STATUS))
                .line_height(px(26.0))
                .text_center()
                .text_color(Text::PRIMARY)
                .child(title.clone()),
        )
        .child(
            div()
                .mt(px(Space::LG))
                .font(Fonts::sans())
                .text_size(px(Type::TWO_SM))
                .line_height(px(Type::LINE_TWO_SM))
                .text_center()
                .text_color(Text::MUTED)
                .child(body.clone()),
        )
        .child(action_element)
        .children(output_note.as_ref().map(|note| {
            div()
                .mt(px(Space::PAD))
                .rounded(px(Radius::PILL))
                .border_1()
                .border_color(SHELL.border)
                .bg(SHELL.recessed)
                .px(px(10.0))
                .py(px(3.0))
                .font(numeric_font(Fonts::MONO))
                .text_size(px(Type::TWO_XS))
                .text_color(Text::MUTED)
                .child(note.clone())
        }))
        .into_any_element()
}

pub(crate) fn clean_gesture_text(raw: &str) -> String {
    raw.trim_start_matches(|c: char| !c.is_ascii_alphanumeric())
        .trim()
        .to_string()
}

/// Resolves the live gesture feedback label shown on the stage, preventing
/// stale `gesture_action` strings from shadowing newer live gestures once their
/// transient toast has expired.
pub(crate) fn resolved_gesture_chip_label(state: &AppState) -> Option<String> {
    if let Some(action) = &state.gesture_action {
        if state.toast.as_ref() == Some(action) {
            let cleaned = clean_gesture_text(action);
            if !cleaned.is_empty() {
                // Open Palm tracking lock only has an effect while Auto-Framing
                // is active; never surface a Locked/Unlocked claim when it is off.
                if !state.settings.auto_framing
                    && (cleaned.contains("Tracking Locked")
                        || cleaned.contains("Tracking Unlocked"))
                {
                    return Some("Palm: tracking lock needs Auto-Framing".to_string());
                }
                return Some(cleaned);
            }
        }
    }
    state.active_gesture.and_then(|gesture| match gesture {
        phonecam_media::HandGesture::OpenPalm => Some(if state.settings.auto_framing {
            "Palm: Lock tracking".to_string()
        } else {
            "Palm: tracking lock needs Auto-Framing".to_string()
        }),
        phonecam_media::HandGesture::PeaceV => Some("V-Sign: Zoom 2.0x".to_string()),
        phonecam_media::HandGesture::IndexPoint => Some("Index: 1.5x zoom".to_string()),
        phonecam_media::HandGesture::ShakaCall => Some("Shaka: Reset framing".to_string()),
        phonecam_media::HandGesture::PinchOk => Some("Pinch: 2.2x macro".to_string()),
        phonecam_media::HandGesture::ThumbsUp => {
            Some("Thumbs up: Toggle zoom (1.0x / 2.0x)".to_string())
        }
        phonecam_media::HandGesture::None => None,
    })
}

/// Renders visual feedback toast/chip and live hold-progress HUD on the stage
/// when gestures are detected, held, or face tracking is locked.
pub fn stage_gesture_feedback(state: &AppState) -> AnyElement {
    let mut items: Vec<AnyElement> = Vec::new();

    if state.settings.auto_framing && state.tracking_locked {
        items.push(chip("Tracking locked", Tone::Warn));
    }

    let progress = state.gesture_hold_progress;
    if progress.is_finite() && progress > 0.0 && progress < 1.0 {
        if let Some(candidate) = state
            .gesture_candidate
            .as_deref()
            .map(clean_gesture_text)
            .filter(|s| !s.is_empty())
        {
            let clamped = progress.clamp(0.0, 1.0);
            let held_secs = clamped * 0.5;
            items.push(
                div()
                    .id("stage-gesture-hold-hud")
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .min_w(px(164.0))
                    .max_w(px(260.0))
                    .rounded(px(Radius::MD))
                    .border_1()
                    .border_color(crate::theme::Accent::DEFAULT.alpha(0.65))
                    .bg(SHELL.stage.alpha(0.90))
                    .px(px(10.0))
                    .py(px(6.0))
                    .child(
                        div()
                            .font(numeric_font(Fonts::SANS))
                            .text_size(px(Type::TWO_XS))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(Text::PRIMARY)
                            .child(format!("Hold {candidate}: {held_secs:.1}s / 0.5s")),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(4.0))
                            .rounded(px(Radius::PILL))
                            .bg(SHELL.control)
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(gpui::relative(clamped))
                                    .rounded(px(Radius::PILL))
                                    .bg(crate::theme::Accent::DEFAULT),
                            ),
                    )
                    .into_any_element(),
            );
        }
    }

    if let Some(label) = resolved_gesture_chip_label(state) {
        items.push(chip(label, Tone::Ok));
    }

    if items.is_empty() && !has_framing_overlay(state) {
        return div().into_any_element();
    }

    // The stage container in the window is `relative`, so an absolute
    // inset-0 wrapper fills the picture: framing guides anchor to the
    // picture edges and the gesture chips keep their top-centre row.
    let mut overlay = div()
        .absolute()
        .inset_0()
        .child(stage_framing_overlay(state));

    if !items.is_empty() {
        overlay = overlay.child(
            div()
                .absolute()
                .top(px(Space::MD))
                .left(px(0.0))
                .right(px(0.0))
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_center()
                .gap(px(Space::SM))
                .px(px(Space::MD))
                .children(items),
        );
    }

    overlay.into_any_element()
}

/// Whether any framing guide should be drawn over the picture right now.
pub(crate) fn has_framing_overlay(state: &AppState) -> bool {
    if state.settings.show_thirds_grid {
        return true;
    }
    state.settings.show_zebra_clipping
        && state
            .zebra_report
            .map(|report| report.overexposed_ratio > 0.0 || report.underexposed_ratio > 0.0)
            .unwrap_or(false)
}

/// Over-exposed share at or above this ratio is drawn as danger, below as warn.
const ZEBRA_OVER_RATIO_DANGER: f32 = 0.05;

/// `Clipping 12%` label for a zebra report, or `None` when nothing is clipped.
pub(crate) fn zebra_over_label(report: &phonecam_media::effects::ZebraReport) -> Option<String> {
    (report.overexposed_ratio > 0.0)
        .then(|| format!("Clipping {:.0}%", report.overexposed_ratio * 100.0))
}

/// `Crushed 3%` label for a zebra report, or `None` when nothing is crushed.
pub(crate) fn zebra_under_label(report: &phonecam_media::effects::ZebraReport) -> Option<String> {
    (report.underexposed_ratio > 0.0)
        .then(|| format!("Crushed {:.0}%", report.underexposed_ratio * 100.0))
}

fn zebra_over_tone(report: &phonecam_media::effects::ZebraReport) -> Tone {
    if report.overexposed_ratio >= ZEBRA_OVER_RATIO_DANGER {
        Tone::Danger
    } else {
        Tone::Warn
    }
}

fn grid_line(vertical: bool, at: f32) -> AnyElement {
    let color = gpui::hsla(0.0, 0.0, 1.0, 0.35);
    if vertical {
        div()
            .absolute()
            .left(gpui::relative(at))
            .top(px(0.0))
            .bottom(px(0.0))
            .w(px(1.0))
            .bg(color)
            .into_any_element()
    } else {
        div()
            .absolute()
            .top(gpui::relative(at))
            .left(px(0.0))
            .right(px(0.0))
            .h(px(1.0))
            .bg(color)
            .into_any_element()
    }
}

/// Rule-of-thirds lines over the whole picture.
pub fn thirds_grid_overlay() -> AnyElement {
    div()
        .absolute()
        .inset_0()
        .child(grid_line(true, 1.0 / 3.0))
        .child(grid_line(true, 2.0 / 3.0))
        .child(grid_line(false, 1.0 / 3.0))
        .child(grid_line(false, 2.0 / 3.0))
        .into_any_element()
}

/// Zebra/clipping indicator chips, anchored bottom-left of the picture.
///
/// Counts come from `AppState::zebra_report` (filled by the runtime via
/// `phonecam_media::effects::analyze_zebra`); with no report there is
/// nothing honest to show, so the indicator stays hidden.
pub fn zebra_overlay(state: &AppState) -> AnyElement {
    if !state.settings.show_zebra_clipping {
        return div().into_any_element();
    }
    let Some(report) = state.zebra_report else {
        return div().into_any_element();
    };

    let mut chips: Vec<AnyElement> = Vec::new();
    if let Some(label) = zebra_over_label(&report) {
        chips.push(chip(label, zebra_over_tone(&report)));
    }
    if let Some(label) = zebra_under_label(&report) {
        chips.push(chip(label, Tone::Warn));
    }
    if chips.is_empty() {
        return div().into_any_element();
    }

    div()
        .absolute()
        .left(px(Space::MD))
        .bottom(px(Space::MD))
        .flex()
        .flex_col()
        .gap(px(Space::SM))
        .children(chips)
        .into_any_element()
}

/// All framing guides (thirds grid and zebra indicator) for the picture.
pub fn stage_framing_overlay(state: &AppState) -> AnyElement {
    div()
        .absolute()
        .inset_0()
        .children(state.settings.show_thirds_grid.then(thirds_grid_overlay))
        .child(zebra_overlay(state))
        .into_any_element()
}

/// Color-codes live HUD latency: >250ms Danger red, >100ms Amber warn, else neutral body.
pub(crate) fn hud_latency_color(ms: f64) -> gpui::Hsla {
    if ms > 250.0 {
        Status::DANGER_TEXT
    } else if ms > 100.0 {
        Status::WARN
    } else {
        Text::BODY
    }
}

/// Sleek floating translucent bottom studio HUD pill bar rendered over the
/// full-bleed live preview stage.
pub fn live_studio_hud(
    state: &AppState,
    focus_preview: bool,
    mut focus: Option<&mut FocusContext<'_>>,
) -> AnyElement {
    let preview_failed = state.has_notice(crate::views::state::FailureCode::DecoderFailed)
        || state.has_notice(crate::views::state::FailureCode::DecoderUnsupported);
    let mirror = state.settings.output_mirror;
    let next_rot = (state.settings.output_rotation + 90) % 360;
    let fps = state.core.as_ref().map(|c| c.stats.fps).unwrap_or(0.0);
    let rtt = state
        .core
        .as_ref()
        .map(|c| c.stats.latency_ms)
        .filter(|ms| *ms > 0.0);

    let mut metric_els: Vec<AnyElement> = Vec::new();
    let push_sep = |els: &mut Vec<AnyElement>| {
        if !els.is_empty() {
            els.push(div().text_color(Text::MUTED).child("·").into_any_element());
        }
    };
    if fps > 0.0 {
        metric_els.push(
            div()
                .text_color(Text::BODY)
                .child(format!("{fps:.1} fps"))
                .into_any_element(),
        );
    }
    if let Some((w, h)) = state.frame_size {
        push_sep(&mut metric_els);
        metric_els.push(
            div()
                .text_color(Text::BODY)
                .child(format!("{w}x{h}"))
                .into_any_element(),
        );
    }
    if let Some(ms) = rtt {
        push_sep(&mut metric_els);
        metric_els.push(
            div()
                .text_color(hud_latency_color(ms))
                .font_weight(if ms > 100.0 {
                    gpui::FontWeight::SEMIBOLD
                } else {
                    gpui::FontWeight::MEDIUM
                })
                .child(format!("{ms:.0} ms"))
                .into_any_element(),
        );
    }
    if state.settings.output_rotation != 0 {
        push_sep(&mut metric_els);
        metric_els.push(
            div()
                .text_color(Text::BODY)
                .child(format!("{}°", state.settings.output_rotation))
                .into_any_element(),
        );
    }

    let hud_btn = |id: &'static str,
                   label: &'static str,
                   tip: &'static str,
                   selected: bool,
                   danger: bool,
                   focus: Option<&mut FocusContext<'_>>,
                   on_click: Box<dyn Fn(&mut gpui::Window, &mut gpui::App) + 'static>|
     -> AnyElement {
        let mut btn = if danger {
            Button::danger(label)
        } else {
            Button::new(label).selected(selected)
        };
        btn = btn
            .id(id)
            .tooltip(tip)
            .focus_with(focus, id)
            .on_click(move |w, cx| on_click(w, cx));
        btn.into_any_element()
    };

    let mut bar = div()
        .max_w_full()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_center()
        .gap(px(Space::MD))
        .rounded(px(Radius::LG))
        .border_1()
        .border_color(SHELL.control_border.alpha(0.9))
        .bg(SHELL.stage.alpha(0.88))
        .px(px(10.0))
        .py(px(5.0));

    // Only surface a status indicator on the HUD when preview decoding failed;
    // the top bar owns the single "Live" status headline.
    if preview_failed {
        bar = bar.child(chip("No preview", Tone::Warn));
    }

    bar = bar
        .child(hud_btn(
            "hud-stop-stream",
            "Stop",
            "Stop (Space)",
            false,
            true,
            focus.as_deref_mut(),
            Box::new(|_w, _cx| push_effect(SideEffect::StopStream)),
        ))
        .child(hud_btn(
            "hud-mirror",
            if mirror { "Mirrored" } else { "Mirror" },
            "Flip horizontally",
            mirror,
            false,
            focus.as_deref_mut(),
            Box::new(move |_w, _cx| push_effect(SideEffect::SetMirror(!mirror))),
        ))
        .child(hud_btn(
            "hud-rotate",
            "90°",
            "Rotate 90° clockwise",
            state.settings.output_rotation != 0,
            false,
            focus.as_deref_mut(),
            Box::new(move |_w, _cx| push_effect(SideEffect::SetRotation(next_rot))),
        ))
        .child(hud_btn(
            "hud-focus",
            if focus_preview { "Exit Focus" } else { "Focus" },
            if focus_preview {
                "Exit Focus (F11 / Esc)"
            } else {
                "Focus (F11)"
            },
            focus_preview,
            false,
            focus,
            Box::new(|_w, _cx| push_effect(SideEffect::ToggleFocusPreview)),
        ));

    if !metric_els.is_empty() {
        bar = bar
            .child(
                div()
                    .flex_shrink_0()
                    .w(px(1.0))
                    .h(px(18.0))
                    .bg(SHELL.control_border),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(Space::SM))
                    .px(px(Space::SM))
                    .font(numeric_font(Fonts::MONO))
                    .text_size(px(Type::XS))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .children(metric_els),
            );
    }

    div()
        .absolute()
        .bottom(px(12.0))
        .left(px(0.0))
        .right(px(0.0))
        .flex()
        .flex_row()
        .justify_center()
        .px(px(12.0))
        .child(bar)
        .into_any_element()
}

/// Renders a QR payload into a BGRA buffer for display.
///
/// The token never becomes a string, a data URL or a log line — only pixels.
pub fn qr_pixels(payload: &str, size: usize) -> Option<(Vec<u8>, usize, usize)> {
    use qrcode::QrCode;

    // Guard the payload first: a malformed one means the core has a bug, and a
    // QR of garbage would waste the user's time.
    if !is_well_formed_payload(payload) {
        return None;
    }

    let code = QrCode::new(payload.as_bytes()).ok()?;
    let modules = code.to_colors();
    let width = code.width();
    if width == 0 {
        return None;
    }

    // Integer module size keeps the code crisp at any dimension.
    let scale = (size / (width + 2)).max(1);
    let dimension = (width + 2) * scale;
    let mut buffer = vec![0u8; dimension * dimension * 4];

    // Quiet zone and light modules are the near-white the shipped code uses.
    let (lr, lg, lb) = (0xf1u8, 0xf5u8, 0xf9u8);
    let (dr, dg, db) = (0x08u8, 0x0bu8, 0x0fu8);

    for y in 0..dimension {
        for x in 0..dimension {
            let module_x = x / scale;
            let module_y = y / scale;
            let dark = if module_x == 0 || module_y == 0 || module_x > width || module_y > width {
                false
            } else {
                modules[(module_y - 1) * width + (module_x - 1)] == qrcode::Color::Dark
            };
            let (r, g, b) = if dark { (dr, dg, db) } else { (lr, lg, lb) };
            let offset = (y * dimension + x) * 4;
            // BGRA, because that is what the renderer expects.
            buffer[offset] = b;
            buffer[offset + 1] = g;
            buffer[offset + 2] = r;
            buffer[offset + 3] = 255;
        }
    }

    Some((buffer, dimension, dimension))
}

/// Whether a payload looks like something a phone can scan.
fn is_well_formed_payload(payload: &str) -> bool {
    match serde_json::from_str::<serde_json::Value>(payload) {
        Ok(value) => {
            value.get("protocol").and_then(|v| v.as_str()) == Some("phonecam")
                && value
                    .get("host")
                    .and_then(|v| v.as_str())
                    .map(|h| !h.is_empty())
                    .unwrap_or(false)
                && value
                    .get("token")
                    .and_then(|v| v.as_str())
                    .map(|t| t.len() == 32)
                    .unwrap_or(false)
        }
        Err(_) => false,
    }
}

/// A placeholder used where a value has not been established.
pub fn empty_value() -> &'static str {
    EMPTY_VALUE
}

/// Card shown on the stage when streaming is active but window preview is disabled.
pub fn preview_off_card() -> AnyElement {
    preview_off_card_with_action(None, None)
}

/// Interactive `preview_off_card` with an `"Open Preferences"` action button.
pub fn preview_off_card_with_action(
    on_open_preferences: Option<Box<dyn Fn(&mut gpui::Window, &mut gpui::App) + 'static>>,
    focus: Option<&mut FocusContext<'_>>,
) -> AnyElement {
    let pref_button = Button::new("Open Preferences")
        .id("preview-off-open-prefs")
        .focus_with(focus, "preview-off-open-prefs")
        .on_click(move |window, cx| {
            if let Some(ref handler) = on_open_preferences {
                handler(window, cx);
            } else {
                push_effect(SideEffect::SetPreviewEnabled(true));
            }
        });

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.0))
        .items_center()
        .justify_center()
        .px(px(32.0))
        .child(
            div()
                .w_full()
                .max_w(px(420.0))
                .flex()
                .flex_col()
                .items_center()
                .rounded(px(Radius::LG))
                .border_1()
                .border_color(SHELL.border)
                .bg(SHELL.panel)
                .p(px(24.0))
                .child(
                    div()
                        .font(Fonts::display())
                        .text_size(px(Type::STATUS))
                        .text_color(Text::PRIMARY)
                        .child("Preview is off"),
                )
                .child(
                    div()
                        .mt(px(Space::LG))
                        .font(Fonts::sans())
                        .text_size(px(Type::TWO_SM))
                        .line_height(px(Type::LINE_TWO_SM))
                        .text_color(Text::MUTED)
                        .text_center()
                        .child("The phone is still streaming and the virtual camera is still publishing. Turn the preview back on in Preferences."),
                )
                .child(div().mt(px(Space::SECTION)).child(pref_button)),
        )
        .into_any_element()
}

/// Shown when the stream is active or starting but the first decoded GPU frame has not yet arrived.
/// This prevents a jarring pitch-black void on the stage.
pub fn preview_waiting_card(device_name: Option<&str>) -> AnyElement {
    preview_waiting_card_with_focus(device_name, None)
}

/// `preview_waiting_card` with optional focus tracking on the Cancel / Stop button.
pub fn preview_waiting_card_with_focus(
    device_name: Option<&str>,
    focus: Option<&mut FocusContext<'_>>,
) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.0))
        .items_center()
        .justify_center()
        .px(px(24.0))
        .child(
            div()
                .w_full()
                .max_w(px(420.0))
                .flex()
                .flex_col()
                .items_center()
                .rounded(px(Radius::LG))
                .border_1()
                .border_color(SHELL.border)
                .bg(SHELL.panel)
                .p(px(24.0))
                .child(
                    div()
                        .font(Fonts::display())
                        .text_size(px(Type::STATUS))
                        .text_color(Text::PRIMARY)
                        .child("Waiting for video feed..."),
                )
                .child(
                    div()
                        .mt(px(Space::LG))
                        .font(Fonts::sans())
                        .text_size(px(Type::TWO_SM))
                        .line_height(px(Type::LINE_TWO_SM))
                        .text_color(Text::MUTED)
                        .text_center()
                        .child(format!(
                            "Connected to {}. Receiving initial camera frames...",
                            device_name.unwrap_or("phone camera")
                        )),
                )
                .child(
                    div().mt(px(Space::SECTION)).child(
                        Button::danger("Cancel / Stop Camera")
                            .id("waiting-stop-camera")
                            .focus_with(focus, "waiting-stop-camera")
                            .on_click(|_window, _cx| push_effect(SideEffect::StopStream)),
                    ),
                ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::state::Settings;

    fn state_with_device() -> AppState {
        let mut state = AppState::default();
        state.status.connected = true;
        state.core = Some(phonecam_protocol::CoreState {
            phase: phonecam_protocol::StreamPhase::Connected,
            device: Some(phonecam_protocol::DeviceIdentity {
                device_id: "android-a".into(),
                name: "Redmi Note 11".into(),
                model: "2201117TG".into(),
                android_version: 33,
            }),
            ..Default::default()
        });
        state
    }

    #[test]
    fn streaming_shows_the_picture() {
        let mut state = state_with_device();
        if let Some(core) = &mut state.core {
            core.phase = phonecam_protocol::StreamPhase::Streaming;
        }
        assert_eq!(stage_content(&state, 0), StageContent::Picture);
    }

    #[test]
    fn connected_device_does_not_show_pairing_code() {
        let mut state = state_with_device();
        // Even if pairing.open is still true, a connected device must never show the QR pairing stage.
        if let Some(core) = &mut state.core {
            core.pairing.open = true;
            core.pairing.qr_payloads = vec!["some_payload".into()];
        }
        match stage_content(&state, 0) {
            StageContent::Empty { title, action, .. } => {
                assert_eq!(title, "Ready to stream");
                assert!(matches!(
                    action,
                    EmptyAction::StartStreaming { enabled: true, .. }
                ));
            }
            other => panic!("expected Empty ready to stream, got {other:?}"),
        }

        // And when streaming, it shows Picture
        if let Some(core) = &mut state.core {
            core.phase = phonecam_protocol::StreamPhase::Streaming;
        }
        assert_eq!(stage_content(&state, 0), StageContent::Picture);
    }

    #[test]
    fn an_unpaired_screen_offers_the_code() {
        let mut state = AppState::default();
        state.status.connected = true;
        match stage_content(&state, 0) {
            StageContent::Empty {
                title,
                action,
                output_note,
                ..
            } => {
                assert_eq!(title, "Pair a phone to begin");
                assert_eq!(action, EmptyAction::ShowPairingCode { remembered: false });
                // The output size is not stated with no phone: it would assert a
                // stream that does not exist.
                assert!(output_note.is_none());
            }
            other => panic!("expected the empty stage, got {other:?}"),
        }
    }

    #[test]
    fn a_present_phone_states_the_output_size() {
        let state = state_with_device();
        match stage_content(&state, 0) {
            StageContent::Empty {
                output_note,
                action,
                ..
            } => {
                assert!(output_note.is_some());
                assert!(matches!(action, EmptyAction::StartStreaming { .. }));
            }
            other => panic!("expected the empty stage, got {other:?}"),
        }
    }

    #[test]
    fn the_output_note_reports_mirror_and_rotation() {
        let mut state = state_with_device();
        state.settings = Settings {
            output_mirror: true,
            output_rotation: 90,
            output_width: 1280,
            output_height: 720,
            ..Settings::default()
        };
        match stage_content(&state, 0) {
            StageContent::Empty { output_note, .. } => {
                let note = output_note.unwrap();
                assert!(note.contains("1280 x 720"));
                assert!(note.contains("mirrored"));
                assert!(note.contains("90°"));
            }
            other => panic!("expected the empty stage, got {other:?}"),
        }
    }

    #[test]
    fn an_unreachable_service_waits_rather_than_offering_a_code() {
        let state = AppState::default();
        match stage_content(&state, 0) {
            StageContent::Empty { title, action, .. } => {
                assert_eq!(title, "Starting PhoneCam");
                assert_eq!(action, EmptyAction::WaitingForService);
            }
            other => panic!("expected the empty stage, got {other:?}"),
        }
    }

    #[test]
    fn pairing_yields_to_a_problem_state() {
        let mut state = AppState::default();
        state.status.connected = true;
        // Pairing open, but the phone is reconnecting: the code must not cover
        // the sentence explaining that.
        if let Some(core) = &mut state.core {
            core.pairing.open = true;
        } else {
            let mut core = phonecam_protocol::CoreState::default();
            core.pairing.open = true;
            core.phase = phonecam_protocol::StreamPhase::Reconnecting;
            core.device = Some(phonecam_protocol::DeviceIdentity {
                device_id: "d".into(),
                name: "Phone".into(),
                model: "m".into(),
                android_version: 30,
            });
            state.core = Some(core);
        }
        match stage_content(&state, 0) {
            StageContent::Pairing { .. } => panic!("pairing must yield to a problem"),
            StageContent::Empty { .. } => {}
            StageContent::Picture => panic!("not streaming"),
        }
    }

    #[test]
    fn a_malformed_payload_produces_no_qr() {
        assert!(qr_pixels("not json", 264).is_none());
        assert!(qr_pixels(r#"{"protocol":"phonecam"}"#, 264).is_none());
        // A short token is not a pairing code.
        assert!(qr_pixels(
            r#"{"protocol":"phonecam","host":"1.2.3.4","token":"short"}"#,
            264
        )
        .is_none());
    }

    #[test]
    fn a_valid_payload_renders_square_bgra() {
        let payload = r#"{"protocol":"phonecam","version":1,"host":"192.168.1.24","port":48721,"token":"9f2ab4c71de8036f5a1c9e2d4b7f0a63","name":"DESKTOP","serverId":"pc-1"}"#;
        let (buffer, w, h) = qr_pixels(payload, 264).expect("a valid payload must render");
        assert_eq!(w, h, "a QR is square");
        assert_eq!(buffer.len(), w * h * 4);
        // Opaque everywhere, so the code reads against the panel.
        assert!(buffer.chunks_exact(4).all(|px| px[3] == 255));
        // And it is not a single flat colour.
        let first = &buffer[0..4];
        assert!(buffer.chunks_exact(4).any(|px| px != first));
    }

    #[test]
    fn the_qr_has_a_quiet_zone() {
        let payload = r#"{"protocol":"phonecam","version":1,"host":"10.0.0.2","port":48721,"token":"0123456789abcdef0123456789abcdef","name":"PC","serverId":"pc-2"}"#;
        let (buffer, _w, _h) = qr_pixels(payload, 264).unwrap();
        // The top-left corner is quiet zone, so it must be light (near-white).
        assert!(
            buffer[0] > 200,
            "the quiet zone should be light, got {}",
            buffer[0]
        );
    }

    #[test]
    fn empty_and_pairing_stages_render_without_panicking() {
        let state = state_with_device();
        let empty = stage_content(&state, 0);
        assert!(matches!(empty, StageContent::Empty { .. }));
        let _el = empty_body(&empty, None);

        let mut pairing_state = AppState::default();
        pairing_state.status.connected = true;
        if let Some(core) = &mut pairing_state.core {
            core.pairing.open = true;
            core.pairing.qr_payloads = vec![r#"{"protocol":"phonecam","version":1,"host":"10.0.0.2","port":48721,"token":"0123456789abcdef0123456789abcdef","name":"PC","serverId":"pc-2"}"#.into()];
        } else {
            let mut core = phonecam_protocol::CoreState::default();
            core.pairing.open = true;
            core.pairing.qr_payloads = vec![r#"{"protocol":"phonecam","version":1,"host":"10.0.0.2","port":48721,"token":"0123456789abcdef0123456789abcdef","name":"PC","serverId":"pc-2"}"#.into()];
            pairing_state.core = Some(core);
        }
        let pairing = stage_content(&pairing_state, 0);
        assert!(matches!(pairing, StageContent::Pairing { .. }));
        let _pel = pairing_stage(&pairing, None);
    }

    #[test]
    fn preview_waiting_card_renders_with_device_and_cancel_button() {
        let _card_with_name = preview_waiting_card(Some("Pixel 8"));
        let _card_fallback = preview_waiting_card(None);
    }

    #[test]
    fn stage_gesture_feedback_renders_chips() {
        let mut state = AppState::default();
        let _empty = stage_gesture_feedback(&state);

        state.settings.auto_framing = true;
        state.tracking_locked = true;
        let _locked = stage_gesture_feedback(&state);

        state.active_gesture = Some(phonecam_media::HandGesture::PeaceV);
        state.gesture_action = Some("✌ V-Sign: 2.0x Zoom".into());
        state.toast = Some("✌ V-Sign: 2.0x Zoom".into());
        let _feedback = stage_gesture_feedback(&state);

        // Test all expanded hand gestures
        state.active_gesture = Some(phonecam_media::HandGesture::OpenPalm);
        state.gesture_action = None;
        let _feedback_palm = stage_gesture_feedback(&state);

        state.active_gesture = Some(phonecam_media::HandGesture::IndexPoint);
        state.gesture_action = Some("☝ Index: 1.5x Zoom".into());
        state.toast = Some("☝ Index: 1.5x Zoom".into());
        let _feedback_index = stage_gesture_feedback(&state);

        state.active_gesture = Some(phonecam_media::HandGesture::ShakaCall);
        state.gesture_action = Some("🤙 Shaka: Framing & Zoom Reset".into());
        state.toast = Some("🤙 Shaka: Framing & Zoom Reset".into());
        let _feedback_shaka = stage_gesture_feedback(&state);

        state.active_gesture = Some(phonecam_media::HandGesture::PinchOk);
        state.gesture_action = Some("🤏 Pinch: 2.2x Macro".into());
        state.toast = Some("🤏 Pinch: 2.2x Macro".into());
        let _feedback_pinch = stage_gesture_feedback(&state);

        state.active_gesture = Some(phonecam_media::HandGesture::ThumbsUp);
        state.gesture_action = Some("👍 Thumbs Up: Reset Framing (1.0x)".into());
        state.toast = Some("👍 Thumbs Up: Reset Framing (1.0x)".into());
        assert_eq!(
            resolved_gesture_chip_label(&state).as_deref(),
            Some("Thumbs Up: Reset Framing (1.0x)")
        );
        let _feedback_thumbs = stage_gesture_feedback(&state);

        assert_eq!(
            clean_gesture_text("✋ Open Palm: Tracking Locked"),
            "Open Palm: Tracking Locked"
        );
        assert_eq!(
            clean_gesture_text("✌ V-Sign: 2.0x Zoom"),
            "V-Sign: 2.0x Zoom"
        );
    }

    fn zebra_report(over: f32, under: f32) -> phonecam_media::effects::ZebraReport {
        phonecam_media::effects::ZebraReport {
            total_pixels: 100,
            overexposed_pixels: (over * 100.0) as u32,
            underexposed_pixels: (under * 100.0) as u32,
            overexposed_ratio: over,
            underexposed_ratio: under,
        }
    }

    #[test]
    fn framing_overlay_is_off_by_default_and_follows_toggles() {
        let mut state = AppState::default();
        assert!(!has_framing_overlay(&state));
        let _off = stage_framing_overlay(&state);
        let _off_zebra = zebra_overlay(&state);
        let _grid = thirds_grid_overlay();

        state.settings.show_thirds_grid = true;
        assert!(has_framing_overlay(&state));
        let _on_grid = stage_framing_overlay(&state);
        let _feedback = stage_gesture_feedback(&state);

        // Zebra alone needs an actual report with clipped/crushed pixels.
        state.settings.show_thirds_grid = false;
        state.settings.show_zebra_clipping = true;
        assert!(!has_framing_overlay(&state));
        state.zebra_report = Some(zebra_report(0.0, 0.0));
        assert!(!has_framing_overlay(&state));
        state.zebra_report = Some(zebra_report(0.12, 0.03));
        assert!(has_framing_overlay(&state));
        let _on_zebra = stage_framing_overlay(&state);
        let _feedback_zebra = stage_gesture_feedback(&state);
    }

    #[test]
    fn zebra_labels_name_the_clipped_and_crushed_shares() {
        let report = zebra_report(0.12, 0.03);
        assert_eq!(zebra_over_label(&report).as_deref(), Some("Clipping 12%"));
        assert_eq!(zebra_under_label(&report).as_deref(), Some("Crushed 3%"));
        assert_eq!(zebra_over_tone(&report), Tone::Danger);

        let mild = zebra_report(0.01, 0.0);
        assert_eq!(zebra_over_label(&mild).as_deref(), Some("Clipping 1%"));
        assert_eq!(zebra_over_tone(&mild), Tone::Warn);
        assert_eq!(zebra_under_label(&mild), None);

        let clean = zebra_report(0.0, 0.0);
        assert_eq!(zebra_over_label(&clean), None);
        assert_eq!(zebra_under_label(&clean), None);
    }

    #[test]
    fn stage_gesture_feedback_renders_live_hold_progress_hud() {
        let mut state = AppState::default();
        state.settings.hand_gestures = true;
        state.gesture_candidate = Some("Peace / V-Sign".into());
        state.gesture_hold_progress = 0.6;
        let _holding = stage_gesture_feedback(&state);

        // Boundary and non-finite hold values should not panic or show stale HUD
        state.gesture_hold_progress = 0.0;
        let _zero = stage_gesture_feedback(&state);
        state.gesture_hold_progress = 1.0;
        let _full = stage_gesture_feedback(&state);
        state.gesture_hold_progress = f32::NAN;
        let _nan = stage_gesture_feedback(&state);
    }

    #[test]
    fn preview_off_card_and_responsive_pairing_render() {
        let _off = preview_off_card();
        let mut pairing_state = AppState::default();
        pairing_state.status.connected = true;
        pairing_state.core = Some(phonecam_protocol::CoreState {
            pairing: phonecam_protocol::PairingStatus {
                open: true,
                qr_payloads: vec![r#"{"protocol":"phonecam","version":1,"host":"10.0.0.2","port":48721,"token":"0123456789abcdef0123456789abcdef","name":"PC","serverId":"pc-2"}"#.into()],
                ..Default::default()
            },
            ..Default::default()
        });
        let pairing = stage_content(&pairing_state, 0);
        let _compact = pairing_stage_with_context(&pairing, None, 680.0, None);
    }

    #[test]
    fn stale_gesture_action_does_not_shadow_new_live_gesture() {
        let mut state = AppState::default();
        state.settings.auto_framing = true;
        state.gesture_action = Some("Old: 2.0x Zoom".into());
        state.toast = None; // Toast has expired
        state.active_gesture = Some(phonecam_media::HandGesture::OpenPalm);

        assert_eq!(
            resolved_gesture_chip_label(&state).as_deref(),
            Some("Palm: Lock tracking")
        );

        // When toast is still active for that action, it takes priority.
        state.toast = Some("Old: 2.0x Zoom".into());
        assert_eq!(
            resolved_gesture_chip_label(&state).as_deref(),
            Some("Old: 2.0x Zoom")
        );

        // Open Palm lock claims must stay honest while Auto-Framing is off:
        // neither a live palm nor a stale Locked toast may claim an active lock.
        state.settings.auto_framing = false;
        state.toast = None;
        assert_eq!(
            resolved_gesture_chip_label(&state).as_deref(),
            Some("Palm: tracking lock needs Auto-Framing")
        );
        state.gesture_action = Some("✋ Tracking Locked".into());
        state.toast = Some("✋ Tracking Locked".into());
        assert_eq!(
            resolved_gesture_chip_label(&state).as_deref(),
            Some("Palm: tracking lock needs Auto-Framing")
        );
    }

    #[test]
    fn hud_latency_color_flags_warn_and_danger_thresholds() {
        assert_eq!(hud_latency_color(42.0), Text::BODY);
        assert_eq!(hud_latency_color(100.0), Text::BODY);
        assert_eq!(hud_latency_color(150.0), Status::WARN);
        assert_eq!(hud_latency_color(250.0), Status::WARN);
        assert_eq!(hud_latency_color(260.0), Status::DANGER_TEXT);
    }

    #[test]
    fn landscape_at_target_needs_no_crop_or_pip() {
        // Exact 16:9 and wider: fast path, behaviour unchanged, no PiP.
        assert_eq!(portrait_center_crop(1920, 1080), None);
        assert_eq!(portrait_center_crop(1280, 720), None);
        assert_eq!(portrait_center_crop(2560, 1080), None);
        // Within 1% of the target also counts as matching.
        assert_eq!(portrait_center_crop(1770, 1000), None);
        assert_eq!(pip_rect_frac(1920, 1080), None);
        assert_eq!(pip_rect_frac(1280, 720), None);
    }

    #[test]
    fn portrait_crop_is_centred_and_hits_the_target_aspect() {
        // 720x1280 (9:16): full width, 720*9/16 = 405, y = (1280-405)/2 = 437.
        let crop = portrait_center_crop(720, 1280).expect("portrait must crop");
        assert_eq!(
            crop,
            CenterCrop {
                x: 0,
                y: 437,
                width: 720,
                height: 405
            }
        );
        let aspect = crop.width as f32 / crop.height as f32;
        assert!((aspect - PREVIEW_TARGET_ASPECT).abs() < 0.01);
        // Square also crops (ratio < target); 1700x1000 is just under target.
        assert_eq!(
            portrait_center_crop(1000, 1000),
            Some(CenterCrop {
                x: 0,
                y: 219,
                width: 1000,
                height: 562
            })
        );
        assert!(portrait_center_crop(1700, 1000).is_some());
    }

    #[test]
    fn crop_and_pip_reject_unknown_sizes() {
        assert_eq!(portrait_center_crop(0, 1080), None);
        assert_eq!(portrait_center_crop(1920, 0), None);
        assert_eq!(pip_rect_frac(0, 0), None);
    }

    #[test]
    fn pip_rect_preserves_the_full_frame_aspect_within_caps() {
        // Tall portrait: height cap binds (0.42), width follows the aspect.
        let (w, h) = pip_rect_frac(720, 1280).expect("portrait must have a PiP");
        assert!((h - PIP_MAX_HEIGHT_FRAC).abs() < 1e-6, "h={h}");
        let pip_aspect = w * PREVIEW_TARGET_ASPECT / h;
        assert!(
            (pip_aspect - 720.0 / 1280.0).abs() < 1e-5,
            "aspect={pip_aspect}"
        );
        assert!(w < PIP_WIDTH_FRAC && w > 0.0);

        // Square: width binds (0.22), height follows the aspect, under cap.
        let (w, h) = pip_rect_frac(1000, 1000).expect("square must have a PiP");
        assert!((w - PIP_WIDTH_FRAC).abs() < 1e-6, "w={w}");
        assert!(
            (h - PIP_WIDTH_FRAC * PREVIEW_TARGET_ASPECT).abs() < 1e-6,
            "h={h}"
        );
        assert!(h <= PIP_MAX_HEIGHT_FRAC);
    }

    fn tiny_render_image(w: u32, h: u32) -> std::sync::Arc<gpui::RenderImage> {
        let buffer = image::RgbaImage::from_pixel(w, h, image::Rgba([0, 0, 0, 255]));
        std::sync::Arc::new(gpui::RenderImage::new(vec![image::Frame::new(buffer)]))
    }

    #[test]
    fn portrait_aware_picture_renders_both_paths_without_panicking() {
        // Portrait path (crop + PiP) and fast path (plain Contain).
        let _portrait = portrait_aware_picture(tiny_render_image(720, 1280), 720, 1280);
        let _landscape = portrait_aware_picture(tiny_render_image(1280, 720), 1280, 720);
        let _unknown = portrait_aware_picture(tiny_render_image(640, 480), 0, 0);
    }
}
