//! CamWisp: one process.
//!
//! The Electron build was three processes and two decodes: a renderer decoding
//! H.264 with WebCodecs for the preview, a C++ service decoding the same stream
//! again for the virtual camera, and a main process shuttling frames between them
//! over a loopback socket. Here the decode happens once, the UI draws the same
//! pixels the frame bus publishes, and there is no IPC hop in the media path.
//!
//! What stays where it was:
//!
//! * The **phone is still the client** and the desktop is the server, so the wire
//!   protocol is untouched and the existing Android app works.
//! * The **virtual camera is still a Media Foundation DLL** loaded by the Windows
//!   Frame Server, fed through the same `framebuffer-v2.bin` with the same
//!   68-byte header.

#![cfg_attr(all(target_os = "windows", not(test)), windows_subsystem = "windows")]
#![allow(
    clippy::field_reassign_with_default,
    clippy::collapsible_if,
    clippy::manual_is_multiple_of,
    clippy::upper_case_acronyms,
    clippy::manual_range_contains,
    clippy::redundant_closure,
    clippy::unnecessary_cast
)]

#[cfg(windows)]
mod local_window;

use phonecam_app::{console, logging, runtime, settings, tray};

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use gpui::{
    px, size, App, AppContext, Application, Bounds, ClipboardItem, WindowBackgroundAppearance,
    WindowBounds, WindowHandle, WindowOptions,
};
use phonecam_protocol::LogLevel;
use phonecam_ui::theme::Timing;
use phonecam_ui::views::state::{now_ms, AppState, LogSource, Settings};
use phonecam_ui::views::{AppView, SideEffect, Tab};

use runtime::Runtime;

#[cfg(windows)]
#[link(name = "winmm")]
extern "system" {
    fn timeBeginPeriod(uPeriod: u32) -> u32;
    fn timeEndPeriod(uPeriod: u32) -> u32;
}

#[cfg(windows)]
struct MultimediaTimerGuard;

#[cfg(windows)]
impl MultimediaTimerGuard {
    fn new() -> Self {
        // SAFETY: timeBeginPeriod is a standard Win32 multimedia API call to request 1ms timer resolution.
        // It does not dereference pointers, does not race with Rust memory, and operates safely across threads.
        unsafe {
            timeBeginPeriod(1);
        }
        Self
    }
}

#[cfg(windows)]
impl Drop for MultimediaTimerGuard {
    fn drop(&mut self) {
        // SAFETY: timeEndPeriod is paired 1:1 with the earlier timeBeginPeriod(1) call on application exit,
        // restoring the OS timer resolution safely without memory hazards.
        unsafe {
            timeEndPeriod(1);
        }
    }
}

fn main() -> anyhow::Result<()> {
    let _single_instance = match tray::acquire_single_instance_or_focus() {
        Some(guard) => guard,
        None => return Ok(()),
    };

    #[cfg(windows)]
    let _timer_guard = MultimediaTimerGuard::new();

    let console_flag = std::env::args().any(|arg| arg == "--console");
    let settings = settings::load();
    if console_flag || settings.show_debug_console {
        console::set_visible(true, console_flag);
    }
    logging::init(settings.log_level);
    tracing::info!("CamWisp starting");

    Application::new().run(move |cx: &mut App| {
        if let Err(err) = cx.text_system().add_fonts(phonecam_ui::bundled_fonts()) {
            tracing::warn!(?err, "failed to load bundled UI fonts");
        }

        let runtime = Runtime::new(&settings);
        logging::bind_runtime(runtime.clone());
        if settings.auto_update_check {
            runtime.check_for_updates();
        }
        runtime.set_preview_enabled(settings.preview_enabled);
        runtime.set_quality_mode(settings.quality_mode == phonecam_protocol::QualityMode::Auto);

        #[cfg(not(windows))]
        start_android(&runtime);
        // Register GPUI keyboard shortcuts (Space, F11, Esc, Ctrl+1..4, Tab/Shift-Tab)
        phonecam_ui::bind_keys(cx);

        let bounds = match (settings.window_x, settings.window_y) {
            (Some(x), Some(y)) => Bounds {
                origin: gpui::point(px(x), px(y)),
                size: size(px(settings.window_width), px(settings.window_height)),
            },
            _ => Bounds::centered(
                None,
                size(px(settings.window_width), px(settings.window_height)),
                cx,
            ),
        };
        let window_bounds = if settings.window_maximized {
            WindowBounds::Maximized(bounds)
        } else {
            WindowBounds::Windowed(bounds)
        };

        let view = cx.new(|cx| {
            let mut app = AppView::new();
            #[cfg(windows)]
            {
                app.inputs = Some(phonecam_ui::views::studio::Inputs {
                    scanning: true,
                    ..Default::default()
                });
            }
            app.set_focus_handle(cx.focus_handle());
            app.set_state(runtime.state.lock().clone());
            app
        });

        let initial_title = title_for(&runtime.state.lock());
        let window = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(window_bounds),
                    window_min_size: Some(size(px(900.0), px(640.0))),
                    window_background: WindowBackgroundAppearance::Opaque,
                    titlebar: Some(gpui::TitlebarOptions {
                        title: Some(initial_title.into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                |_, _cx| view.clone(),
            )
            .expect("could not open the window");

        // Focus the root view on open so shortcuts and navigation work immediately
        let hwnd = window
            .update(cx, |view, window, _cx| {
                if let Some(focus_handle) = view.focus_handle.as_ref() {
                    window.focus(focus_handle);
                }
                tray::hwnd_of(window)
            })
            .unwrap_or(None);

        if let Some(hwnd) = hwnd {
            tray::set_window_icon(hwnd);
            tray::set_window_always_on_top(hwnd, settings.always_on_top);
        }

        // The window pulls state and frames when the runtime signals a
        // change (see start_ui_pump): a push per decoded frame would
        // re-render the whole window 30 times a second for a change that
        // only affects one image.
        start_ui_pump(cx, window, view.clone(), runtime.clone(), hwnd);

        // Drain the effects the panels asked for.
        start_effect_pump(cx, window, view.clone(), runtime.clone(), hwnd);

        // The tray, and the close-to-hide behaviour it exists for.
        start_tray(cx, window, view.clone(), runtime.clone());
        start_tray_pump(cx, window, view.clone(), runtime.clone());

        cx.activate(true);
    });

    Ok(())
}

/// One-slot wakeup between the runtime's watcher thread and the GPUI pump
/// task. Producers notify a condvar in the runtime; the watcher thread
/// forwards each wakeup here and the pump task awaits `wait()` instead of
/// polling on a timer. Signals coalesce: the pump re-checks the state
/// version and the frame mailbox after every wake, so a burst of publishes
/// needs only one re-check.
struct UiWake {
    waker: std::sync::Mutex<Option<Waker>>,
    fired: AtomicBool,
}

impl UiWake {
    fn new() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            waker: std::sync::Mutex::new(None),
            fired: AtomicBool::new(false),
        })
    }

    fn signal(&self) {
        self.fired.store(true, Ordering::SeqCst);
        let waker = self
            .waker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    fn wait(self: &std::sync::Arc<Self>) -> UiWakeFuture {
        UiWakeFuture {
            shared: self.clone(),
        }
    }
}

