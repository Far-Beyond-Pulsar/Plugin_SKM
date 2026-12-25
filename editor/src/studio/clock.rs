//! The playback clock and the transport row, the same in every editor.

use rust_i18n::t;
use std::time::Instant;

use gpui::prelude::FluentBuilder;
use gpui::*;
use ui::button::{Button, ButtonVariants};
use ui::menu::{DropdownMenu, PopupMenuItem};
use ui::{h_flex, ActiveTheme, IconName, Selectable, Sizable};

use super::shell::Studio;

#[derive(Clone, Copy, Debug)]
pub struct Clock {
    pub t: f32,
    pub playing: bool,
    pub looping: bool,
    pub rate: f32,
    last: Option<Instant>,
}

impl Default for Clock {
    fn default() -> Self {
        Self {
            t: 0.0,
            playing: false,
            looping: true,
            rate: 1.0,
            last: None,
        }
    }
}

impl Clock {
    pub fn playing() -> Self {
        Self {
            playing: true,
            ..Self::default()
        }
    }

    pub fn seek(&mut self, t: f32, length: f32) {
        self.t = t.clamp(0.0, length.max(0.0));
    }

    /// Pausing lands on a whole frame, so a key made next is at the playhead.
    pub fn toggle(&mut self, length: f32, fps: f32) {
        self.playing = !self.playing;
        self.last = None;
        if self.playing && !self.looping && self.t >= length {
            self.t = 0.0;
        }
        if !self.playing {
            self.t = snap(self.t, fps).min(length);
        }
    }

    pub fn step(&mut self, frames: i32, length: f32, fps: f32) {
        self.playing = false;
        self.t = (((self.t * fps).round() + frames as f32) / fps).clamp(0.0, length);
    }

    /// Seconds of real time since the last frame while playing.
    pub fn delta(&mut self, now: Instant) -> f32 {
        let dt = self
            .last
            .replace(now)
            .map_or(0.0, |last| now.duration_since(last).as_secs_f32());
        dt.min(0.1)
    }

    /// Advance by `dt` seconds. Returns the time passed on the asset.
    pub fn advance(&mut self, dt: f32, length: f32) -> f32 {
        if !self.playing || length <= 0.0 {
            return 0.0;
        }
        let step = dt * self.rate;
        self.t += step;
        if self.t >= length {
            if self.looping {
                self.t = self.t.rem_euclid(length);
            } else {
                self.t = length;
                self.playing = false;
            }
        }
        step
    }
}

pub fn snap(t: f32, fps: f32) -> f32 {
    (t * fps).round() / fps
}

pub const RATES: [f32; 6] = [0.1, 0.25, 0.5, 1.0, 1.5, 2.0];

pub fn tool<E: Studio>(
    id: &'static str,
    icon: IconName,
    tip: impl Into<SharedString>,
    cx: &mut Context<E>,
    run: fn(&mut E, &mut Window, &mut Context<E>),
) -> Button {
    Button::new(id)
        .icon(icon)
        .ghost()
        .small()
        .tooltip(tip)
        .on_click(cx.listener(move |this, _, window, cx| {
            run(this, window, cx);
            cx.notify();
        }))
}

/// Part of a panel that changes while the preview plays. Its own view, so that
/// playing does not rebuild the panel around it.
pub struct LiveView<E: Studio> {
    editor: WeakEntity<E>,
    show: fn(&mut E, &mut Context<E>) -> AnyElement,
    _observe: Subscription,
}

impl<E: Studio> LiveView<E> {
    pub fn new(
        editor: &Entity<E>,
        show: fn(&mut E, &mut Context<E>) -> AnyElement,
        cx: &mut App,
    ) -> Entity<Self> {
        cx.new(|cx| Self {
            editor: editor.downgrade(),
            show,
            _observe: cx.observe(editor, |_, _, cx| cx.notify()),
        })
    }
}

impl<E: Studio> Render for LiveView<E> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let show = self.show;
        let shown = self.editor.update(cx, show);
        div().size_full().children(shown.ok())
    }
}

/// Play, speed and where the preview is, for editors without a timeline.
pub fn play_bar<E: Studio>(this: &E, tools: Vec<AnyElement>, cx: &mut Context<E>) -> AnyElement {
    let theme = cx.theme().clone();
    h_flex()
        .w_full()
        .h(px(36.0))
        .flex_shrink_0()
        .px_2()
        .gap_1()
        .items_center()
        .border_t_1()
        .border_color(theme.border)
        .bg(theme.background)
        .child(play_button(this, cx))
        .child(speed(this, cx))
        .child(clock_text(this).flex_1())
        .children(tools)
        .into_any_element()
}

fn play_button<E: Studio>(this: &E, cx: &mut Context<E>) -> Button {
    let icon = if this.shell().clock.playing {
        IconName::Pause
    } else {
        IconName::Play
    };
    Button::new("t-play")
        .icon(icon)
        .small()
        .tooltip(t!("SkeletalEditor.Clock.PlayOrPauseSpace").to_string())
        .on_click(cx.listener(|this, _, _, cx| {
            let (l, f) = this.span();
            this.shell_mut().clock.toggle(l, f);
            cx.notify();
        }))
}

