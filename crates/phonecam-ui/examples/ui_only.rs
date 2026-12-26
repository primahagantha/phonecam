//! Render the real desktop UI with the camera tab open and no phone paired, without any transport,
//! discovery, camera, device polling, persisted data or side-effect processing.
use gpui::{px, size, App, AppContext, Application, Bounds, WindowBounds, WindowOptions};
use phonecam_ui::views::AppView;

fn main() {
    Application::new().run(|cx: &mut App| {
        cx.text_system()
            .add_fonts(phonecam_ui::bundled_fonts())
            .expect("load app fonts");
        phonecam_ui::bind_keys(cx);
        let bounds = Bounds::centered(None, size(px(1080.), px(720.)), cx);
        cx.open_window(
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
                    view.set_focus_handle(cx.focus_handle());
                    // Connected denotes the local service, not a paired phone.
                    view.state.status.connected = true;
                    view.state.core = Some(phonecam_protocol::CoreState::default());
                    view.set_tab(phonecam_ui::views::Tab::Capture);
                    view
                })
            },
        )
        .expect("open CamWisp UI");
        cx.activate(true);
    });
}
