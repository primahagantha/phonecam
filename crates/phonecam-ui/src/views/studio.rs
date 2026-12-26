//! Source selection and monitoring. This module never opens a camera.
use super::{
    push_effect,
    widgets::{Button, FocusContext, Slider},
    AppView, SideEffect,
};
use crate::theme::{Accent, Fonts, Text, SHELL};
use gpui::{div, img, prelude::*, px, AnyElement};
use std::sync::{Arc, OnceLock};

#[derive(Default)]
pub struct Inputs {
    pub names: Vec<String>,
    pub generation: u64,
    pub scanning: bool,
    pub message: Option<String>,
    pub selected: Option<String>,
    pub stopping: bool,
    pub published: bool,
    pub preview_only: bool,
    pub feedback: Option<String>,
}

pub fn mark(size: f32) -> impl IntoElement {
    static LOGO: OnceLock<Arc<gpui::Image>> = OnceLock::new();
    img(LOGO
        .get_or_init(|| {
            Arc::new(gpui::Image::from_bytes(
                gpui::ImageFormat::Png,
                include_bytes!("../../../../assets/camwisp.png").to_vec(),
            ))
        })
        .clone())
    .size(px(size))
}

pub fn button(
    b: Button,
    id: &'static str,
    effect: SideEffect,
    focus: &mut FocusContext<'_>,
) -> Button {
    b.id(id)
        .focus_with(Some(focus), id)
        .on_click(move |_, _| push_effect(effect.clone()))
}

pub fn stage(view: &AppView, focus: &mut FocusContext<'_>) -> AnyElement {
    let Some(input) = view.inputs.as_ref() else {
        return div().into_any_element();
    };
    let active = input.selected.is_some();
    let mut canvas = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .relative()
        .items_center()
        .justify_center()
        .bg(SHELL.stage)
        .rounded_lg()
        .overflow_hidden();
    if active {
        canvas = match &view.preview_image {
            Some(frame) if !input.stopping => canvas.child(
                img(frame.clone())
                    .object_fit(gpui::ObjectFit::Contain)
                    .size_full(),
            ),
            _ => canvas.child(if input.stopping {
                "Stopping camera…"
            } else {
                "Opening camera…"
            }),
        };
        return canvas.into_any_element();
    }
    let mut choices = div()
        .flex()
        .flex_col()
        .w_full()
        .max_w(px(592.))
        .gap(px(20.))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    div()
                        .font(Fonts::display())
                        .text_size(px(30.))
                        .text_color(Text::PRIMARY)
                        .child("Choose a camera"),
                )
                .child(
                    div()
                        .text_color(Text::MUTED)
                        .child("Select a source before sharing video with another app."),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .py(px(18.))
                .border_y_1()
                .border_color(SHELL.border)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(5.))
                        .child(
                            div()
                                .font(Fonts::display())
                                .text_size(px(17.))
                                .child("Android phone"),
                        )
                        .child(
                            div()
                                .text_color(Text::MUTED)
                                .child("Pair over Wi-Fi or connect with a USB cable."),
                        ),
                )
                .child(button(
                    Button::primary("Connect phone"),
                    "source-android",
                    SideEffect::UseAndroid,
                    focus,
                )),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .font(Fonts::display())
                        .text_size(px(17.))
                        .child("Windows cameras"),
                )
                .child(button(
                    Button::ghost(if input.scanning {
                        "Searching…"
                    } else {
                        "Refresh"
                    })
                    .disabled(input.scanning),
                    "source-refresh",
                    SideEffect::RefreshInputs,
                    focus,
                )),
        );
    if let Some(msg) = &input.message {
        choices = choices.child(div().text_color(Text::BODY).child(msg.clone()));
    }
    if input.names.is_empty() && !input.scanning {
        choices = choices.child(
            div()
                .text_color(Text::MUTED)
                .child("Connect a webcam or start NVIDIA Broadcast, then refresh."),
        );
    }
    for (i, name) in input.names.iter().enumerate() {
        let id = format!("local-source-{i}");
        let generation = input.generation;
        choices = choices.child(
            div()
                .flex()
                .gap(px(16.))
                .items_center()
                .child(div().flex_1().min_w_0().truncate().child(name.clone()))
                .child(
                    Button::new("Start camera")
                        .id(id.clone())
                        .focus_with(Some(focus), &id)
                        .on_click(move |_, _| push_effect(SideEffect::StartLocal(i, generation))),
                ),
        );
    }
    let output = div()
        .flex()
        .flex_col()
        .gap(px(14.))
        .w(px(216.))
        .flex_shrink_0()
        .child(mark(56.))
        .child(
            div()
                .font(Fonts::display())
                .text_size(px(20.))
                .child("CamWisp Camera"),
        )
        .child(div().text_color(Text::MUTED).line_height(px(22.)).child(
            "After you start video, choose this camera in Zoom, Teams, OBS or your browser.",
        ))
        .child(div().text_color(Accent::main()).child("Video is off"));
    div()
        .id("input-scroll")
        .flex_1()
        .min_h_0()
        .min_w_0()
        .size_full()
        .overflow_y_scroll()
        .child(
            div()
                .flex()
                .min_h_full()
                .items_center()
                .justify_center()
                .p(px(32.))
                .child(
                    div()
                        .flex()
                        .items_start()
                        .justify_between()
                        .gap(px(48.))
                        .w_full()
                        .max_w(px(896.))
                        .child(choices)
                        .child(
                            div()
                                .pl(px(32.))
                                .border_l_1()
                                .border_color(SHELL.border)
                                .child(output),
                        ),
                ),
        )
        .into_any_element()
}