fn speed<E: Studio>(this: &E, cx: &mut Context<E>) -> impl IntoElement {
    let now = this.shell().clock.rate;
    let me = cx.entity().downgrade();
    Button::new("rate")
        .label(format!("{}\u{d7}", super::model::fmt_f32(now)))
        .ghost()
        .xsmall()
        .tooltip(t!("SkeletalEditor.Clock.PreviewSpeed").to_string())
        .popup_menu(move |mut menu, _, _| {
            for rate in RATES {
                let me = me.clone();
                menu = menu.item(
                    PopupMenuItem::new(format!("{rate}\u{d7}"))
                        .checked(rate == now)
                        .on_click(move |_, _, cx| {
                            let _ = me.update(cx, |this, cx| {
                                this.shell_mut().clock.rate = rate;
                                cx.notify();
                            });
                        }),
                );
            }
            menu
        })
}

fn clock_text<E: Studio>(this: &E) -> Div {
    div()
        .px_1()
        .text_xs()
        .font_family(crate::style::MONO)
        .children(this.shell().time.clone())
}

/// Start, back, play, forward, loop, clock, speed; then the editor's own tools.
pub fn transport<E: Studio>(this: &E, tools: Vec<AnyElement>, cx: &mut Context<E>) -> AnyElement {
    let clock = this.shell().clock;
    let theme = cx.theme().clone();
    h_flex()
        .w_full()
        .h(px(36.0))
        .flex_shrink_0()
        .px_2()
        .gap_1()
        .items_center()
        .border_b_1()
        .border_color(theme.border)
        .child(tool(
            "t-start",
            IconName::SkipPrev,
            t!("SkeletalEditor.Clock.StartHome").to_string(),
            cx,
            |e, _, _| {
                e.shell_mut().clock.t = 0.0;
            },
        ))
        .child(tool(
            "t-back",
            IconName::ChevronLeft,
            t!("SkeletalEditor.Clock.BackOneFrameLeft").to_string(),
            cx,
            |e, _, _| {
                let (l, f) = e.span();
                e.shell_mut().clock.step(-1, l, f);
            },
        ))
        .child(play_button(this, cx))
        .child(tool(
            "t-forward",
            IconName::ChevronRight,
            t!("SkeletalEditor.Clock.ForwardOneFrameRight").to_string(),
            cx,
            |e, _, _| {
                let (l, f) = e.span();
                e.shell_mut().clock.step(1, l, f);
            },
        ))
        .child(
            tool(
                "t-loop",
                IconName::Repeat,
                t!("SkeletalEditor.Clock.Loop").to_string(),
                cx,
                |e, _, _| {
                    let c = &mut e.shell_mut().clock;
                    c.looping = !c.looping;
                },
            )
            .selected(clock.looping),
        )
        .child(clock_text(this).w(px(142.0)).flex_shrink_0())
        .child(speed(this, cx))
        .when(!tools.is_empty(), |row| row.child(rule(cx)))
        .children(tools)
        .into_any_element()
}

/// One of a few choices drawn side by side.
pub struct Choice<E> {
    pub icon: Option<IconName>,
    pub label: String,
    pub tip: String,
    pub on: bool,
    pub run: fn(&mut E, &mut Window, &mut Context<E>),
}

pub fn choices<E: Studio>(
    id: &'static str,
    list: Vec<Choice<E>>,
    cx: &mut Context<E>,
) -> AnyElement {
    let theme = cx.theme().clone();
    h_flex()
        .flex_shrink_0()
        .p(px(2.0))
        .gap(px(1.0))
        .rounded(theme.radius)
        .bg(theme.secondary)
        .children(list.into_iter().enumerate().map(|(i, c)| {
            let mut button = Button::new((id, i)).ghost().xsmall().selected(c.on);
            if let Some(icon) = c.icon {
                button = button.icon(icon);
            }
            if !c.label.is_empty() {
                button = button.label(c.label.clone());
            }
            if !c.tip.is_empty() {
                button = button.tooltip(c.tip.clone());
            }
            let run = c.run;
            button.on_click(cx.listener(move |this, _, window, cx| {
                run(this, window, cx);
                cx.notify();
            }))
        }))
        .into_any_element()
}

/// A thin upright line between groups of tools.
pub fn rule(cx: &App) -> Div {
    div()
        .flex_shrink_0()
        .w(px(1.0))
        .h(px(18.0))
        .mx_1()
        .bg(cx.theme().border)
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui::*` brings its own `test`.
    use core::prelude::v1::test;

    #[test]
    fn pausing_lands_on_a_frame_and_loops_wrap() {
        let mut c = Clock::playing();
        c.advance(0.512, 1.0);
        c.toggle(1.0, 30.0);
        assert!((c.t * 30.0 - (c.t * 30.0).round()).abs() < 1e-4);
        c.toggle(1.0, 30.0);
        c.advance(0.7, 1.0);
        assert!(c.t < 0.3);
        c.looping = false;
        c.advance(2.0, 1.0);
        assert_eq!((c.t, c.playing), (1.0, false));
        c.step(-1, 1.0, 30.0);
        assert!((c.t - 29.0 / 30.0).abs() < 1e-5);
    }
}