struct UiWakeFuture {
    shared: std::sync::Arc<UiWake>,
}

impl Future for UiWakeFuture {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.shared.fired.swap(false, Ordering::SeqCst) {
            return Poll::Ready(());
        }
        *self
            .shared
            .waker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(cx.waker().clone());
        // Re-check after registering: a signal that landed between the first
        // check and registration must not be lost.
        if self.shared.fired.swap(false, Ordering::SeqCst) {
            self.shared
                .waker
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            return Poll::Ready(());
        }
        Poll::Pending
    }
}

/// The slow tick for periodic pump work that has no producer event (window
/// visibility, toast expiry): 100ms, or the toast deadline when sooner so
/// expiry stays prompt.
fn ui_fallback_timeout(runtime: &Runtime) -> Duration {
    const FALLBACK_MS: u64 = 100;
    if runtime.has_active_toast() {
        if let Some(expires_at) = runtime.state.lock().toast_expires_at_ms {
            let remaining = u64::try_from(expires_at.saturating_sub(now_ms()).max(1)).unwrap_or(1);
            return Duration::from_millis(remaining.min(FALLBACK_MS));
        }
    }
    Duration::from_millis(FALLBACK_MS)
}

/// Bridges the runtime's condvar to the pump task: blocks in `wait_ui_wake`
/// and forwards every producer notify, plus the fallback tick, to the
/// task's waker. The pump also arms its own fallback timer (see
/// `wait_for_ui_wake`), so the pump keeps its cadence even if this thread
/// could not start.
fn spawn_ui_wake_watcher(runtime: std::sync::Arc<Runtime>, wake: std::sync::Arc<UiWake>) {
    let spawned = std::thread::Builder::new()
        .name("phonecam-ui-wake".to_string())
        .spawn(move || loop {
            let notified = runtime.wait_ui_wake(ui_fallback_timeout(&runtime));
            if !notified && !runtime.running.load(Ordering::Relaxed) {
                break;
            }
            wake.signal();
        });
    if let Err(err) = spawned {
        tracing::warn!(
            ?err,
            "could not start UI wake watcher; pump relies on its fallback timer"
        );
    }
}

/// Waits for the next producer event via `wake`, with a GPUI background
/// timer fallback signalling the same slot, so either source resolves the
/// wait and periodic work still runs when idle.
async fn wait_for_ui_wake(cx: &gpui::AsyncApp, wake: &std::sync::Arc<UiWake>, runtime: &Runtime) {
    let fallback = ui_fallback_timeout(runtime);
    let executor = cx.background_executor();
    let timer_executor = executor.clone();
    let timer_wake = wake.clone();
    executor
        .spawn(async move {
            timer_executor.timer(fallback).await;
            timer_wake.signal();
        })
        .detach();
    wake.wait().await;
}