pub fn toolbar(view: &AppView, focus: &mut FocusContext<'_>) -> AnyElement {
    let active = view.inputs.as_ref().is_some_and(|i| i.selected.is_some());
    let mut bar = div()
        .flex()
        .items_center()
        .gap(px(10.))
        .px(px(22.))
        .h(px(64.))
        .flex_shrink_0()
        .bg(SHELL.panel)
        .border_b_1()
        .border_color(SHELL.border)
        .child(mark(28.))
        .child(
            div()
                .font(Fonts::display())
                .text_size(px(18.))
                .child("CamWisp"),
        );
    if let Some(input) = &view.inputs {
        let title = if let Some(name) = &input.selected {
            if input.stopping {
                "Stopping…".to_owned()
            } else if input.published {
                format!("{name}  →  CamWisp Camera")
            } else if view.preview_image.is_some() {
                format!("{name} · Preview only")
            } else {
                name.clone()
            }
        } else {
            "".into()
        };
        bar = bar.child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .ml(px(12.))
                .text_color(Text::BODY)
                .child(title),
        );
        if active {
            bar = bar.child(button(
                Button::danger("Stop camera").disabled(input.stopping),
                "stop-local",
                SideEffect::StopLocal,
                focus,
            ));
        }
    } else {
        #[cfg(windows)]
        {
            bar = bar.child(button(
                Button::new("Switch input"),
                "switch-input",
                SideEffect::ChooseInput,
                focus,
            ));
        }
        bar = bar.child(div().flex_1());
    }
    bar = bar.child(button(
        Button::ghost("Appearance").selected(view.appearance_open),
        "appearance",
        SideEffect::ToggleAppearance,
        focus,
    ));
    if view.inputs.is_some() {
        bar = bar.child(button(
            Button::ghost(
                if matches!(view.state.update_status, super::UpdateStatus::Available(_)) {
                    "Update available"
                } else {
                    "About"
                },
            ),
            "about",
            SideEffect::ToggleAbout,
            focus,
        ));
    }
    if active || view.inputs.is_none() {
        bar = bar.child(button(
            Button::ghost(if view.sidebar_hidden {
                "Show panel"
            } else {
                "Hide panel"
            }),
            "toggle-panel",
            SideEffect::ToggleSidebar,
            focus,
        ));
        let in_camera_panel = view.inputs.is_none()
            && view.tab == super::Tab::Capture
            && !view.sidebar_hidden
            && view.state.is_streaming()
            && view.state.settings.preview_enabled;
        if view.preview_image.is_some() && !in_camera_panel {
            bar = bar.child(button(
                Button::new("Full screen"),
                "fullscreen",
                SideEffect::ToggleFocusPreview,
                focus,
            ));
        }
    }
    bar.into_any_element()
}

