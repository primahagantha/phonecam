//! Opt-in camera-only window. Never starts the phone runtime or effect pumps.
use gpui::{
    div, img, prelude::*, px, size, App, Application, Bounds, Context, ObjectFit, Window,
    WindowBounds, WindowOptions,
};
use phonecam_app::{
    local_camera::{self, Device},
    runtime::{PublishScratch, Runtime},
    tray,
};
use phonecam_ui::{
    theme::{Fonts, Text, SHELL},
    views::{
        state::Settings,
        widgets::{Button, FocusContext},
        AppView,
    },
};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

fn stalled(elapsed: Duration, got_frame: bool) -> bool {
    elapsed >= Duration::from_secs(if got_frame { 3 } else { 15 })
}

#[test]
fn local_camera_watchdog_allows_startup_then_stops_stale_video() {
    assert!(!stalled(Duration::from_secs(14), false));
    assert!(stalled(Duration::from_secs(15), false));
    assert!(!stalled(Duration::from_millis(2999), true));
    assert!(stalled(Duration::from_secs(3), true));
}

struct Session {
    name: String,
    last_frame: Instant,
    runtime: Arc<Runtime>,
    stop: Arc<AtomicBool>,
    published: Arc<AtomicBool>,
    worker: thread::JoinHandle<anyhow::Result<()>>,
}

impl Session {
    fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        self.runtime.vcam_enabled.store(false, Ordering::Release);
        self.runtime
            .publish_disconnected_slate("Local camera stopped");
    }
}

struct LocalView {
    settings: Settings,
    devices: Vec<Device>,
    scan: Option<thread::JoinHandle<anyhow::Result<Vec<Device>>>>,
    session: Option<Session>,
    preview: AppView,
    message: String,
    focus: HashMap<String, gpui::FocusHandle>,
}

impl Drop for LocalView {
    fn drop(&mut self) {
        if let Some(session) = &self.session {
            session.stop();
        }
    }
}

impl LocalView {
    fn scan(&mut self) {
        if self.session.is_some() || self.scan.is_some() {
            return;
        }
        self.devices.clear();
        self.focus.clear();
        self.message = "Looking for Windows cameras…".into();
        self.scan = Some(thread::spawn(local_camera::list));
    }

    fn start(&mut self, device: Device) {
        if self.session.is_some() || self.scan.is_some() {
            return;
        }
        let runtime = Runtime::new(&self.settings);
        let stop = Arc::new(AtomicBool::new(false));
        let published = Arc::new(AtomicBool::new(false));
        let name = device.name.clone();
        let worker = {
            let runtime = runtime.clone();
            let stop = stop.clone();
            let published = published.clone();
            thread::spawn(move || {
                let mut scratch = PublishScratch::default();
                let result = local_camera::capture(&device, &stop, |planes| {
                    if !stop.load(Ordering::Acquire) {
                        published.store(
                            runtime.publish_local(planes, &mut scratch),
                            Ordering::Release,
                        );
                    }
                    Ok(())
                });
                runtime.publish_disconnected_slate("Local camera ended");
                result
            })
        };
        self.session = Some(Session {
            name,
            last_frame: Instant::now(),
            runtime,
            stop,
            published,
            worker,
        });
    }

    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.scan.as_ref().is_some_and(|scan| scan.is_finished()) {
            if let Some(scan) = self.scan.take() {
                self.message = match scan.join() {
                    Ok(Ok(devices)) => {
                        self.devices = devices;
                        if self.devices.is_empty() {
                            "No camera found. Connect a webcam or start a virtual camera, then refresh."
                        } else {
                            "Start a source to send video to CamWisp Camera. Audio stays off."
                        }
                    }
                    _ => "Windows could not list cameras. Check camera permissions and refresh.",
                }.into();
                cx.notify();
            }
        }
        if self
            .session
            .as_ref()
            .is_some_and(|s| s.worker.is_finished())
        {
            if let Some(s) = self.session.take() {
                s.stop();
                self.preview.clear_preview_in(Some(window));
                self.message = match s.worker.join() {
                    Ok(Ok(())) => "Camera stopped. Choose a source to start again.".into(),
                    _ => {
                        "Camera unavailable. Check camera permissions or try another source.".into()
                    }
                };
                cx.notify();
            }
        }
        if let Some(s) = &mut self.session {
            let frame = s.runtime.frames.lock().take();
            if let Some(frame) = frame.filter(|_| !s.stop.load(Ordering::Acquire)) {
                s.last_frame = Instant::now();
                if let Some(buf) =
                    self.preview
                        .set_preview_in(frame.bgra, frame.width, frame.height, Some(window))
                {
                    s.runtime.return_buffer(buf);
                }
                cx.notify();
            } else if !s.stop.load(Ordering::Acquire)
                && stalled(s.last_frame.elapsed(), self.preview.preview_image.is_some())
            {
                s.stop();
                self.preview.clear_preview_in(Some(window));
                cx.notify();
            }
        }
    }
}