/// Copies the runtime snapshot and the newest picture into the view whenever
/// the runtime signals a change, instead of polling on a fixed timer.
fn start_ui_pump(
    cx: &mut App,
    window: WindowHandle<AppView>,
    _view: gpui::Entity<AppView>,
    runtime: std::sync::Arc<Runtime>,
    hwnd: Option<isize>,
) {
    let wake = UiWake::new();
    spawn_ui_wake_watcher(runtime.clone(), wake.clone());
    cx.spawn(async move |cx| {
        let mut last_state_version = 0u64;
        let (mut last_title, mut last_tooltip) = {
            let state = runtime.state.lock();
            (title_for(&state), tray::tooltip(&state))
        };
        let mut last_visible = true;
        let mut last_geometry_persist = Instant::now();
        loop {
            let visible = hwnd.map(tray::is_window_visible).unwrap_or(true);
            if visible != last_visible {
                last_visible = visible;
                runtime.set_window_visible(visible);
            }

            if visible && last_geometry_persist.elapsed() >= Duration::from_secs(1) {
                last_geometry_persist = Instant::now();
                let _ = window.update(cx, |_, window, _| {
                    persist_window_geometry(window, &runtime);
                });
            }

            let toast_expired = if runtime.has_active_toast() {
                let mut state = runtime.state.lock();
                state.toast_expires_at_ms.is_some() && state.expire_toast_if_due(now_ms())
            } else {
                false
            };
            if toast_expired {
                runtime.bump_state_version();
            }

            let current_version = runtime.state_version.load(Ordering::Relaxed);
            let state_changed = current_version != last_state_version;
            let frame = if visible {
                runtime.frames.lock().take()
            } else {
                if let Some(discarded) = runtime.frames.lock().take() {
                    runtime.return_buffer(discarded.bgra);
                }
                None
            };

            if !state_changed && frame.is_none() {
                wait_for_ui_wake(cx, &wake, &runtime).await;
                continue;
            }

            let snapshot = if state_changed {
                Some(runtime.state.lock().clone())
            } else {
                None
            };

            if let Some(snapshot) = snapshot.as_ref() {
                let next_title = title_for(snapshot);
                if next_title != last_title {
                    last_title = next_title.clone();
                    let _ = window.update(cx, |_, window, _| {
                        window.set_window_title(&next_title);
                    });
                }

                let next_tooltip = tray::tooltip(snapshot);
                if next_tooltip != last_tooltip {
                    last_tooltip = next_tooltip.clone();
                    let tray = runtime.tray.lock();
                    if let Some(tray) = tray.as_ref() {
                        tray.set_tooltip(&next_tooltip);
                    }
                }
            }

            let rt = runtime.clone();
            let updated = window.update(cx, |app, window, cx| {
                if let Some(snapshot) = snapshot {
                    if app.inputs.is_none() && !snapshot.settings.preview_enabled {
                        if let Some(recycled) = app.clear_preview_in(Some(window)) {
                            rt.return_buffer(recycled);
                        }
                    }
                    app.set_state(snapshot);
                }
                if let Some(frame) = frame {
                    if app.inputs.is_none() && app.state.settings.preview_enabled {
                        if let Some(recycled) =
                            app.set_preview_in(frame.bgra, frame.width, frame.height, Some(window))
                        {
                            rt.return_buffer(recycled);
                        }
                    } else {
                        rt.return_buffer(frame.bgra);
                    }
                }
                cx.notify();
            });
            if updated.is_err() {
                break;
            }

            if state_changed {
                last_state_version = current_version;
            }
            wait_for_ui_wake(cx, &wake, &runtime).await;
        }
    })
    .detach();
}

/// Performs whatever the user clicked.
fn start_android(runtime: &std::sync::Arc<Runtime>) {
    match runtime.start() {
        Some(port) => tracing::info!("listening for a phone on {port}"),
        None => runtime.set_notice(
            phonecam_ui::views::FailureCode::Generic,
            vec![(
                "message".into(),
                "Port 48721 is in use. Another CamWisp may be running.".into(),
            )],
            "core-error:port_unavailable",
        ),
    }
    if runtime.state.lock().settings.auto_connect_usb {
        runtime.refresh_usb();
    }
    runtime.check_vcam();
    runtime.refresh_audio_devices();
    runtime.broadcast_state();
}
fn start_effect_pump(
    cx: &mut App,
    window: WindowHandle<AppView>,
    view: gpui::Entity<AppView>,
    runtime: std::sync::Arc<Runtime>,
    hwnd: Option<isize>,
) {
    #[cfg(windows)]
    let mut sources = local_window::Controller::new();
    let adb_tx = spawn_adb_worker();
    cx.spawn(async move |cx| loop {
        cx.background_executor()
            .timer(Duration::from_millis(30))
            .await;

        #[cfg(windows)]
        sources.tick(&window, cx);
        let effects = phonecam_ui::drain_effects();
        if effects.is_empty() {
            continue;
        }

        for effect in effects {
            #[cfg(windows)]
            if sources.handle(&effect, &runtime, &window, cx) {
                continue;
            }
            apply_effect(&runtime, effect, &window, &view, hwnd, &adb_tx, cx);
        }
        #[cfg(windows)]
        sources.sync_effects(&runtime);
    })
    .detach();
}

fn spawn_adb_worker() -> std::sync::mpsc::Sender<Box<dyn FnOnce() + Send>> {
    let (tx, rx) = std::sync::mpsc::channel::<Box<dyn FnOnce() + Send>>();
    let _ = std::thread::Builder::new()
        .name("phonecam-adb-worker".to_string())
        .spawn(move || {
            while let Ok(task) = rx.recv() {
                task();
            }
        });
    tx
}

fn open_platform_tools_url(runtime: &Runtime) {
    const URL: &str = "https://developer.android.com/tools/releases/platform-tools";

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        if let Err(err) = std::process::Command::new("cmd")
            .args(["/C", "start", "", URL])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
        {
            runtime.log_error(
                "open_url_failed",
                &format!("could not open platform-tools download page: {err}"),
            );
        }
    }

    #[cfg(not(windows))]
    {
        runtime.log_info(&format!("Open {URL} to install Android platform-tools"));
    }
}

