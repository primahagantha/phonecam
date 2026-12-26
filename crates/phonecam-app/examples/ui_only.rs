//! Render the real desktop UI with simulated inputs and no phone paired, without any transport,
//! discovery, camera, device polling, persisted data or side-effect processing.
use gpui::{px, size, App, AppContext, Application, Bounds, WindowBounds, WindowOptions};
use phonecam_ui::views::AppView;

fn main() {
    Application::new().run(|cx: &mut App| {
        cx.text_system()
            .add_fonts(phonecam_ui::bundled_fonts())
            .expect("load app fonts");
        phonecam_ui::bind_keys(cx);
        let compact = std::env::args().any(|s| s == "--compact");
        let bounds = Bounds::centered(
            None,
            if compact {
                size(px(900.), px(640.))
            } else {
                size(px(1080.), px(720.))
            },
            cx,
        );
        let window = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(gpui::TitlebarOptions {
                        title: Some("CamWisp".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                |_, cx| {
                    cx.new(|cx| {
                        let mut view = AppView::new();
                        if !std::env::args().any(|a| a == "--phone") {
                            view.inputs = Some(phonecam_ui::views::studio::Inputs {
                                names: vec![
                                    "Integrated Camera".into(),
                                    "Camera (NVIDIA Broadcast)".into(),
                                ],
                                ..Default::default()
                            });
                        }
                        if std::env::args().any(|a| a == "--appearance") {
                            view.toggle_appearance();
                        }
                        if std::env::args().any(|s| s == "--monitor" || s == "--fullscreen") {
                            if let Some(i) = &mut view.inputs {
                                i.selected = i.names.first().cloned();
                                i.published = true;
                            }
                            // Synthetic SMPTE-style bars for sizing only.
                            let mut data = Vec::with_capacity(640 * 360 * 4);
                            for _ in 0..360 {
                                for x in 0..640 {
                                    let k = (7 - x / 80) as u8;
                                    data.extend_from_slice(&[
                                        (k & 1) * 180,
                                        ((k >> 1) & 1) * 180,
                                        ((k >> 2) & 1) * 180,
                                        255,
                                    ]);
                                }
                            }
                            view.set_preview_in(data, 640, 360, None);
                        }
                        if std::env::args().any(|s| s == "--about" || s == "--update") {
                            view.show_updates = true;
                            if std::env::args().any(|s| s == "--update") {
                                view.state.update_status = phonecam_ui::UpdateStatus::Available(
                                    phonecam_ui::ReleaseInfo {
                                        version: "2.0.0".into(),
                                        tag: "v2.0.0".into(),
                                        url: String::new(),
                                        changelog: "Simulated update. No download.".into(),
                                        published_at: None,
                                    },
                                );
                            }
                        }
                        view.set_focus_handle(cx.focus_handle());
                        // Connected denotes the local service, not a paired phone.
                        view.state.status.connected = true;
                        view.state.core =
                            Some(if view.inputs.is_none() && view.preview_image.is_some() {
                                phonecam_protocol::CoreState {
                                    phase: phonecam_protocol::StreamPhase::Streaming,
                                    device: Some(phonecam_protocol::DeviceIdentity {
                                        device_id: "fixture".into(),
                                        name: "Test pattern".into(),
                                        model: "Simulated".into(),
                                        android_version: 33,
                                    }),
                                    ..Default::default()
                                }
                            } else {
                                phonecam_protocol::CoreState::default()
                            });
                        if std::env::args().any(|s| s == "--guide") {
                            view.state.settings.hand_gestures = true;
                            view.gesture_ref_expanded = true;
                        }
                        view.set_tab(phonecam_ui::views::Tab::Capture);
                        view
                    })
                },
            )
            .expect("open CamWisp UI");
        window
            .update(cx, |app, w, _| {
                if let Some(handle) = app.focus_handle.as_ref() {
                    w.focus(handle);
                }
                #[cfg(windows)]
                if let Some(hwnd) = phonecam_app::tray::hwnd_of(w) {
                    phonecam_app::tray::set_window_icon(hwnd);
                }
            })
            .expect("set CamWisp icon");
        cx.activate(true);
        if std::env::args().any(|s| s == "--fullscreen") {
            window
                .update(cx, |app, w, cx| {
                    app.fullscreen(w);
                    cx.notify();
                })
                .expect("fullscreen simulation");
        }
    });
}
