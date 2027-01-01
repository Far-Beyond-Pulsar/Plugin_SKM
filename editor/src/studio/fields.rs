//! Property rows: numbers that scrub, sliders, text, choices, switches and
//! asset references.
//!
//! A value is plain UI until it is used: only the field being typed in has a
//! text input, and only the open list exists. Setters are closures over the
//! editor, so a row says in one place what it shows and what it changes.

use rust_i18n::t;
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use gpui::prelude::FluentBuilder;
use gpui::*;
use ui::button::{Button, ButtonVariants};
use ui::input::{InputEvent, InputState, TextInput};
use ui::switch::Switch;
use ui::{h_flex, v_flex, ActiveTheme, Icon, IconName, Sizable, StyledExt};
use ui_common::tokens;

use super::model::{fmt_f32, parse_f32, EditorModel};
use super::shell::Studio;
use super::surface::{to_hsla, Rgba4};
use crate::anim_editors::refs::{self, ProjectRefIndex, RefStatus};
use skeletal_assets::picker::Compat;

type SetNumber<E> = Rc<dyn Fn(&mut E, f32, &mut Window, &mut Context<E>)>;
type SetText<E> = Rc<dyn Fn(&mut E, String, &mut Window, &mut Context<E>)>;
pub type Run<E> = Rc<dyn Fn(&mut E, &mut Window, &mut Context<E>)>;

/// How a number reads and moves.
#[derive(Clone, Copy, Debug)]
pub struct Num {
    /// Change per pixel of a scrub.
    pub step: f32,
    pub min: f32,
    pub max: f32,
    pub unit: &'static str,
    /// The colour of a component's axis.
    pub axis: Option<usize>,
}

pub const NUM: Num = Num {
    step: 0.01,
    min: f32::MIN,
    max: f32::MAX,
    unit: "",
    axis: None,
};

impl Num {
    pub const fn range(min: f32, max: f32) -> Self {
        Self {
            step: (max - min) / 200.0,
            min,
            max,
            ..NUM
        }
    }
    pub const fn unit(mut self, unit: &'static str) -> Self {
        self.unit = unit;
        self
    }
    pub const fn step(mut self, step: f32) -> Self {
        self.step = step;
        self
    }
    pub const fn axis(mut self, axis: usize) -> Self {
        self.axis = Some(axis);
        self
    }
    fn scrubbed(&self, from: f32, dx: f32, mods: Modifiers) -> f32 {
        let speed = if mods.shift {
            10.0
        } else if mods.alt {
            0.1
        } else {
            1.0
        };
        let grid = self.step * if mods.alt { 0.1 } else { 1.0 };
        let v = from + dx * self.step * speed;
        ((v / grid).round() * grid).clamp(self.min, self.max)
    }
}

struct Active<E> {
    key: String,
    input: Entity<InputState>,
    before: String,
    set: SetText<E>,
    _sub: Subscription,
}

struct Scrub<E> {
    key: String,
    from: f32,
    x: f32,
    num: Num,
    /// A slider's track: the value follows the pointer on it.
    track: Option<(f32, f32)>,
    moved: bool,
    set: SetNumber<E>,
}

/// One line of an open list.
pub struct Item<E> {
    pub label: SharedString,
    pub detail: SharedString,
    pub icon: Option<IconName>,
    pub color: Option<Rgba4>,
    pub checked: bool,
    pub enabled: bool,
    pub run: Run<E>,
}

impl<E> Item<E> {
    pub fn new(
        label: impl Into<SharedString>,
        run: impl Fn(&mut E, &mut Window, &mut Context<E>) + 'static,
    ) -> Self {
        Self {
            label: label.into(),
            detail: SharedString::default(),
            icon: None,
            color: None,
            checked: false,
            enabled: true,
            run: Rc::new(run),
        }
    }
    pub fn detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = detail.into();
        self
    }
    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }
    pub fn color(mut self, color: Rgba4) -> Self {
        self.color = Some(color);
        self
    }
    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
}