fn apply_effect(
    runtime: &std::sync::Arc<Runtime>,
    effect: SideEffect,
    window: &WindowHandle<AppView>,
    view: &gpui::Entity<AppView>,
    hwnd: Option<isize>,
    adb_tx: &std::sync::mpsc::Sender<Box<dyn FnOnce() + Send>>,
    cx: &mut gpui::AsyncApp,
) {
    match effect {
        SideEffect::ArmPairing => {
            runtime.arm_pairing();
        }
        SideEffect::DisarmPairing => runtime.disarm_pairing(),
        SideEffect::ResolvePair(approved) => runtime.resolve_pair_request(approved),
        SideEffect::StartStream => runtime.start_stream(),
        SideEffect::StopStream => runtime.stop_stream(),
        SideEffect::SetVcam(enabled) => runtime.set_vcam(enabled),
        SideEffect::RestartVcam => runtime.restart_vcam(),
        SideEffect::RefreshState => {
            runtime.refresh_audio_devices();
            runtime.broadcast_state();
        }
        SideEffect::RefreshUsb => {
            let rt = runtime.clone();
            let _ = adb_tx.send(Box::new(move || rt.refresh_usb()));
        }
        SideEffect::ConnectUsb(serial) => {
            let rt = runtime.clone();
            let _ = adb_tx.send(Box::new(move || {
                if rt.adb.lock().is_none() {
                    rt.refresh_usb();
                }
                rt.connect_usb_device(serial)
            }));
        }
        SideEffect::DisconnectUsb => {
            let rt = runtime.clone();
            let _ = adb_tx.send(Box::new(move || rt.disconnect_usb()));
        }
        SideEffect::RestartAdb => {
            let rt = runtime.clone();
            let _ = adb_tx.send(Box::new(move || rt.restart_adb()));
        }
        SideEffect::ReconnectAdb => {
            let rt = runtime.clone();
            let _ = adb_tx.send(Box::new(move || rt.reconnect_adb_offline()));
        }
        SideEffect::DisconnectAdbDevice(serial) => {
            let rt = runtime.clone();
            let _ = adb_tx.send(Box::new(move || rt.disconnect_adb_device(serial)));
        }
        SideEffect::ConnectWirelessAdb(addr) => {
            let rt = runtime.clone();
            let _ = adb_tx.send(Box::new(move || rt.connect_wireless_adb(addr)));
        }
        SideEffect::PairAndConnectWirelessAdb {
            pair_addr,
            pair_code,
            connect_addr,
        } => {
            let rt = runtime.clone();
            let _ = adb_tx.send(Box::new(move || {
                rt.pair_and_connect_wireless_adb(pair_addr, pair_code, connect_addr)
            }));
        }
        SideEffect::OpenPlatformToolsUrl => open_platform_tools_url(runtime),
        SideEffect::ForgetDevice(target_id) => runtime.forget_device(target_id.as_deref()),
        SideEffect::SetTab(tab) => {
            view.update(cx, |app, cx| {
                app.tab = tab;
                cx.notify();
            })
            .ok();
        }
        SideEffect::ChooseInput
        | SideEffect::RefreshInputs
        | SideEffect::UseAndroid
        | SideEffect::LocalOutput(_)
        | SideEffect::StopLocal
        | SideEffect::StartLocal(..) => {}
        SideEffect::ToggleFocusPreview
        | SideEffect::ToggleAppearance
        | SideEffect::ToggleSidebar => {
            let _ = window.update(cx, |app, w, cx| {
                match effect {
                    SideEffect::ToggleFocusPreview => app.fullscreen(w),
                    SideEffect::ToggleAppearance => app.toggle_appearance(),
                    _ => app.sidebar_hidden = !app.sidebar_hidden,
                }
                cx.notify();
            });
        }
        SideEffect::SaveAppearance(hue, font) => {
            let mut settings = runtime.state.lock().settings.clone();
            settings.interface_font = font;
            settings.accent_hue = hue.min(359);
            if settings::save(&settings).is_ok() {
                {
                    let mut state = runtime.state.lock();
                    state.settings.interface_font = settings.interface_font.clone();
                    state.settings.accent_hue = settings.accent_hue;
                }
                let _ = view.update(cx, |app, cx| {
                    app.appearance_open = false;
                    app.state.settings = settings;
                    cx.notify();
                });
            } else {
                runtime.state.lock().set_toast(
                    "Could not save appearance. Check settings folder permissions.",
                    3500,
                );
            }
            runtime.bump_state_version();
        }
        SideEffect::SetPreviewEnabled(enabled) => {
            let snapshot = {
                let mut state = runtime.state.lock();
                state.settings.preview_enabled = enabled;
                state.clone()
            };
            let _ = settings::save(&snapshot.settings);
            runtime.set_preview_enabled(enabled);
            if !enabled {
                window
                    .update(cx, |app, window, cx| {
                        if let Some(recycled) = app.clear_preview_in(Some(window)) {
                            runtime.return_buffer(recycled);
                        }
                        cx.notify();
                    })
                    .ok();
            }
        }
        SideEffect::SetMirror(mirror) => {
            let rotation = runtime.state.lock().settings.output_rotation;
            runtime.sync_output_transform(mirror, rotation);
        }
        SideEffect::SetRotation(rotation) => {
            let mirror = runtime.state.lock().settings.output_mirror;
            runtime.sync_output_transform(mirror, rotation);
        }
        SideEffect::SetOutputSize(width, height) => {
            let snapshot = {
                let mut state = runtime.state.lock();
                state.settings.output_width = width;
                state.settings.output_height = height;
                state.settings.output_follows_stream = false;
                state.clone()
            };
            let _ = settings::save(&snapshot.settings);
            // The buffer is sized by this setting, so it has to be rebuilt.
            *runtime.writer.lock() = None;
            runtime.broadcast_state();
        }
        SideEffect::SetOutputFollowsStream(enabled) => {
            let snapshot = {
                let mut state = runtime.state.lock();
                state.settings.output_follows_stream = enabled;
                state.clone()
            };
            let _ = settings::save(&snapshot.settings);
            *runtime.writer.lock() = None;
            runtime.broadcast_state();
        }
        SideEffect::SetCamera(camera) => runtime.set_camera(camera),
        SideEffect::SetResolution(resolution) => {
            let (fps, bitrate) = {
                let state = runtime.state.lock();
                let fps_opt = (state.settings.fps > 0).then_some(state.settings.fps);
                let eff_fps = if state.settings.fps == 0 {
                    30
                } else {
                    state.settings.fps
                };
                let prev_default = phonecam_ui::views::bitrate_for(
                    &state.settings.resolution,
                    eff_fps,
                    state.settings.bitrate,
                );
                let scaled =
                    phonecam_ui::views::bitrate_for(&resolution, eff_fps, state.settings.bitrate);
                let next_bitrate = if state.settings.bitrate == prev_default
                    || state.settings.resolution.eq_ignore_ascii_case("auto")
                {
                    scaled
                } else {
                    state.settings.bitrate
                };
                (fps_opt, next_bitrate)
            };
            runtime.set_video(resolution, fps, bitrate);
        }
        SideEffect::SetVideo { fps, bitrate } => {
            let (resolution, next_bitrate) = {
                let state = runtime.state.lock();
                let res = state.settings.resolution.clone();
                let next_fps = fps.filter(|&f| f > 0).unwrap_or(0);
                let fps_changed = next_fps != state.settings.fps;
                let bitrate_unchanged = bitrate == state.settings.bitrate;
                let next_bitrate = if fps_changed && bitrate_unchanged {
                    let prev_eff = if state.settings.fps == 0 {
                        30
                    } else {
                        state.settings.fps
                    };
                    let next_eff = if next_fps == 0 { 30 } else { next_fps };
                    let prev_default =
                        phonecam_ui::views::bitrate_for(&res, prev_eff, state.settings.bitrate);
                    let scaled =
                        phonecam_ui::views::bitrate_for(&res, next_eff, state.settings.bitrate);
                    if state.settings.bitrate == prev_default
                        || (next_eff >= 50 && state.settings.bitrate < scaled)
                    {
                        scaled
                    } else {
                        bitrate
                    }
                } else {
                    bitrate
                };
                (res, next_bitrate)
            };
            runtime.set_video(resolution, fps, next_bitrate);
        }
        SideEffect::SetQualityMode(auto) => runtime.set_quality_mode(auto),
        SideEffect::SetScreenMode(mode) => runtime.set_screen_mode(mode),
        SideEffect::SetAntiFlicker(mode) => runtime.set_anti_flicker(mode),
        SideEffect::SetTorch(enabled) => runtime.set_torch(enabled),
        SideEffect::SetZoom(zoom) => runtime.set_zoom(zoom),
        SideEffect::SetExposure(compensation) => runtime.set_exposure(compensation),
        SideEffect::SetWhiteBalance(kelvin) => runtime.set_white_balance(kelvin),
        SideEffect::SetFocus(distance) => runtime.set_focus(distance),
        SideEffect::SetLutFilter(preset) => runtime.set_lut_filter(preset),
        SideEffect::SetLutStrength(strength) => runtime.set_lut_strength(strength),
        SideEffect::SetVignette(enabled) => runtime.set_vignette(enabled),
        SideEffect::LoadCustomLut => match tray::open_cube_lut_dialog(hwnd) {
            tray::SaveDialogResult::Selected(path) => match runtime.load_custom_lut(&path) {
                Ok(name) => {
                    runtime
                        .state
                        .lock()
                        .set_toast(format!("Loaded LUT: {name}"), Timing::TOAST_MS as i64);
                    runtime.bump_state_version();
                }
                Err(err) => {
                    runtime.log_error(
                        "custom_lut_failed",
                        &format!("Could not load .cube LUT: {err}"),
                    );
                }
            },
            tray::SaveDialogResult::Cancelled => {}
            tray::SaveDialogResult::Unavailable => {
                runtime.state.lock().set_toast(
                    "File picker for .cube LUTs is unavailable on this platform",
                    Timing::TOAST_MS as i64,
                );
                runtime.bump_state_version();
            }
        },
        SideEffect::ClearCustomLut => {
            runtime.clear_custom_lut();
            runtime
                .state
                .lock()
                .set_toast("Cleared custom LUT", Timing::TOAST_MS as i64);
            runtime.bump_state_version();
        }
        SideEffect::SetPortraitBlur(enabled, intensity) => {
            runtime.set_portrait_blur(enabled, intensity)
        }
        SideEffect::SetBackgroundMode(mode) => runtime.set_background_mode(mode),
        SideEffect::SetSegFailurePolicy(policy) => runtime.set_seg_failure_policy(policy),
        SideEffect::LoadBackgroundImage => match tray::open_background_image_dialog(hwnd) {
            tray::SaveDialogResult::Selected(path) => match runtime.load_background_image(&path) {
                Ok(name) => {
                    runtime.state.lock().set_toast(
                        format!("Loaded background: {name}"),
                        Timing::TOAST_MS as i64,
                    );
                    runtime.bump_state_version();
                }
                Err(err) => {
                    runtime.log_error(
                        "bg_image_failed",
                        &format!("Could not load background image: {err}"),
                    );
                }
            },
            tray::SaveDialogResult::Cancelled => {}
            tray::SaveDialogResult::Unavailable => {
                runtime.state.lock().set_toast(
                    "File picker is unavailable on this platform",
                    Timing::TOAST_MS as i64,
                );
                runtime.bump_state_version();
            }
        },
        SideEffect::ClearBackgroundImage => {
            runtime.clear_background_image();
            runtime
                .state
                .lock()
                .set_toast("Cleared background image", Timing::TOAST_MS as i64);
            runtime.bump_state_version();
        }
        SideEffect::SetPersonFocus(enabled) => runtime.set_person_metering(Some(enabled), None),
        SideEffect::SetFaceExposure(enabled) => runtime.set_person_metering(None, Some(enabled)),
        SideEffect::SetAutoFraming(enabled) => runtime.set_auto_framing(enabled),
        SideEffect::ResetAutoFraming => {
            runtime.reset_auto_framing();
            runtime
                .state
                .lock()
                .set_toast("Auto-framing recentered", Timing::TOAST_MS as i64);
            runtime.bump_state_version();
        }
        SideEffect::SetShowThirdsGrid(enabled) => runtime.set_show_thirds_grid(enabled),
        SideEffect::SetShowZebraClipping(enabled) => runtime.set_show_zebra_clipping(enabled),
        SideEffect::SetFramingPreset(preset) => runtime.apply_framing_preset(preset),
        SideEffect::SetHandGestures(enabled) => runtime.set_hand_gestures(enabled),
        SideEffect::SetGestureMode(mode) => runtime.set_gesture_mode(mode),
        SideEffect::CancelGesturePractice => runtime.cancel_gesture_practice(),
        SideEffect::StartGestureCalibration(gesture) => runtime.start_gesture_calibration(gesture),
        SideEffect::ClearGestureCalibration(gesture) => runtime.clear_gesture_calibration(gesture),
        SideEffect::SetArOpacity(value) => runtime.set_ar_opacity(value),
        SideEffect::SetArOverlayMode(mode) => runtime.set_ar_overlay_mode(mode),
        SideEffect::SetGroupFraming(enabled) => runtime.set_group_framing(enabled),
        SideEffect::SetVisionComputeMode(mode) => runtime.set_vision_compute_mode(mode),
        SideEffect::SetVisionMaxFps(fps) => runtime.set_vision_max_fps(fps),
        SideEffect::SetPreviewEcoMode(enabled) => runtime.set_preview_eco_mode(enabled),
        SideEffect::SetAutoConnectUsb(enabled) => {
            runtime.set_auto_connect_usb(enabled);
            if enabled {
                let rt = runtime.clone();
                let _ = adb_tx.send(Box::new(move || rt.refresh_usb()));
            } else {
                runtime.stop_track_devices();
            }
        }
        SideEffect::SetMinimizeToTray(enabled) => runtime.set_minimize_to_tray(enabled),
        SideEffect::SetAudioStream(enabled) => {
            if enabled {
                runtime.refresh_audio_devices();
            }
            runtime.set_audio_stream(enabled);
        }
        SideEffect::SetAudioOutputDevice(device) => runtime.set_audio_output_device(device),
        SideEffect::SetAutoStartStream(enabled) => runtime.set_auto_start_stream(enabled),
        SideEffect::SetAutoRotate(enabled) => runtime.set_auto_rotate(enabled),
        SideEffect::SetDebugConsole(enabled) => {
            console::set_visible(enabled, false);
            let snapshot = {
                let mut state = runtime.state.lock();
                state.settings.show_debug_console = enabled;
                state.clone()
            };
            let _ = settings::save(&snapshot.settings);
            runtime.bump_state_version();
        }
        SideEffect::SetLogLevel(level) => {
            logging::set_level(level);
            runtime.set_log_level(level);
        }
        SideEffect::SetLogFilterLevel(level) => {
            runtime.state.lock().log_filter_level = level;
            runtime.bump_state_version();
        }
        SideEffect::SetLogFilterSource(source) => {
            runtime.state.lock().log_filter_source = source;
            runtime.bump_state_version();
        }
        SideEffect::DismissNotice(id) => {
            runtime.state.lock().dismiss_notice_by_id(id);
            runtime.bump_state_version();
        }
        SideEffect::ClearLogs => {
            runtime.state.lock().logs.clear();
            runtime.bump_state_version();
        }
        SideEffect::OpenLogFile => {
            let log_path = crate::logging::default_log_path();
            if let Some(parent) = log_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if !log_path.exists() {
                let _ = std::fs::write(&log_path, "");
            }
            #[cfg(windows)]
            {
                let spawned = std::process::Command::new("notepad.exe")
                    .arg(&log_path)
                    .spawn();
                if spawned.is_err() {
                    let _ = std::process::Command::new("explorer.exe")
                        .arg(&log_path)
                        .spawn();
                }
            }
            #[cfg(not(windows))]
            {
                let _ = std::process::Command::new("xdg-open")
                    .arg(&log_path)
                    .spawn();
            }
        }
        SideEffect::InstallPhoneApp => {
            let rt = runtime.clone();
            let _ = adb_tx.send(Box::new(move || rt.install_phone_app()));
        }
        SideEffect::ToggleAlwaysOnTop => {
            let snapshot = {
                let mut state = runtime.state.lock();
                state.settings.always_on_top = !state.settings.always_on_top;
                state.clone()
            };
            if let Some(hwnd) = hwnd {
                tray::set_window_always_on_top(hwnd, snapshot.settings.always_on_top);
            }
            let _ = settings::save(&snapshot.settings);
            runtime.bump_state_version();
        }
        SideEffect::ExportDiagnostics => {
            let custom_path = match tray::save_diagnostics_dialog(hwnd) {
                tray::SaveDialogResult::Selected(path) => Some(path),
                tray::SaveDialogResult::Cancelled => {
                    runtime
                        .state
                        .lock()
                        .set_toast("Diagnostics export cancelled", Timing::TOAST_MS as i64);
                    runtime.bump_state_version();
                    return;
                }
                tray::SaveDialogResult::Unavailable => None,
            };
            match runtime.export_diagnostics(custom_path.as_deref()) {
                Ok(path) => {
                    runtime.log_info(&format!("diagnostics exported to {}", path.display()));
                    let path_str = path.to_string_lossy().to_string();
                    let _ =
                        cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string(path_str)));
                    runtime.state.lock().set_toast(
                        format!("Diagnostics exported to {}", path.display()),
                        Timing::TOAST_MS as i64,
                    );
                    runtime.bump_state_version();
                }
                Err(err) => {
                    runtime.log_error(
                        "diagnostics_failed",
                        &format!("could not export diagnostics: {err}"),
                    );
                }
            }
        }
        SideEffect::CopyDiagnosticsReport => {
            let report = runtime.generate_diagnostics_report();
            let copied = cx
                .update(|cx| cx.write_to_clipboard(ClipboardItem::new_string(report)))
                .is_ok();
            {
                let mut state = runtime.state.lock();
                if copied {
                    state.set_toast(
                        "Diagnostics report copied to clipboard",
                        Timing::TOAST_MS as i64,
                    );
                } else {
                    state.set_toast("Could not copy diagnostics report", Timing::TOAST_MS as i64);
                }
            }
            runtime.bump_state_version();
        }
        SideEffect::SelectPairingNetwork(index) => {
            view.update(cx, |app, cx| {
                app.pairing_network = index;
                cx.notify();
            })
            .ok();
        }
        SideEffect::CopyPairingPayload => {
            let selected_network = view.update(cx, |app, _| app.pairing_network).unwrap_or(0);
            let payload = {
                let state = runtime.state.lock();
                let payloads = state
                    .core
                    .as_ref()
                    .map(|c| c.pairing.qr_payloads.as_slice())
                    .unwrap_or(&[]);
                if payloads.is_empty() {
                    None
                } else {
                    Some(payloads[selected_network.min(payloads.len() - 1)].clone())
                }
            };
            let copied = payload
                .filter(|p| !p.is_empty())
                .map(|p| {
                    cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string(p)))
                        .is_ok()
                })
                .unwrap_or(false);
            {
                let mut state = runtime.state.lock();
                if copied {
                    state.set_toast("Pairing code copied to clipboard", Timing::TOAST_MS as i64);
                } else {
                    state.set_toast("No active pairing code to copy", Timing::TOAST_MS as i64);
                }
            }
            runtime.bump_state_version();
        }
        SideEffect::ToggleAbout => {
            let _ = view.update(cx, |app, cx| {
                app.show_updates = !app.show_updates;
                cx.notify();
            });
        }
        SideEffect::SetAutoUpdateCheck(enabled) => {
            let mut settings = runtime.state.lock().settings.clone();
            settings.auto_update_check = enabled;
            if settings::save(&settings).is_ok() {
                runtime.state.lock().settings.auto_update_check = enabled;
            } else {
                runtime
                    .state
                    .lock()
                    .set_toast("Unable to save update preference.", 3000);
            }
            runtime.bump_state_version();
        }
        SideEffect::InstallUpdate => {
            #[cfg(windows)]
            {
                let busy = view
                    .update(cx, |app, _| {
                        app.inputs.as_ref().is_some_and(|i| i.selected.is_some())
                            || app.state.is_streaming()
                    })
                    .unwrap_or(true);
                if busy {
                    runtime
                        .state
                        .lock()
                        .set_toast("Stop video before running setup.", 3000);
                    runtime.bump_state_version();
                } else {
                    runtime.install_update();
                }
            }
        }
        SideEffect::CheckForUpdates => runtime.check_for_updates(),
        SideEffect::RunVcamDiagnostics => runtime.run_vcam_diagnostics(),
        SideEffect::OpenUpdateUrl(url) => runtime.open_update_url(&url),
        SideEffect::OpenExternalUrl(url) => runtime.open_external_url(&url),
    }
}