pub fn output_panel(
    view: &AppView,
    focus: &mut FocusContext<'_>,
    entity: gpui::Entity<AppView>,
) -> AnyElement {
    let preview_only = view.inputs.as_ref().is_some_and(|i| i.preview_only);
    let settings = &view.state.settings;
    let live = view
        .inputs
        .as_ref()
        .is_some_and(|s| s.published && !s.stopping);
    div()
        .id("local-output-panel")
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(18.))
        .p(px(24.))
        .w(px(300.))
        .flex_shrink_0()
        .bg(SHELL.panel)
        .rounded_lg()
        .child(
            div()
                .font(Fonts::display())
                .text_size(px(19.))
                .child("Video output"),
        )
        .child(div().text_color(Accent::main()).child(if live {
            "CamWisp Camera"
        } else {
            "Preview"
        }))
        .child(
            div()
                .line_height(px(22.))
                .text_color(Text::BODY)
                .child(if live {
                    "Choose CamWisp Camera in your video app. Audio stays off."
                } else if preview_only {
                    "Only you can see the preview. Turn output on to send video to CamWisp Camera."
                } else {
                    "Waiting for video. If output stays unavailable, close other copies of CamWisp."
                }),
        )
        .child(
            div()
                .mt(px(8.))
                .pt(px(16.))
                .border_t_1()
                .border_color(SHELL.border)
                .child("Saved desktop effects apply. Stop the camera to change the input."),
        )
        .child(button(
            Button::new(if preview_only {
                "Turn output on"
            } else {
                "Pause output"
            })
            .disabled(view.inputs.as_ref().is_some_and(|s| s.stopping)),
            "toggle-local-output",
            SideEffect::LocalOutput(preview_only),
            focus,
        ))
        .child(div().h(px(1.)).bg(SHELL.border))
        .child(
            div()
                .text_size(px(17.))
                .font(Fonts::display())
                .child("Framing"),
        )
        .child(button(
            Button::new(if settings.auto_framing {
                "Stop face tracking"
            } else {
                "Track face"
            }),
            "local-tracking",
            SideEffect::SetAutoFraming(!settings.auto_framing),
            focus,
        ))
        .child(button(
            Button::new(if settings.hand_gestures {
                "Disable hand gestures"
            } else {
                "Enable hand gestures"
            }),
            "local-gestures",
            SideEffect::SetHandGestures(!settings.hand_gestures),
            focus,
        ))
        .when(settings.hand_gestures, |el| {
            el.child(
                div()
                    .text_color(Text::BODY)
                    .child("Hold V for zoom, shaka to reset. Focus stays with your webcam."),
            )
            .child(
                Button::ghost(if view.gesture_ref_expanded {
                    "Hide gesture guide"
                } else {
                    "Show gesture guide"
                })
                .id("local-guide")
                .focus_with(Some(focus), "local-guide")
                .on_click(move |_, app| {
                    entity.update(app, |v, cx| {
                        v.gesture_ref_expanded = !v.gesture_ref_expanded;
                        cx.notify();
                    })
                }),
            )
            .when(view.gesture_ref_expanded, |el| {
                el.child(super::panels::local_guide(settings.gesture_mode))
            })
            .children(
                view.inputs
                    .as_ref()
                    .and_then(|i| i.feedback.clone())
                    .map(|t| div().text_color(Accent::main()).child(t)),
            )
        })
        .child(button(
            Button::ghost("Reset framing"),
            "local-wide",
            SideEffect::ResetAutoFraming,
            focus,
        ))
        .child(
            div()
                .text_size(px(17.))
                .font(Fonts::display())
                .child("Background"),
        )
        .child(
            div().flex().flex_wrap().gap(px(8.)).children(
                [
                    ("Off", None),
                    ("Blur", Some(phonecam_media::BackgroundMode::Blur)),
                    (
                        "Studio",
                        Some(phonecam_media::BackgroundMode::Solid(0x163547)),
                    ),
                    (
                        "Green",
                        Some(phonecam_media::BackgroundMode::ChromaKey(0x00B140)),
                    ),
                ]
                .into_iter()
                .map(|(label, mode)| {
                    button(
                        Button::new(label).selected(if settings.portrait_blur {
                            mode == Some(settings.background_mode)
                        } else {
                            mode.is_none()
                        }),
                        label,
                        mode.map(SideEffect::SetBackgroundMode).unwrap_or(
                            SideEffect::SetPortraitBlur(false, settings.portrait_blur_intensity),
                        ),
                        focus,
                    )
                }),
            ),
        )
        .child(
            div()
                .text_size(px(17.))
                .font(Fonts::display())
                .child("Accessories"),
        )
        .child(div().flex().flex_wrap().gap(px(8.)).children(
            phonecam_media::ArOverlayMode::all().iter().map(|&mode| {
                let id = format!("local-ar-{}", mode.display_name());
                Button::new(mode.display_name())
                    .selected(mode == settings.ar_overlay_mode)
                    .id(id.clone())
                    .focus_with(Some(focus), &id)
                    .on_click(move |_, _| push_effect(SideEffect::SetArOverlayMode(mode)))
            }),
        ))
        .child(div().flex_shrink_0().h(px(20.)))
        .into_any_element()
}