struct Open<E> {
    at: Point<Pixels>,
    width: Pixels,
    items: Vec<Item<E>>,
    search: Entity<InputState>,
    searchable: bool,
    focus: FocusHandle,
    index: usize,
    _sub: Subscription,
}

pub struct Fields<E> {
    active: Option<Active<E>>,
    scrub: Option<Scrub<E>>,
    open: Option<Open<E>>,
    closed: HashSet<SharedString>,
}

impl<E> Default for Fields<E> {
    fn default() -> Self {
        Self {
            active: None,
            scrub: None,
            open: None,
            closed: HashSet::new(),
        }
    }
}

impl<E> Fields<E> {
    /// Nothing is being typed or chosen.
    pub fn idle(&self) -> bool {
        self.active.is_none() && self.open.is_none()
    }
    pub fn scrubbing(&self) -> bool {
        self.scrub.is_some()
    }
}

/// Builds rows. Cheap to make; holds a copy of what is being edited so rows can
/// be built while the editor's model is borrowed.
pub struct Ui<E: Studio> {
    me: WeakEntity<E>,
    active: Option<(String, Entity<InputState>)>,
    scrub: Option<String>,
    closed: Rc<HashSet<SharedString>>,
    sections: RefCell<u32>,
}

fn begin_text<E: Studio>(
    this: &mut E,
    key: String,
    text: String,
    set: SetText<E>,
    window: &mut Window,
    cx: &mut Context<E>,
) {
    let input = cx.new(|cx| InputState::new(window, cx).default_value(text.clone()));
    input.update(cx, |input, cx| input.focus(window, cx));
    window.dispatch_action(Box::new(ui::input::SelectAll), cx);
    let sub = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
        if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
            commit(this, window, cx);
        }
    });
    let name = format!("{}/{key}", this.model().selection_key());
    if let Some(share) = this.shell().share.as_ref() {
        share.caret(&input, &name, window, cx);
    }
    this.shell_mut().fields.active = Some(Active {
        key,
        input,
        before: text,
        set,
        _sub: sub,
    });
    cx.notify();
}

/// Take what was typed, if it changed.
pub fn commit<E: Studio>(this: &mut E, window: &mut Window, cx: &mut Context<E>) {
    let Some(active) = this.shell_mut().fields.active.take() else {
        return;
    };
    let text = active.input.read(cx).value().to_string();
    if text != active.before {
        (active.set)(this, text, window, cx);
        this.model_mut().end_gesture();
    }
    if this.shell().focus.is_focused(window) || !window.focused(cx).is_some() {
        this.shell().focus.focus(window, cx);
    }
    cx.notify();
}

/// Leave the field without changing anything. Whether there was one.
pub fn cancel<E: Studio>(this: &mut E, window: &mut Window, cx: &mut Context<E>) -> bool {
    let fields = &mut this.shell_mut().fields;
    let had = fields.active.take().is_some() | fields.open.take().is_some();
    if had {
        this.shell().focus.focus(window, cx);
        cx.notify();
    }
    had
}

/// Move and release of a scrub, wherever the pointer is.
pub fn track<E: Studio>(cx: &mut Context<E>) -> impl IntoElement {
    let me = cx.entity();
    canvas(
        |_, _, _| {},
        move |_, _, window, _| {
            let moves = me.clone();
            window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                moves.update(cx, |this, cx| {
                    let Some(scrub) = &mut this.shell_mut().fields.scrub else {
                        return;
                    };
                    let x = f32::from(e.position.x);
                    if !scrub.moved && (x - scrub.x).abs() < 3.0 {
                        return;
                    }
                    scrub.moved = true;
                    let v = match scrub.track {
                        Some((x0, w)) => at_track(&scrub.num, x, x0, w),
                        None => scrub.num.scrubbed(scrub.from, x - scrub.x, e.modifiers),
                    };
                    let set = scrub.set.clone();
                    set(this, v, window, cx);
                    cx.notify();
                });
            });
            let ups = me.clone();
            window.on_mouse_event(move |_: &MouseUpEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                ups.update(cx, |this, cx| {
                    let Some(scrub) = this.shell_mut().fields.scrub.take() else {
                        return;
                    };
                    this.model_mut().end_gesture();
                    if !scrub.moved && scrub.track.is_none() {
                        let (num, set) = (scrub.num, scrub.set);
                        let write: SetText<E> = Rc::new(move |this, text, window, cx| {
                            if let Some(v) = parse_f32(&text) {
                                set(this, v.clamp(num.min, num.max), window, cx);
                            }
                        });
                        begin_text(this, scrub.key, fmt_f32(scrub.from), write, window, cx);
                    }
                    cx.notify();
                });
            });
        },
    )
    .absolute()
    .size_0()
}