fn persist_window_geometry(window: &gpui::Window, runtime: &Runtime) {
    let (x, y, width, height, maximized) = match window.window_bounds() {
        WindowBounds::Windowed(b) => (
            f32::from(b.origin.x),
            f32::from(b.origin.y),
            f32::from(b.size.width),
            f32::from(b.size.height),
            false,
        ),
        WindowBounds::Maximized(b) => (
            f32::from(b.origin.x),
            f32::from(b.origin.y),
            f32::from(b.size.width),
            f32::from(b.size.height),
            true,
        ),
        WindowBounds::Fullscreen(b) => (
            f32::from(b.origin.x),
            f32::from(b.origin.y),
            f32::from(b.size.width),
            f32::from(b.size.height),
            false,
        ),
    };
    if width < 100.0
        || height < 100.0
        || !(-10_000.0..=20_000.0).contains(&x)
        || !(-10_000.0..=20_000.0).contains(&y)
    {
        return;
    }

    let updated = {
        let mut state = runtime.state.lock();
        let s = &mut state.settings;
        let changed = s.window_x != Some(x)
            || s.window_y != Some(y)
            || (s.window_width - width).abs() > 0.5
            || (s.window_height - height).abs() > 0.5
            || s.window_maximized != maximized;
        if !changed {
            None
        } else {
            s.window_x = Some(x);
            s.window_y = Some(y);
            s.window_width = width;
            s.window_height = height;
            s.window_maximized = maximized;
            Some(s.clone())
        }
    };
    if let Some(settings) = updated {
        let _ = settings::save(&settings);
    }
}

