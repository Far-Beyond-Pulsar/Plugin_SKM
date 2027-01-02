//! One animation editor alone, to work on it without starting the engine:
//!
//! ```text
//! cargo run --release -p skeletal_animation_editor --example studio -- <asset file>
//! ```
//!
//! `STUDIO_SCRIPT=<file>` drives the window with real input events and saves
//! pictures of it, one command per line (coordinates in window pixels):
//! `wait <ms>`, `shot <png>`, `move <x> <y>`, `click <x> <y> [ctrl|shift|right]`,
//! `double <x> <y>`, `drag <x0> <y0> <x1> <y1>`, `wheel <x> <y> <dy> [ctrl]`,
//! `key <keystroke>`, `quit`.

#![expect(clippy::disallowed_methods)]

use std::path::PathBuf;
use std::time::Duration;

use gpui::*;
use skeletal_animation_editor::SkeletalAnimationPlugin;

const SIZE: (f32, f32) = (1600.0, 980.0);

struct Host(AnyView);

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().id("studio").size_full().child(self.0.clone())
    }
}

fn send(window: WindowHandle<ui::Root>, cx: &mut AsyncApp, input: PlatformInput) {
    let _ = window.update(cx, |_, window, cx| {
        window.dispatch_event(input, cx);
    });
}

async fn pause(cx: &mut AsyncApp, ms: u64) {
    let timer = cx.background_executor().timer(Duration::from_millis(ms));
    timer.await;
}

async fn shot(window: WindowHandle<ui::Root>, cx: &mut AsyncApp, path: PathBuf) {
    let _ = window.update(cx, |_, window, _| window.refresh());
    pause(cx, 250).await;
    let request = window.update(cx, |_, window, _| {
        let id = ElementId::Name("studio".into());
        let capture =
            window.capture_element_from_last_frame(id, size(SIZE.0 as u32, SIZE.1 as u32));
        window.refresh();
        capture
    });
    let Ok(Some(receiver)) = request else {
        eprintln!("script: the window could not be captured");
        return;
    };
    // An idle window draws no frame, and the capture is taken as one is drawn.
    cx.spawn(async move |cx| {
        for _ in 0..40 {
            pause(cx, 50).await;
            let _ = window.update(cx, |_, window, _| window.refresh());
        }
    })
    .detach();
    let Ok(c) = receiver.await else {
        eprintln!("script: the capture was dropped");
        return;
    };
    let kind = image::ExtendedColorType::Rgba8;
    match image::save_buffer(&path, &c.rgba, c.width, c.height, kind) {
        Ok(()) => println!(
            "script: saved {} ({}x{})",
            path.display(),
            c.width,
            c.height
        ),
        Err(e) => eprintln!("script: {}: {e}", path.display()),
    }
}

async fn run(window: WindowHandle<ui::Root>, cx: &mut AsyncApp, script: String) {
    for line in script.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        let n = |i: usize| {
            words
                .get(i)
                .and_then(|w| w.parse::<f32>().ok())
                .unwrap_or(0.0)
        };
        let modifiers = Modifiers {
            control: words.contains(&"ctrl"),
            shift: words.contains(&"shift"),
            alt: words.contains(&"alt"),
            ..Modifiers::default()
        };
        let button = if words.contains(&"right") {
            MouseButton::Right
        } else {
            MouseButton::Left
        };
        let moved = |x: f32, y: f32, pressed: bool| {
            PlatformInput::MouseMove(MouseMoveEvent {
                position: point(px(x), px(y)),
                pressed_button: pressed.then_some(button),
                modifiers,
            })
        };
        let down = |x: f32, y: f32, click_count: usize| {
            PlatformInput::MouseDown(MouseDownEvent {
                button,
                position: point(px(x), px(y)),
                modifiers,
                click_count,
                first_mouse: false,
            })
        };
        let up = |x: f32, y: f32, click_count: usize| {
            PlatformInput::MouseUp(MouseUpEvent {
                button,
                position: point(px(x), px(y)),
                modifiers,
                click_count,
            })
        };
        match words.first().copied() {
            Some("wait") => pause(cx, n(1) as u64).await,
            Some("shot") => {
                shot(
                    window,
                    cx,
                    PathBuf::from(words.get(1).unwrap_or(&"shot.png")),
                )
                .await
            }
            Some("move") => send(window, cx, moved(n(1), n(2), false)),
            Some(kind @ ("click" | "double")) => {
                send(window, cx, moved(n(1), n(2), false));
                pause(cx, 120).await;
                for count in 1..=if kind == "double" { 2 } else { 1 } {
                    send(window, cx, down(n(1), n(2), count));
                    pause(cx, 40).await;
                    send(window, cx, up(n(1), n(2), count));
                    pause(cx, 40).await;
                }
            }
            Some("drag") => {
                send(window, cx, moved(n(1), n(2), false));
                pause(cx, 120).await;
                send(window, cx, down(n(1), n(2), 1));
                for step in 1..=12 {
                    let t = step as f32 / 12.0;
                    pause(cx, 20).await;
                    let at = (n(1) + (n(3) - n(1)) * t, n(2) + (n(4) - n(2)) * t);
                    send(window, cx, moved(at.0, at.1, true));
                }
                if !words.contains(&"hold") {
                    send(window, cx, up(n(3), n(4), 1));
                }
            }
            Some("wheel") => {
                send(window, cx, moved(n(1), n(2), false));
                pause(cx, 120).await;
                let wheel = ScrollWheelEvent {
                    position: point(px(n(1)), px(n(2))),
                    delta: ScrollDelta::Pixels(point(px(0.0), px(n(3)))),
                    modifiers,
                    touch_phase: TouchPhase::Moved,
                };
                send(window, cx, PlatformInput::ScrollWheel(wheel));
            }
            Some("key") => {
                if let Some(Ok(key)) = words.get(1).map(|k| Keystroke::parse(k)) {
                    let _ = window.update(cx, |_, window, cx| {
                        window.dispatch_keystroke(key, cx);
                    });
                }
            }
            Some("quit") => {
                cx.update(|cx| cx.quit());
            }
            _ => {}
        }
        pause(cx, 30).await;
    }
}

fn main() {
    let Some(file) = std::env::args().nth(1).map(PathBuf::from) else {
        eprintln!("usage: studio <asset file>");
        return;
    };
    let script = std::env::var_os("STUDIO_SCRIPT").and_then(|p| std::fs::read_to_string(p).ok());
    Application::new()
        .with_assets(ui::assets::Assets)
        .run(move |cx| {
            ui::init(cx);
            ui::themes::init(cx);
            plugin_editor_api::undo::bind_undo_keys(cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: point(px(40.0), px(40.0)),
                    size: size(px(SIZE.0), px(SIZE.1)),
                })),
                focus: script.is_none(),
                titlebar: Some(ui::TitleBar::title_bar_options()),
                ..Default::default()
            };
            let opened = cx.open_window(options, move |window, cx| {
                let view: AnyView = match SkeletalAnimationPlugin::create_editor(file, window, cx) {
                    Ok(panel) => panel.view(),
                    Err(e) => {
                        eprintln!("{e}");
                        cx.new(|_| EmptyView).into()
                    }
                };
                let host = cx.new(|_| Host(view));
                cx.new(|cx| ui::Root::new(host.into(), window, cx))
            });
            match (opened, script) {
                (Ok(window), Some(script)) => cx
                    .spawn(async move |cx| run(window, cx, script).await)
                    .detach(),
                (Ok(_), None) => cx.activate(true),
                (Err(e), _) => {
                    eprintln!("could not open the window: {e}");
                    cx.quit();
                }
            }
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
        });
}