fn at_track(num: &Num, x: f32, x0: f32, w: f32) -> f32 {
    let k = ((x - x0) / w.max(1.0)).clamp(0.0, 1.0);
    let v = num.min + (num.max - num.min) * k;
    ((v / num.step).round() * num.step).clamp(num.min, num.max)
}

impl<E: Studio> Ui<E> {
    pub fn new(this: &E, cx: &mut Context<E>) -> Self {
        let fields = &this.shell().fields;
        Self {
            me: cx.entity().downgrade(),
            active: fields
                .active
                .as_ref()
                .map(|a| (a.key.clone(), a.input.clone())),
            scrub: fields.scrub.as_ref().map(|s| s.key.clone()),
            closed: Rc::new(fields.closed.clone()),
            sections: RefCell::new(0),
        }
    }

    fn typing(&self, key: &str) -> Option<AnyElement> {
        let (_, input) = self.active.as_ref().filter(|(k, _)| k == key)?;
        Some(
            div()
                .flex_1()
                .min_w_0()
                .child(TextInput::new(input).xsmall())
                .into_any_element(),
        )
    }

    /// A number: drag it to change it, click it to type.
    pub fn number(
        &self,
        key: &str,
        value: f32,
        num: Num,
        set: impl Fn(&mut E, f32, &mut Window, &mut Context<E>) + 'static,
        cx: &App,
    ) -> AnyElement {
        if let Some(input) = self.typing(key) {
            return input;
        }
        let theme = cx.theme();
        let set: SetNumber<E> = Rc::new(set);
        let (me, owned) = (self.me.clone(), key.to_string());
        let live = self.scrub.as_deref() == Some(key);
        h_flex()
            .id(SharedString::from(format!("num-{key}")))
            .flex_1()
            .min_w_0()
            .h(px(24.0))
            .items_center()
            .overflow_hidden()
            .rounded(theme.radius)
            .bg(theme.foreground.opacity(0.03))
            .border_1()
            .border_color(if live { theme.ring } else { theme.border })
            .hover(|s| s.border_color(theme.muted_foreground.opacity(0.5)))
            .cursor(CursorStyle::ResizeLeftRight)
            .when_some(num.axis, |row, axis| {
                let color = [
                    crate::style::AXIS_X,
                    crate::style::AXIS_Y,
                    crate::style::AXIS_Z,
                ][axis.min(2)];
                row.child(div().w(px(3.0)).h_full().flex_shrink_0().bg(color))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px_1p5()
                    .text_xs()
                    .truncate()
                    .child(fmt_f32((value * 1000.0).round() / 1000.0)),
            )
            .when(!num.unit.is_empty(), |row| {
                row.child(
                    div()
                        .pr_1p5()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(num.unit),
                )
            })
            .on_mouse_down(MouseButton::Left, move |e, window, cx| {
                cx.stop_propagation();
                window.prevent_default();
                let (key, set) = (owned.clone(), set.clone());
                let _ = me.update(cx, |this, cx| {
                    commit(this, window, cx);
                    this.shell_mut().fields.scrub = Some(Scrub {
                        key,
                        from: value,
                        x: f32::from(e.position.x),
                        num,
                        track: None,
                        moved: false,
                        set,
                    });
                    cx.notify();
                });
            })
            .into_any_element()
    }

    /// A slider with its number beside it.
    pub fn slider(
        &self,
        key: &str,
        value: f32,
        num: Num,
        set: impl Fn(&mut E, f32, &mut Window, &mut Context<E>) + 'static,
        cx: &App,
    ) -> AnyElement {
        let set: SetNumber<E> = Rc::new(set);
        let typed = set.clone();
        let number = self.number(key, value, num, move |e, v, w, cx| typed(e, v, w, cx), cx);
        h_flex()
            .flex_1()
            .min_w_0()
            .gap_2()
            .child(self.bar(key, value, num, set, cx))
            .child(div().w(px(62.0)).flex_shrink_0().flex().child(number))
            .into_any_element()
    }

    fn bar(&self, key: &str, value: f32, num: Num, set: SetNumber<E>, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let k = ((value - num.min) / (num.max - num.min).max(1e-6)).clamp(0.0, 1.0);
        let (me, key) = (self.me.clone(), format!("{key}~"));
        div()
            .relative()
            .flex_1()
            .min_w_0()
            .h(px(18.0))
            .cursor_pointer()
            .child(
                div()
                    .absolute()
                    .top(px(7.0))
                    .w_full()
                    .h(px(4.0))
                    .rounded_full()
                    .bg(theme.secondary_active)
                    .child(div().h_full().rounded_full().w(relative(k)).bg(theme.blue)),
            )
            .child(
                div()
                    .absolute()
                    .top(px(3.0))
                    .left(relative(k))
                    .ml(px(-6.0))
                    .size(px(12.0))
                    .rounded_full()
                    .bg(theme.foreground),
            )
            .child(
                canvas(
                    |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                    move |bounds, hitbox, window, _| {
                        window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
                            if phase != DispatchPhase::Bubble
                                || e.button != MouseButton::Left
                                || !hitbox.is_hovered(window)
                            {
                                return;
                            }
                            let (x0, w) =
                                (f32::from(bounds.origin.x), f32::from(bounds.size.width));
                            let x = f32::from(e.position.x);
                            let (key, set) = (key.clone(), set.clone());
                            let _ = me.update(cx, |this, cx| {
                                commit(this, window, cx);
                                set(this, at_track(&num, x, x0, w), window, cx);
                                this.shell_mut().fields.scrub = Some(Scrub {
                                    key,
                                    from: value,
                                    x,
                                    num,
                                    track: Some((x0, w)),
                                    moved: false,
                                    set,
                                });
                                cx.notify();
                            });
                        });
                    },
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
            .into_any_element()
    }

    pub fn text(
        &self,
        key: &str,
        value: &str,
        placeholder: &str,
        set: impl Fn(&mut E, String, &mut Window, &mut Context<E>) + 'static,
        cx: &App,
    ) -> AnyElement {
        if let Some(input) = self.typing(key) {
            return input;
        }
        let theme = cx.theme();
        let set: SetText<E> = Rc::new(set);
        let (me, owned, text) = (self.me.clone(), key.to_string(), value.to_string());
        let empty = value.is_empty();
        div()
            .id(SharedString::from(format!("text-{key}")))
            .flex_1()
            .min_w_0()
            .h(px(24.0))
            .px_1p5()
            .flex()
            .items_center()
            .rounded(theme.radius)
            .bg(theme.foreground.opacity(0.03))
            .border_1()
            .border_color(theme.border)
            .hover(|s| s.border_color(theme.muted_foreground.opacity(0.5)))
            .cursor_text()
            .text_xs()
            .when(empty, |f| f.text_color(theme.muted_foreground))
            .child(div().truncate().child(if empty {
                placeholder.to_string()
            } else {
                text.clone()
            }))
            .on_click(move |_, window, cx| {
                let (key, text, set) = (owned.clone(), text.clone(), set.clone());
                let _ = me.update(cx, |this, cx| {
                    commit(this, window, cx);
                    begin_text(this, key, text, set, window, cx);
                });
            })
            .into_any_element()
    }

    pub fn switch(
        &self,
        key: &str,
        on: bool,
        set: impl Fn(&mut E, bool, &mut Window, &mut Context<E>) + 'static,
    ) -> AnyElement {
        let me = self.me.clone();
        Switch::new(SharedString::from(format!("sw-{key}")))
            .checked(on)
            .small()
            .on_click(move |on, window, cx| {
                let _ = me.update(cx, |this, cx| {
                    set(this, *on, window, cx);
                    this.model_mut().end_gesture();
                    cx.notify();
                });
            })
            .into_any_element()
    }

    /// A field that opens a list. `items` is asked for when it opens.
    pub fn choice(
        &self,
        key: &str,
        current: impl Into<SharedString>,
        items: impl Fn(&mut E, &mut Context<E>) -> Vec<Item<E>> + 'static,
        cx: &App,
    ) -> AnyElement {
        self.choice_colored(key, current, None, items, cx)
    }

    pub fn choice_colored(
        &self,
        key: &str,
        current: impl Into<SharedString>,
        color: Option<Hsla>,
        items: impl Fn(&mut E, &mut Context<E>) -> Vec<Item<E>> + 'static,
        cx: &App,
    ) -> AnyElement {
        let theme = cx.theme();
        let me = self.me.clone();
        let area = Rc::new(RefCell::new(Bounds::<Pixels>::default()));
        let seen = area.clone();
        h_flex()
            .id(SharedString::from(format!("choice-{key}")))
            .relative()
            .flex_1()
            .min_w_0()
            .h(px(24.0))
            .px_1p5()
            .gap_1()
            .items_center()
            .rounded(theme.radius)
            .bg(theme.foreground.opacity(0.03))
            .border_1()
            .border_color(theme.border)
            .hover(|s| s.border_color(theme.muted_foreground.opacity(0.5)))
            .cursor_pointer()
            .text_xs()
            .when_some(color, |f, c| f.text_color(c))
            .child(div().flex_1().min_w_0().truncate().child(current.into()))
            .child(
                Icon::new(IconName::ChevronDown)
                    .size(tokens::ICON_ROW)
                    .text_color(theme.muted_foreground),
            )
            .child(
                canvas(move |b, _, _| *seen.borrow_mut() = b, |_, _, _, _| {})
                    .absolute()
                    .inset_0()
                    .size_full(),
            )
            .on_click(move |_, window, cx| {
                let b = *area.borrow();
                let at = b.origin + point(px(0.0), b.size.height + px(4.0));
                let _ = me.update(cx, |this, cx| {
                    commit(this, window, cx);
                    let items = items(this, cx);
                    open(this, at, b.size.width, items, window, cx);
                });
            })
            .into_any_element()
    }

    /// A reference to another asset: its state, and a list of those that fit.
    #[expect(clippy::too_many_arguments)]
    pub fn reference(
        &self,
        key: &str,
        kind: &'static str,
        skeleton: Option<String>,
        current: Option<String>,
        status: &RefStatus,
        set: impl Fn(&mut E, Option<String>, &mut Window, &mut Context<E>) + 'static,
        cx: &App,
    ) -> AnyElement {
        let theme = cx.theme();
        let (text, color) = match status {
            RefStatus::Unset => (
                t!("SkeletalEditor.Fields.None").to_string(),
                Some(theme.muted_foreground),
            ),
            RefStatus::Ok { name } => (name.clone(), None),
            RefStatus::Missing => (
                t!("SkeletalEditor.Fields.MissingAsset").to_string(),
                Some(theme.danger),
            ),
            RefStatus::Ambiguous { count } => (
                t!("SkeletalEditor.Fields.CountFilesShareThisId", count = count).to_string(),
                Some(theme.danger),
            ),
            RefStatus::Incompatible { name, .. } => (
                t!("SkeletalEditor.Fields.NameOtherSkeleton", name = name).to_string(),
                Some(theme.warning),
            ),
        };
        let set: Rc<dyn Fn(&mut E, Option<String>, &mut Window, &mut Context<E>)> = Rc::new(set);
        self.choice_colored(
            key,
            text,
            color,
            move |this, _| {
                let index = ProjectRefIndex::new(&this.shell().root);
                let clear = set.clone();
                let mut items = vec![Item::new(
                    t!("SkeletalEditor.Fields.None").to_string(),
                    move |e, w, cx| clear(e, None, w, cx),
                )
                .checked(current.is_none())];
                for entry in refs::picker_entries(&index, kind, skeleton.as_deref()) {
                    let id = entry.candidate.id.clone();
                    let checked = current.as_deref() == Some(id.as_str());
                    let set = set.clone();
                    items.push(
                        Item::new(refs::entry_label(&entry), move |e, w, cx| {
                            set(e, Some(id.clone()), w, cx)
                        })
                        .checked(checked)
                        .enabled(!matches!(entry.compat, Compat::Incompatible { .. })),
                    );
                }
                items
            },
            cx,
        )
    }

    /// Deletes what is selected.
    pub fn trash(&self, cx: &mut Context<E>) -> AnyElement {
        Button::new("trash")
            .icon(IconName::Trash)
            .ghost()
            .xsmall()
            .tooltip(t!("SkeletalEditor.Fields.DeleteDel").to_string())
            .on_click(cx.listener(|e, _, w, cx| {
                e.delete(w, cx);
                cx.notify();
            }))
            .into_any_element()
    }

    /// A caption on the left and controls on the right.
    pub fn row(&self, label: &str, controls: Vec<AnyElement>, cx: &App) -> AnyElement {
        h_flex()
            .w_full()
            .min_h(px(26.0))
            .gap_2()
            .items_center()
            .child(
                div()
                    .w(px(92.0))
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .truncate()
                    .child(label.to_string()),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .items_center()
                    .children(controls),
            )
            .into_any_element()
    }

    /// Rows under a title that folds. The fold is kept by the title.
    pub fn section(
        &self,
        title: impl Into<SharedString>,
        trail: Option<AnyElement>,
        rows: Vec<AnyElement>,
        cx: &App,
    ) -> AnyElement {
        let title: SharedString = title.into();
        self.section_as(title.clone(), title, trail, rows, cx)
    }

    /// A [`section`](Self::section) whose fold is kept by `key`, for a title
    /// that a translation may give to another section too.
    pub fn section_as(
        &self,
        key: impl Into<SharedString>,
        title: impl Into<SharedString>,
        trail: Option<AnyElement>,
        rows: Vec<AnyElement>,
        cx: &App,
    ) -> AnyElement {
        let theme = cx.theme();
        let title: SharedString = title.into();
        let key: SharedString = key.into();
        let shut = self.closed.contains(&key);
        let me = self.me.clone();
        *self.sections.borrow_mut() += 1;
        v_flex()
            .w_full()
            .child(
                h_flex()
                    .id(SharedString::from(format!("sec-{key}")))
                    .w_full()
                    .h(px(30.0))
                    .px_2p5()
                    .gap_1()
                    .items_center()
                    .border_b_1()
                    .border_color(theme.border.opacity(0.5))
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.secondary))
                    .child(
                        Icon::new(if shut {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        })
                        .size(tokens::ICON_BUTTON)
                        .text_color(theme.muted_foreground),
                    )
                    .child(div().flex_1().text_xs().font_semibold().child(title))
                    .children(trail)
                    .on_click(move |_, _, cx| {
                        let key = key.clone();
                        let _ = me.update(cx, |this, cx| {
                            let closed = &mut this.shell_mut().fields.closed;
                            if !closed.remove(&key) {
                                closed.insert(key);
                            }
                            cx.notify();
                        });
                    }),
            )
            .when(!shut, |s| {
                s.child(v_flex().w_full().px_3().py_2().gap_1p5().children(rows))
            })
            .into_any_element()
    }

    /// What is selected, at the top of the properties.
    pub fn heading(
        &self,
        icon: IconName,
        title: impl Into<SharedString>,
        kind: impl Into<SharedString>,
        actions: Vec<AnyElement>,
        cx: &App,
    ) -> AnyElement {
        let theme = cx.theme();
        h_flex()
            .w_full()
            .flex_shrink_0()
            .px_3()
            .py_2p5()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .child(Icon::new(icon).size(tokens::ICON_BAR))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_sm()
                            .font_semibold()
                            .truncate()
                            .child(title.into()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .truncate()
                            .child(kind.into()),
                    ),
            )
            .children(actions)
            .into_any_element()
    }

    pub fn note(&self, text: impl Into<SharedString>, cx: &App) -> AnyElement {
        div()
            .w_full()
            .px_3()
            .py_1p5()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(text.into())
            .into_any_element()
    }
}