pub fn appearance(
    view: &AppView,
    focus: &mut FocusContext<'_>,
    entity: gpui::Entity<AppView>,
) -> AnyElement {
    let hue = view.draft_hue;
    let family = view.draft_font.clone();
    let slider_entity = entity.clone();
    let mut palette = div().flex().items_center().gap(px(10.));
    for (name, color) in [
        ("Mint", 174),
        ("Sky", 213),
        ("Iris", 263),
        ("Rose", 338),
        ("Amber", 36),
    ] {
        let target = entity.clone();
        palette = palette.child(
            Button::new(name)
                .id(name)
                .selected(hue == color)
                .focus_with(Some(focus), name)
                .on_click(move |_, app| {
                    target.update(app, |v, cx| {
                        v.draft_hue = color;
                        cx.notify();
                    })
                }),
        );
    }
    let mut fonts = div().id("font-picker").flex().flex_wrap().gap(px(6.));
    for (i, font) in view.fonts.iter().enumerate() {
        let target = entity.clone();
        let font = font.clone();
        let id = format!("font-{i}");
        fonts = fonts.child(
            Button::new(font.clone())
                .id(id.clone())
                .selected(font == family)
                .focus_with(Some(focus), &id)
                .on_click(move |_, app| {
                    target.update(app, |v, cx| {
                        v.draft_font = font.clone();
                        cx.notify();
                    })
                }),
        );
    }
    let reset = entity.clone();
    div()
        .absolute()
        .inset_0()
        .bg(gpui::black().alpha(0.62))
        .flex()
        .items_center()
        .justify_center()
        .occlude()
        .child(
            div()
                .flex()
                .flex_col()
                .w(px(500.))
                .max_h_full()
                .gap(px(16.))
                .p(px(24.))
                .rounded_xl()
                .bg(SHELL.panel)
                .child(
                    div()
                        .font(Fonts::display())
                        .text_size(px(21.))
                        .child("Appearance"),
                )
                .child(
                    div()
                        .text_color(Accent::main())
                        .child(format!("Accent color   {hue}°")),
                )
                .child(palette)
                .child(
                    Slider::new("accent-hue", hue as f32, 0., 359.)
                        .step(1.)
                        .focus_with(Some(focus), "accent-hue")
                        .on_change(move |x, _, app| {
                            slider_entity.update(app, |v, cx| {
                                v.draft_hue = x.round() as u16;
                                cx.notify();
                            })
                        }),
                )
                .child(div().truncate().child(format!("Interface font   {family}")))
                .child(fonts)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .child(
                            Button::ghost("Reset")
                                .id("appearance-reset")
                                .focus_with(Some(focus), "appearance-reset")
                                .on_click(move |_, app| {
                                    reset.update(app, |v, cx| {
                                        v.draft_hue = 174;
                                        v.draft_font = "Inter".into();
                                        cx.notify();
                                    })
                                }),
                        )
                        .child(div().flex_1())
                        .child(button(
                            Button::new("Cancel"),
                            "appearance-cancel",
                            SideEffect::ToggleAppearance,
                            focus,
                        ))
                        .child(button(
                            Button::primary("Save"),
                            "appearance-save",
                            SideEffect::SaveAppearance(hue, family),
                            focus,
                        )),
                ),
        )
        .into_any_element()
}