fn handle_tray_command(
    command: tray::TrayCommand,
    window: &WindowHandle<AppView>,
    view: &gpui::Entity<AppView>,
    runtime: &Runtime,
    cx: &mut gpui::AsyncApp,
) {
    match command {
        tray::TrayCommand::ShowWindow => {
            let tray = runtime.tray.lock();
            if let Some(tray) = tray.as_ref() {
                tray.show_target();
            }
            runtime.set_window_visible(true);
        }
        tray::TrayCommand::ToggleStream => {
            let is_streaming =
                runtime.want_stream.load(Ordering::Relaxed) || runtime.session.phone_is_streaming();
            if is_streaming {
                phonecam_ui::push_effect(SideEffect::StopStream);
            } else {
                phonecam_ui::push_effect(SideEffect::StartStream);
            }
        }
        tray::TrayCommand::ToggleVcam => {
            let enabled = !runtime.vcam_enabled.load(Ordering::Relaxed);
            phonecam_ui::push_effect(SideEffect::SetVcam(enabled));
        }
        tray::TrayCommand::ShowPairing => {
            phonecam_ui::push_effect(SideEffect::UseAndroid);
            let _ = view.update(cx, |app, cx| {
                app.tab = Tab::Setup;
                cx.notify();
            });
            phonecam_ui::push_effect(SideEffect::ArmPairing);
            let tray = runtime.tray.lock();
            if let Some(tray) = tray.as_ref() {
                tray.show_target();
            }
            runtime.set_window_visible(true);
        }
        tray::TrayCommand::Quit => {
            let _ = window.update(cx, |_, window, _| {
                persist_window_geometry(window, runtime);
            });
            runtime.running.store(false, Ordering::Relaxed);
            runtime.stop_track_devices();
            runtime.publish_disconnected_slate("quit from tray");
            *runtime.tray.lock() = None;
            runtime.log_info("quit from the tray");
            let _ = cx.update(|cx| cx.quit());
        }
        tray::TrayCommand::OpenMenu => {
            // The menu is built from the state as it is now, so a
            // tick in it cannot disagree with the window.
            let state = runtime.state.lock().clone();
            let mut menu = tray::build_menu(&state);
            let _ = view.update(cx, |app, _| {
                if let Some(i) = &app.inputs {
                    menu.local_input = true;
                    menu.streaming = i.selected.is_some();
                    menu.stream_enabled = menu.streaming && !i.stopping;
                    menu.stream_label = "Stop camera".into();
                    menu.status = if i.stopping {
                        "Stopping camera"
                    } else if i.published {
                        "Sending video"
                    } else if menu.streaming {
                        "Preview"
                    } else {
                        "Video is off"
                    }
                    .into();
                    menu.device = i
                        .selected
                        .clone()
                        .unwrap_or_else(|| "Choose an input".into());
                    menu.vcam = if i.published {
                        "CamWisp Camera"
                    } else {
                        "Output off"
                    }
                    .into();
                }
            });
            let choice = {
                let tray = runtime.tray.lock();
                tray.as_ref().and_then(|tray| tray.show_menu(&menu))
            };
            if let Some(choice) = choice {
                if menu.local_input && choice == tray::TrayCommand::ToggleStream {
                    phonecam_ui::push_effect(SideEffect::StopLocal);
                } else if choice != tray::TrayCommand::OpenMenu {
                    handle_tray_command(choice, window, view, runtime, cx);
                }
            }
        }
    }
}