/// Open a list at a point of the window (also the Tab palette of a graph).
pub fn open<E: Studio>(
    this: &mut E,
    at: Point<Pixels>,
    width: Pixels,
    items: Vec<Item<E>>,
    window: &mut Window,
    cx: &mut Context<E>,
) {
    let search = cx.new(|cx| {
        InputState::new(window, cx).placeholder(t!("SkeletalEditor.Fields.Search").to_string())
    });
    let searchable = items.len() > 7;
    let focus = cx.focus_handle();
    if searchable {
        search.update(cx, |s, cx| s.focus(window, cx));
    } else {
        focus.focus(window, cx);
    }
    let sub = cx.subscribe_in(
        &search,
        window,
        |this, _, e: &InputEvent, window, cx| match e {
            InputEvent::Change => {
                if let Some(open) = &mut this.shell_mut().fields.open {
                    open.index = 0;
                }
                cx.notify();
            }
            InputEvent::PressEnter { .. } => pick(this, None, window, cx),
            _ => {}
        },
    );
    let index = items.iter().position(|i| i.checked).unwrap_or(0);
    this.shell_mut().fields.open = Some(Open {
        at,
        width,
        items,
        search,
        searchable,
        focus,
        index,
        _sub: sub,
    });
    cx.notify();
}