impl Render for LocalView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.weak_entity();
        let mut focus = FocusContext::new(&mut self.focus, cx);
        let root = div()
            .size_full()
            .flex()
            .flex_col()
            .p(px(24.))
            .gap(px(16.))
            .bg(SHELL.base)
            .font(Fonts::sans())
            .text_color(Text::BODY)
            .text_size(px(14.));
        if let Some(s) = &self.session {
            let stopping = s.stop.load(Ordering::Acquire);
            let status = if stopping {
                "Output stopped. Close this window if the camera does not respond."
            } else if self.preview.preview_image.is_none() {
                "Opening camera…"
            } else if s.published.load(Ordering::Acquire) {
                "Video published. Select CamWisp Camera in your calling app."
            } else {
                "Preview only. Check virtual camera setup in Output."
            };
            let stage = div()
                .flex_1()
                .min_h_0()
                .bg(SHELL.stage)
                .rounded_lg()
                .overflow_hidden();
            let stage = match self.preview.preview_image.as_ref().filter(|_| !stopping) {
                Some(frame) => stage.child(
                    img(frame.clone())
                        .size_full()
                        .object_fit(ObjectFit::Contain),
                ),
                None => stage,
            };
            return root
                .child(
                    div()
                        .text_size(px(20.))
                        .text_color(Text::PRIMARY)
                        .child(s.name.clone()),
                )
                .child(stage)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(status)
                        .child(
                            Button::primary("Stop camera")
                                .id("local-stop")
                                .focus_with(Some(&mut focus), "local-stop")
                                .disabled(stopping)
                                .on_click(move |_, cx| {
                                    let _ = entity.update(cx, |view, cx| {
                                        if let Some(s) = &view.session {
                                            s.stop();
                                        }
                                        cx.notify();
                                    });
                                }),
                        ),
                );
        }
        let refresh = entity.clone();
        let mut list = div()
            .id("local-camera-list")
            .flex()
            .flex_col()
            .gap(px(12.))
            .overflow_y_scroll()
            .flex_1();
        for (index, device) in self.devices.iter().enumerate() {
            let id = format!("camera-{index}");
            let device = device.clone();
            let target = entity.clone();
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(16.))
                    .py(px(12.))
                    .border_b_1()
                    .border_color(SHELL.border)
                    .child(device.name.clone())
                    .child(
                        Button::new("Start camera")
                            .id(id.clone())
                            .focus_with(Some(&mut focus), &id)
                            .on_click(move |_, cx| {
                                let _ = target.update(cx, |view, cx| {
                                    view.start(device.clone());
                                    cx.notify();
                                });
                            }),
                    ),
            );
        }
        let refresh_button = Button::new("Refresh")
            .id("refresh")
            .focus_with(Some(&mut focus), "refresh")
            .disabled(self.scan.is_some())
            .on_click(move |_, cx| {
                let _ = refresh.update(cx, |view, cx| {
                    view.scan();
                    cx.notify();
                });
            });
        let title = div()
            .text_size(px(22.))
            .text_color(Text::PRIMARY)
            .child("Windows cameras");
        let hint = "Saved desktop effects apply. Reopen CamWisp normally for Android.";
        root.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(title)
                .child(refresh_button),
        )
        .child(self.message.clone())
        .child(list)
        .child(div().text_color(Text::MUTED).child(hint))
    }
}

pub fn run(mut settings: Settings) {
    settings.preview_enabled = true;
    settings.vcam_enabled = true;
    settings.person_focus = false;
    settings.hand_gestures = false;
    Application::new().run(move |cx: &mut App| {
        let _ = cx.text_system().add_fonts(phonecam_ui::bundled_fonts());
        phonecam_ui::bind_keys(cx);
        let bounds = Bounds::centered(None, size(px(880.), px(620.)), cx);
        let Ok(handle) = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(550.), px(370.))),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("CamWisp · Local camera".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            |window, cx| {
                window.on_window_should_close(cx, |_, cx| {
                    cx.quit();
                    true
                });
                if let Some(hwnd) = tray::hwnd_of(window) {
                    tray::set_window_icon(hwnd);
                }
                cx.new(|_| {
                    let mut view = LocalView {
                        settings,
                        devices: Vec::new(),
                        scan: None,
                        session: None,
                        preview: AppView::new(),
                        message: String::new(),
                        focus: HashMap::new(),
                    };
                    view.scan();
                    view
                })
            },
        ) else {
            cx.quit();
            return;
        };
        cx.spawn(async move |cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(30))
                .await;
            if handle
                .update(cx, |view, window, cx| view.tick(window, cx))
                .is_err()
            {
                break;
            }
        })
        .detach();
        cx.activate(true);
    });
}