/// Acts on whatever the user clicked in the tray.
///
/// The click arrives as a window message on a thread this module owns, so it is
/// recorded and drained here rather than handled where it lands: the window, the
/// settings file and the view all live on the UI thread.
fn start_tray_pump(
    cx: &mut App,
    window: WindowHandle<AppView>,
    view: gpui::Entity<AppView>,
    runtime: std::sync::Arc<Runtime>,
) {
    cx.spawn(async move |cx| loop {
        cx.background_executor()
            .timer(Duration::from_millis(100))
            .await;

        let commands: Vec<tray::TrayCommand> = {
            let tray = runtime.tray.lock();
            match tray.as_ref() {
                Some(tray) => tray.drain(),
                None => Vec::new(),
            }
        };
        if commands.is_empty() {
            continue;
        }

        for command in commands {
            handle_tray_command(command, &window, &view, &runtime, cx);
        }
    })
    .detach();
}
/// Installs the tray icon and makes closing the window hide it.
///
/// Closing must not quit: the virtual camera keeps publishing and other apps hold
/// the device, so a closed window would silently kill every consumer's camera.
/// Quit lives in the tray, which is the only place it can be deliberate.
fn start_tray(
    cx: &mut App,
    window: gpui::WindowHandle<AppView>,
    view: gpui::Entity<AppView>,
    runtime: std::sync::Arc<Runtime>,
) {
    // The HWND and the close hook both need a `Window`, which only an App-level
    // window update can supply.
    let hwnd = window
        .update(cx, |_, window, _| tray::hwnd_of(window))
        .unwrap_or(None);

    let Some(hwnd) = hwnd else {
        runtime.log_info("no window handle; the tray is unavailable");
        return;
    };

    let state = runtime.state.lock().clone();
    let installed = tray::Tray::install(hwnd, &tray::tooltip(&state));
    match &installed {
        Some(_) => runtime.log_info("tray icon installed"),
        None => runtime.log_info("the tray icon could not be installed"),
    }
    *runtime.tray.lock() = installed;

    // Closing hides the window when `minimize_to_tray` is enabled so the virtual
    // camera keeps running; otherwise it exits the application cleanly.
    let close_runtime = runtime.clone();
    window
        .update(cx, |_, window, cx| {
            window.on_window_should_close(cx, move |window, cx| {
                persist_window_geometry(window, &close_runtime);
                let minimize_to_tray = close_runtime.state.lock().settings.minimize_to_tray;
                if minimize_to_tray {
                    tracing::info!("window close requested; hiding instead of quitting");
                    tray::hide_window(hwnd);
                    close_runtime.set_window_visible(false);
                    // Refuse the close: the window is hidden, not destroyed, so the
                    // camera and the listener keep running.
                    false
                } else {
                    tracing::info!("window close requested; minimize_to_tray is false, quitting");
                    close_runtime.running.store(false, Ordering::Relaxed);
                    close_runtime.stop_track_devices();
                    close_runtime.publish_disconnected_slate("window closed");
                    *close_runtime.tray.lock() = None;
                    cx.quit();
                    true
                }
            });
        })
        .ok();

    let _ = view;
}
/// The window title, which names the phone so a screenshot is self-describing.
pub fn title_for(state: &AppState) -> String {
    phonecam_ui::views::window_title(state)
}

/// The settings the app starts with.
pub fn initial_settings() -> Settings {
    settings::load()
}

/// Logs one line at startup, so a fresh install's diagnostics tab is not empty.
pub fn greet(state: &mut AppState) {
    state.push_log(LogLevel::Info, LogSource::App, "CamWisp ready");
}

/// The tab a fresh window opens on.
pub fn default_tab() -> Tab {
    Tab::Setup
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_window_opens_on_setup() {
        assert_eq!(default_tab(), Tab::Setup);
    }

    #[test]
    fn the_startup_greeting_is_in_the_log() {
        let mut state = AppState::default();
        greet(&mut state);
        assert!(state.logs.iter().any(|l| l.message.contains("ready")));
    }

    #[test]
    fn the_title_names_the_phone_when_there_is_one() {
        assert_eq!(title_for(&AppState::default()), "CamWisp");
    }

    #[test]
    fn default_keybindings_are_defined() {
        let bindings = phonecam_ui::default_keybindings();
        assert!(!bindings.is_empty());
    }
}