impl<E> Open<E> {
    fn shown(&self, cx: &App) -> Vec<usize> {
        let q = self.search.read(cx).value().to_lowercase();
        (0..self.items.len())
            .filter(|i| {
                let item = &self.items[*i];
                q.is_empty()
                    || item.label.to_lowercase().contains(&q)
                    || item.detail.to_lowercase().contains(&q)
            })
            .collect()
    }
}

fn pick<E: Studio>(this: &mut E, item: Option<usize>, window: &mut Window, cx: &mut Context<E>) {
    let Some(open) = this.shell_mut().fields.open.take() else {
        return;
    };
    let shown = open.shown(cx);
    let chosen = item.or_else(|| shown.get(open.index).copied());
    this.shell().focus.focus(window, cx);
    if let Some(item) = chosen.and_then(|i| open.items.get(i)).filter(|i| i.enabled) {
        (item.run.clone())(this, window, cx);
        this.model_mut().end_gesture();
    }
    cx.notify();
}

/// The open list, drawn over everything by the shell.
pub fn overlay<E: Studio>(this: &E, cx: &mut Context<E>) -> Option<AnyElement> {
    let open = this.shell().fields.open.as_ref()?;
    let theme = cx.theme().clone();
    let shown = open.shown(cx);
    let rows = shown.iter().enumerate().map(|(n, &i)| {
        let item = &open.items[i];
        let enabled = item.enabled;
        h_flex()
            .id(("choice-item", i))
            .w_full()
            .h(px(26.0))
            .flex_shrink_0()
            .px_2()
            .gap_2()
            .items_center()
            .rounded(theme.radius)
            .text_xs()
            .when(n == open.index, |r| r.bg(theme.accent))
            .when(!enabled, |r| r.text_color(theme.muted_foreground))
            .when(enabled, |r| {
                r.cursor_pointer().hover(|s| s.bg(theme.accent))
            })
            .when(item.icon.is_none() && item.color.is_none(), |r| {
                r.child(
                    div().w(px(12.0)).children(
                        item.checked
                            .then(|| Icon::new(IconName::Check).size(tokens::ICON_ROW)),
                    ),
                )
            })
            .children(
                item.icon
                    .clone()
                    .map(|i| Icon::new(i).size(tokens::ICON_BUTTON)),
            )
            .children(
                item.color
                    .map(|c| div().size(px(9.0)).rounded_full().bg(to_hsla(c))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(item.label.clone()),
            )
            .when(!item.detail.is_empty(), |r| {
                r.child(
                    div()
                        .text_color(theme.muted_foreground)
                        .child(item.detail.clone()),
                )
            })
            .on_click(cx.listener(move |this, _, window, cx| pick(this, Some(i), window, cx)))
    });
    let list = v_flex()
        .id("choice-list")
        .w_full()
        .max_h(px(320.0))
        .overflow_y_scroll()
        .children(rows)
        .when(shown.is_empty(), |l| {
            l.child(
                div()
                    .p_2()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(t!("SkeletalEditor.Fields.NothingMatches").to_string()),
            )
        });
    let count = shown.len();
    Some(
        deferred(
            anchored()
                .position(open.at)
                .snap_to_window_with_margin(px(6.0))
                .child(
                    v_flex()
                        .occlude()
                        .track_focus(&open.focus)
                        .w(open.width.max(px(210.0)))
                        .p_1()
                        .gap_1()
                        .rounded(theme.radius)
                        .bg(theme.popover)
                        .border_1()
                        .border_color(theme.border)
                        .shadow_lg()
                        .capture_key_down(cx.listener(move |this, e: &KeyDownEvent, window, cx| {
                            let step = match e.keystroke.key.as_str() {
                                "down" => 1,
                                "up" => count.saturating_sub(1),
                                "escape" => {
                                    cancel(this, window, cx);
                                    cx.stop_propagation();
                                    return;
                                }
                                "enter" => {
                                    pick(this, None, window, cx);
                                    cx.stop_propagation();
                                    return;
                                }
                                _ => return,
                            };
                            if let Some(open) = &mut this.shell_mut().fields.open {
                                open.index = (open.index + step) % count.max(1);
                            }
                            cx.stop_propagation();
                            cx.notify();
                        }))
                        .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                            this.shell_mut().fields.open = None;
                            cx.notify();
                        }))
                        .when(open.searchable, |l| {
                            l.child(
                                TextInput::new(&open.search)
                                    .xsmall()
                                    .prefix(Icon::new(IconName::Search).size(tokens::ICON_ROW)),
                            )
                        })
                        .child(list),
                ),
        )
        .with_priority(3)
        .into_any_element(),
    )
}

