//! Windows source switching. Only a deliberate Start opens a capture device.
use gpui::{AsyncApp, WindowHandle};
use phonecam_app::{
    local_camera::{self, Device},
    runtime::{PublishScratch, Runtime},
};
use phonecam_ui::views::{studio::Inputs, AppView, SideEffect};
use std::{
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

pub struct Controller {
    devices: Vec<Device>,
    scan: Option<thread::JoinHandle<anyhow::Result<Vec<Device>>>>,
    session: Option<Session>,
    android_started: bool,
    local: bool,
    generation: u64,
}
impl Drop for Controller {
    fn drop(&mut self) {
        if let Some(s) = &self.session {
            s.stop();
        }
    }
}
impl Controller {
    pub fn new() -> Self {
        Self {
            devices: Vec::new(),
            scan: Some(thread::spawn(local_camera::list)),
            session: None,
            android_started: false,
            local: true,
            generation: 0,
        }
    }
    fn start(&mut self, device: Device, mut settings: phonecam_ui::views::Settings) {
        settings.preview_enabled = true;
        settings.vcam_enabled = true;
        settings.person_focus = false;
        let runtime = Runtime::new(&settings);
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

    pub fn handle(
        &mut self,
        e: &SideEffect,
        rt: &Arc<Runtime>,
        window: &WindowHandle<AppView>,
        cx: &mut AsyncApp,
    ) -> bool {
        match e {
            SideEffect::UseAndroid if self.local && self.session.is_none() => {
                self.local = false;
                self.devices.clear();
                let _ = rt.input_slots.compare_exchange(
                    usize::MAX,
                    0,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
                let _ = window.update(cx, |app, _, cx| {
                    app.inputs = None;
                    app.sidebar_hidden = false;
                    app.set_tab(phonecam_ui::views::Tab::Setup);
                    cx.notify();
                });
                if !self.android_started {
                    super::start_android(rt);
                    self.android_started = true;
                } else {
                    if rt.state.lock().settings.auto_connect_usb {
                        rt.refresh_usb();
                    }
                    rt.broadcast_state();
                }
            }
            SideEffect::ChooseInput if !self.local => {
                if rt
                    .input_slots
                    .compare_exchange(0, usize::MAX, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                {
                    rt.state
                        .lock()
                        .set_toast("Disconnect your phone before switching cameras.", 3500);
                    rt.bump_state_version();
                    return true;
                }
                self.local = true;
                rt.disarm_pairing();
                rt.stop_track_devices();
                rt.publish_disconnected_slate("Switching input");
                *rt.writer.lock() = None;
                if self.scan.is_none() {
                    self.scan = Some(thread::spawn(local_camera::list));
                }
                let _ = window.update(cx, |app, w, cx| {
                    app.clear_preview_in(Some(w));
                    app.inputs = Some(Inputs {
                        scanning: true,
                        ..Default::default()
                    });
                    cx.notify();
                });
            }
            SideEffect::RefreshInputs
                if self.local && self.scan.is_none() && self.session.is_none() =>
            {
                self.devices.clear();
                self.scan = Some(thread::spawn(local_camera::list));
                let _ = window.update(cx, |app, _, cx| {
                    if let Some(i) = &mut app.inputs {
                        i.names.clear();
                        i.scanning = true;
                        i.message = None;
                        cx.notify();
                    }
                });
            }
            SideEffect::StartLocal(index, g)
                if self.local
                    && *g == self.generation
                    && self.scan.is_none()
                    && self.session.is_none() =>
            {
                if let Some(device) = self.devices.get(*index).cloned() {
                    let settings = rt.state.lock().settings.clone();
                    self.start(device, settings);
                    let _ = window.update(cx, |app, _, cx| {
                        if let Some(i) = &mut app.inputs {
                            i.selected = self.session.as_ref().map(|s| s.name.clone());
                            i.message = None;
                            app.sidebar_hidden = false;
                            cx.notify();
                        }
                    });
                }
            }
            SideEffect::LocalOutput(enabled) => {
                if let Some(s) = self
                    .session
                    .as_ref()
                    .filter(|s| !s.stop.load(Ordering::Acquire))
                {
                    s.runtime.vcam_enabled.store(*enabled, Ordering::Release);
                    if !enabled {
                        s.runtime.publish_disconnected_slate("Local output paused");
                        s.published.store(false, Ordering::Release);
                    }
                    let _ = window.update(cx, |app, _, cx| {
                        if let Some(i) = &mut app.inputs {
                            i.preview_only = !*enabled;
                            i.published = false;
                            cx.notify();
                        }
                    });
                }
            }
            SideEffect::StopLocal => {
                if let Some(s) = &self.session {
                    s.stop();
                }
            }
            SideEffect::ResetAutoFraming if self.local => {
                if let Some(s) = &self.session {
                    s.runtime.reset_auto_framing();
                }
            }
            SideEffect::SetHandGestures(_)
            | SideEffect::SetGestureMode(_)
            | SideEffect::SetAutoFraming(_)
            | SideEffect::SetArOverlayMode(_)
            | SideEffect::SetArOpacity(_)
            | SideEffect::SetPortraitBlur(..)
            | SideEffect::SetBackgroundMode(_)
            | SideEffect::ToggleAbout
            | SideEffect::CheckForUpdates
            | SideEffect::InstallUpdate
            | SideEffect::SetAutoUpdateCheck(_)
            | SideEffect::OpenExternalUrl(_)
            | SideEffect::OpenUpdateUrl(_)
            | SideEffect::ToggleAppearance
            | SideEffect::ToggleFocusPreview
            | SideEffect::ToggleSidebar
            | SideEffect::SaveAppearance(..) => return false,
            _ => return self.local,
        }
        true
    }
    pub fn sync_effects(&self, rt: &Runtime) {
        if let Some(s) = &self.session {
            let settings = rt.state.lock().settings.clone();
            s.runtime.sync_local_effects(&settings);
        }
    }
    pub fn tick(&mut self, window: &WindowHandle<AppView>, cx: &mut AsyncApp) {
        if self.scan.as_ref().is_some_and(|t| t.is_finished()) {
            if let Some(t) = self.scan.take() {
                let result = t.join().ok().and_then(Result::ok);
                if self.local {
                    self.generation = self.generation.wrapping_add(1);
                    let failed = result.is_none();
                    self.devices = result.unwrap_or_default();
                    let _ = window.update(cx, |app, _, cx| {
                        if let Some(i) = &mut app.inputs {
                            i.generation = self.generation;
                            i.scanning = false;
                            i.names = self.devices.iter().map(|d| d.name.clone()).collect();
                            i.message = failed
                                .then(|| "Check camera permissions in Windows Settings.".into());
                            cx.notify();
                        }
                    });
                }
            }
        }
        if self
            .session
            .as_ref()
            .is_some_and(|s| s.worker.is_finished())
        {
            if let Some(s) = self.session.take() {
                s.stop();
                let success = matches!(s.worker.join(), Ok(Ok(())));
                let _ = window.update(cx, |app, w, cx| {
                    app.clear_preview_in(Some(w));
                    if let Some(i) = &mut app.inputs {
                        i.feedback = None;
                        i.selected = None;
                        i.preview_only = false;
                        i.stopping = false;
                        i.published = false;
                        if !success {
                            i.message =
                                Some("Close other camera apps and check camera access.".into());
                        }
                        cx.notify();
                    }
                });
            }
        }
        if let Some(s) = &mut self.session {
            let frame = s.runtime.frames.lock().take();
            if let Some(f) = frame.filter(|_| !s.stop.load(Ordering::Acquire)) {
                s.last_frame = Instant::now();
                let _ = window.update(cx, |app, w, cx| {
                    if let Some(buf) = app.set_preview_in(f.bgra, f.width, f.height, Some(w)) {
                        s.runtime.return_buffer(buf);
                    }
                    if let Some(i) = &mut app.inputs {
                        let state = s.runtime.state.lock();
                        if i.feedback != state.gesture_action {
                            i.feedback = state.gesture_action.clone();
                        }
                        i.published = !i.preview_only && s.published.load(Ordering::Acquire);
                    }
                    cx.notify();
                });
            } else if s.stop.load(Ordering::Acquire)
                || s.last_frame.elapsed() >= Duration::from_secs(3)
            {
                let _ = window.update(cx, |app, w, cx| {
                    let timeout = !s.stop.load(Ordering::Acquire)
                        && stalled(s.last_frame.elapsed(), app.preview_image.is_some());
                    if timeout {
                        s.stop();
                    }
                    if s.stop.load(Ordering::Acquire)
                        && app.inputs.as_ref().is_some_and(|i| !i.stopping)
                    {
                        app.clear_preview_in(Some(w));
                        if let Some(i) = &mut app.inputs {
                            i.stopping = true;
                            if timeout {
                                i.message = Some("Camera timed out. Try another source.".into());
                            }
                        }
                        cx.notify();
                    }
                });
            }
        }
    }
}