/// A search box kept by the caller.
/// Who is who, at the bottom of a viewport.
pub fn legend(items: Vec<(Rgba4, String)>, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let items = items.into_iter().map(|(color, name)| {
        h_flex()
            .gap_2()
            .items_center()
            .child(div().size(px(9.0)).rounded_full().bg(to_hsla(color)))
            .child(name)
    });
    h_flex()
        .absolute()
        .bottom(px(10.0))
        .left_0()
        .right_0()
        .justify_center()
        .child(
            h_flex()
                .px_3()
                .py_1()
                .gap_5()
                .rounded(theme.radius)
                .bg(theme.background.opacity(0.85))
                .text_xs()
                .children(items),
        )
        .into_any_element()
}

pub fn search_box(input: &Entity<InputState>, cx: &App) -> AnyElement {
    div()
        .w_full()
        .flex_shrink_0()
        .p_1p5()
        .border_b_1()
        .border_color(cx.theme().border)
        .child(
            TextInput::new(input)
                .small()
                .prefix(Icon::new(IconName::Search).size(tokens::ICON_BUTTON))
                .cleanable(),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui::*` brings its own `test`.
    use core::prelude::v1::test;

    #[test]
    fn scrubbing_steps_and_clamps() {
        let n = Num::range(0.0, 2.0);
        assert_eq!(n.scrubbed(1.0, 10.0, Modifiers::default()), 1.1);
        assert_eq!(n.scrubbed(1.0, 9999.0, Modifiers::default()), 2.0);
        let shift = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        assert!((n.scrubbed(0.0, 10.0, shift) - 1.0).abs() < 1e-5);
        assert_eq!(at_track(&n, 150.0, 100.0, 100.0), 1.0);
    }
}
