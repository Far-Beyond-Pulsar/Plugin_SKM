//! A state machine as states and arrows. The file keeps transitions as nodes
//! wired between two states; here each is one arrow with its rule and duration.

use gpui::*;
use pulsar_reflection::{AnimationSequenceAssetKind, AssetKind, BlendSpaceAssetKind};
use rust_i18n::t;
use skeletal_assets::anim_graph::rule::{is_empty, SimpleRule};
use skeletal_assets::runtime::graph::machine::LiveState;
use ui::menu::{PopupMenu, PopupMenuItem};
use ui::IconName;

use super::GraphEditor;
use crate::anim_editors::anim_graph_model::{GraphRef, Transition};
use crate::anim_editors::selection::AnimSelection;
use crate::studio::fields::Item;
use crate::studio::shell::{edit, entry, Studio};
use crate::studio::surface::{
    alpha, hex, Align, Area, AssetDrag, Ev, HitKey, Painter, Pointer, Pt,
};

const W: f32 = 160.0;
const H: f32 = 58.0;
/// How far apart arrows between the same two states run.
const APART: f32 = 28.0;

/// Where the graph's origin is on the canvas, and its scale.
#[derive(Clone, Copy)]
pub struct View {
    x: f32,
    y: f32,
    zoom: f32,
}

impl View {
    fn at(&self, p: Pt) -> Pt {
        (self.x + p.0 * self.zoom, self.y + p.1 * self.zoom)
    }
    fn graph(&self, p: Pt) -> Pt {
        ((p.0 - self.x) / self.zoom, (p.1 - self.y) / self.zoom)
    }
}

struct Card {
    id: String,
    name: String,
    at: Pt,
}

struct Arrow {
    id: String,
    path: Vec<Pt>,
    /// Where its rule is written.
    pill: Pt,
    rule: String,
    duration: f32,
}

/// What the open machine looks like, made again when the document changes.
pub struct Picture {
    made_from: (u64, GraphRef),
    states: Vec<Card>,
    arrows: Vec<Arrow>,
    entry: Option<usize>,
}

/// The straight arrow between two cards, `shift` pixels beside their middles.
fn route(a: Pt, b: Pt, shift: f32) -> (Pt, Pt) {
    let (ca, cb) = (
        (a.0 + W / 2.0, a.1 + H / 2.0),
        (b.0 + W / 2.0, b.1 + H / 2.0),
    );
    let (dx, dy) = (cb.0 - ca.0, cb.1 - ca.1);
    let l = dx.hypot(dy).max(1e-3);
    let u = (dx / l, dy / l);
    let n = (-u.1 * shift, u.0 * shift);
    // How far from the middle a line towards `d` leaves the card.
    let edge = |d: Pt| {
        let side = |o: f32, d: f32, half: f32| {
            if d.abs() < 1e-6 {
                f32::MAX
            } else {
                (half.copysign(d) - o) / d
            }
        };
        side(n.0, d.0, W / 2.0 + 5.0)
            .min(side(n.1, d.1, H / 2.0 + 5.0))
            .max(0.0)
    };
    let (k0, k1) = (edge(u) - 4.0, edge((-u.0, -u.1)));
    (
        (ca.0 + n.0 + u.0 * k0, ca.1 + n.1 + u.1 * k0),
        (cb.0 + n.0 - u.0 * k1, cb.1 + n.1 - u.1 * k1),
    )
}

fn arrow_path(t: &Transition, all: &[Transition], from: Pt, to: Pt) -> (Vec<Pt>, Pt) {
    if t.from == t.to {
        let (x, y) = (from.0 + W * 0.6, from.1);
        let path = vec![
            (x, y - 2.0),
            (x, y - 30.0),
            (x + 44.0, y - 30.0),
            (x + 44.0, y - 4.0),
        ];
        return (path, (x + 22.0, y - 30.0));
    }
    let twins = all.iter().filter(|o| o.from == t.from && o.to == t.to);
    let place = twins.take_while(|o| o.id != t.id).count() as f32;
    let back = all.iter().any(|o| o.from == t.to && o.to == t.from);
    let shift = if back { APART * 0.75 } else { 0.0 } + place * APART;
    let (a, b) = route(from, to, shift);
    // Off the middle of a slanted arrow, where others tend to cross it.
    // Twins are too close for their labels to sit side by side: step down.
    let k = if (b.1 - a.1).abs() > 20.0 {
        (0.32 + place * 0.13).min(0.84)
    } else {
        0.5
    };
    let pill = (a.0 + (b.0 - a.0) * k, a.1 + (b.1 - a.1) * k);
    (vec![a, b], pill)
}

impl GraphEditor {
    pub(super) fn machine_id(&self) -> Option<String> {
        match self.model.active() {
            GraphRef::Sub(id) if self.in_machine() => Some(id.clone()),
            _ => None,
        }
    }

    /// Forget where the open machine is looked at from; it is fitted again.
    pub(super) fn fit_machine(&mut self) {
        if let Some(id) = self.machine_id() {
            self.views.remove(&id);
        }
    }

    fn redraw_picture(&mut self) {
        let from = (self.model.doc.generation(), self.model.active().clone());
        if self.picture.as_ref().is_some_and(|p| p.made_from == from) {
            return;
        }
        let g = self.model.graph();
        let mut states: Vec<Card> = g
            .nodes
            .values()
            .filter(|n| n.node_type == "sm.state")
            .map(|n| Card {
                id: n.id.clone(),
                name: self.model.node_name(g, &n.id),
                at: (n.position.x, n.position.y),
            })
            .collect();
        states.sort_by(|a, b| a.id.cmp(&b.id));
        let place = |id: &str| states.iter().find(|s| s.id == id).map(|s| s.at);
        let all = self.model.transitions();
        let arrows = all
            .iter()
            .filter_map(|t| {
                let (path, pill) = arrow_path(t, &all, place(&t.from)?, place(&t.to)?);
                Some(Arrow {
                    id: t.id.clone(),
                    path,
                    pill,
                    rule: self.rule_text(&t.id),
                    duration: t.duration,
                })
            })
            .collect();
        let entry = self.model.entry_state();
        let entry = states.iter().position(|s| Some(&s.id) == entry.as_ref());
        self.picture = Some(Picture {
            made_from: from,
            states,
            arrows,
            entry,
        });
    }

    /// A transition's rule in words.
    pub(super) fn rule_text(&self, transition: &str) -> String {
        match self.model.rule_graph(transition) {
            None => t!("SkeletalEditor.GraphMachine.NoRule").to_string(),
            Some(g) if is_empty(g) => t!("SkeletalEditor.GraphMachine.NoRule").to_string(),
            Some(g) => SimpleRule::read(g).map_or(
                t!("SkeletalEditor.GraphMachine.RuleGraph").to_string(),
                |r| r.text(),
            ),
        }
    }

    fn view(&mut self, size: Pt) -> View {
        let id = self.machine_id().unwrap_or_default();
        if let Some(view) = self.views.get(&id) {
            return *view;
        }
        let cards = self.picture.iter().flat_map(|p| &p.states);
        let (mut lo, mut hi) = ((f32::MAX, f32::MAX), (f32::MIN, f32::MIN));
        for c in cards {
            lo = (lo.0.min(c.at.0 - 130.0), lo.1.min(c.at.1 - 40.0));
            hi = (hi.0.max(c.at.0 + W), hi.1.max(c.at.1 + H));
        }
        if lo.0 > hi.0 {
            (lo, hi) = ((0.0, 0.0), (W, H));
        }
        let (w, h) = (hi.0 - lo.0, hi.1 - lo.1);
        let zoom = ((size.0 - 90.0) / w)
            .min((size.1 - 90.0) / h)
            .clamp(0.5, 1.1);
        let view = View {
            x: (size.0 - w * zoom) * 0.5 - lo.0 * zoom,
            y: ((size.1 - h * zoom) * 0.22).max(30.0) - lo.1 * zoom,
            zoom,
        };
        self.views.insert(id, view);
        view
    }

    pub(super) fn paint_grid(&mut self, p: &mut Painter) {
        self.redraw_picture();
        let view = self.view((p.w, p.h));
        let step = 24.0 * view.zoom;
        if step < 10.0 {
            return;
        }
        let ink = alpha(p.look.fg, 0.11);
        let mut x = view.x.rem_euclid(step);
        while x < p.w {
            let mut y = view.y.rem_euclid(step);
            while y < p.h {
                p.fill(x, y, 1.2, 1.2, ink);
                y += step;
            }
            x += step;
        }
    }

    pub(super) fn paint_machine(&mut self, p: &mut Painter) {
        self.redraw_picture();
        let view = self.view((p.w, p.h));
        let Some(picture) = &self.picture else { return };
        let (z, look, amber) = (view.zoom, p.look, hex(0xf59e0b));
        let picked = match &self.model.selection {
            AnimSelection::GraphNode { id } => Some(id.as_str()),
            _ => None,
        };
        let dead = |id: &str| {
            self.shell
                .derived
                .problems
                .iter()
                .find(|d| d.location.as_deref().and_then(|l| l.rsplit('/').next()) == Some(id))
        };
        let tip = |p: &mut Painter, at: Pt, u: Pt, color| {
            let back = |k: f32| {
                let (x, y) = (at.0 - u.0 * 10.0 * z, at.1 - u.1 * 10.0 * z);
                (x - u.1 * k * z, y + u.0 * k * z)
            };
            p.triangle(at, back(6.0), back(-6.0), color);
        };
        if let Some(c) = picture.entry.map(|i| &picture.states[i]) {
            let (x, y) = view.at((c.at.0 - 118.0, c.at.1 + H / 2.0));
            let end = view.at((c.at.0 - 6.0, 0.0)).0;
            p.card(
                x,
                y - 13.0 * z,
                62.0 * z,
                26.0 * z,
                13.0 * z,
                hex(0x3b2a0b),
                amber,
                1.0,
            );
            p.label(
                t!("SkeletalEditor.GraphMachine.Entry").to_string(),
                (x + 31.0 * z, y),
                12.0 * z,
                hex(0xfde68a),
                false,
                Align::Center,
                None,
            );
            p.line((x + 62.0 * z, y), (end - 6.0 * z, y), amber, 1.8 * z);
            tip(p, (end, y), (1.0, 0.0), amber);
        }
        for (i, a) in picture.arrows.iter().enumerate() {
            let on = picked == Some(a.id.as_str());
            let run = self.live.running.iter().find(|r| r.0 == a.id).map(|r| r.1);
            let bad = dead(&a.id).is_some();
            let color = match (run, on, bad) {
                (Some(_), ..) => look.orange,
                (_, true, _) => look.blue,
                (_, _, true) => hex(0xa16207),
                _ => hex(0x8a8a8a),
            };
            let width = if on || run.is_some() { 3.0 } else { 1.8 } * z;
            let path: Vec<Pt> = a.path.iter().map(|q| view.at(*q)).collect();
            for pair in path.windows(2) {
                let key = HitKey::new("arrow", i as u32, 0);
                p.hit_area(
                    key,
                    Area::Along(pair[0], pair[1], 7.0),
                    CursorStyle::PointingHand,
                    None,
                );
                if bad && !on && run.is_none() {
                    p.dashed(pair[0], pair[1], color, width);
                } else {
                    p.line(pair[0], pair[1], color, width);
                }
            }
            if let [.., b, c] = path[..] {
                let l = (c.0 - b.0).hypot(c.1 - b.1).max(1e-3);
                tip(p, c, ((c.0 - b.0) / l, (c.1 - b.1) / l), color);
                if let Some(k) = run {
                    p.dot(
                        (b.0 + (c.0 - b.0) * k, b.1 + (c.1 - b.1) * k),
                        6.0 * z,
                        look.fg,
                    );
                }
            }
        }
        if let Some((from, to)) = &self.linking {
            if let Some(c) = picture.states.iter().find(|s| s.id == *from) {
                p.line(
                    view.at((c.at.0 + W / 2.0, c.at.1 + H / 2.0)),
                    *to,
                    look.blue,
                    2.0,
                );
            }
        }
        for (i, c) in picture.states.iter().enumerate() {
            let (x, y) = view.at(c.at);
            let (w, h) = (W * z, H * z);
            let live = self.live.states.iter().find(|s| s.node == c.id);
            let weight = live.map_or(0.0, |s: &LiveState| s.weight);
            let rim = p.hit(
                HitKey::new("rim", i as u32, 0),
                x - 7.0,
                y - 7.0,
                w + 14.0,
                h + 14.0,
                CursorStyle::Crosshair,
            );
            p.tip(t!("SkeletalEditor.GraphMachine.DragToAnotherStateToAdd").to_string());
            let hot = p.hit(
                HitKey::new("state", i as u32, 0),
                x + 5.0,
                y + 5.0,
                w - 10.0,
                h - 10.0,
                CursorStyle::OpenHand,
            );
            let (on, active) = (picked == Some(c.id.as_str()), weight > 0.5);
            let fill = match (active, hot) {
                (true, _) => hex(0x14204a),
                (_, true) => hex(0x202020),
                _ => hex(0x171717),
            };
            let line = match (on, active, rim, dead(&c.id).is_some()) {
                (true, ..) => look.fg,
                (_, true, ..) => look.blue,
                (_, _, true, _) => hex(0x737373),
                (.., true) => hex(0xca8a04),
                _ => hex(0x404040),
            };
            p.card(
                x,
                y,
                w,
                h,
                9.0 * z,
                fill,
                line,
                if on || active { 2.0 } else { 1.0 },
            );
            p.label(
                c.name.clone(),
                (x + 14.0 * z, y + 21.0 * z),
                14.0 * z,
                look.fg,
                true,
                Align::Left,
                Some((W - 60.0) * z),
            );
            if weight > 0.005 {
                let share = format!("{:.0}%", weight * 100.0);
                p.label(
                    share,
                    (x + (W - 12.0) * z, y + 21.0 * z),
                    12.0 * z,
                    hex(0x93c5fd),
                    false,
                    Align::Right,
                    None,
                );
            }
            let bar = (W - 28.0) * z;
            p.round(
                x + 14.0 * z,
                y + 38.0 * z,
                bar,
                5.0 * z,
                2.5 * z,
                hex(0x303030),
            );
            if let Some(k) = live.and_then(|s| s.progress) {
                p.round(
                    x + 14.0 * z,
                    y + 38.0 * z,
                    bar * k,
                    5.0 * z,
                    2.5 * z,
                    look.blue,
                );
            }
        }
        for (i, a) in picture.arrows.iter().enumerate() {
            let at = view.at(a.pill);
            let took = format!("{} s", (a.duration * 100.0).round() / 100.0);
            let size = 12.0 * z;
            let (w1, w2) = (p.text_width(&a.rule, size), p.text_width(&took, size));
            let w = w1 + w2 + 26.0 * z;
            let (x, y) = (at.0 - w * 0.5, at.1 - 11.0 * z);
            let hot = p.hit(
                HitKey::new("arrow", i as u32, 1),
                x,
                y,
                w,
                22.0 * z,
                CursorStyle::PointingHand,
            );
            let problem = dead(&a.id);
            if let Some(d) = problem {
                p.tip(d.message.clone());
            }
            let run = self.live.running.iter().any(|r| r.0 == a.id);
            let (fill, line) = match (run, picked == Some(a.id.as_str()), problem.is_some()) {
                (true, ..) => (hex(0x7c2d12), hex(0xfdba74)),
                (_, true, _) => (hex(0x1e3a8a), hex(0x93c5fd)),
                (_, _, bad) => (
                    if hot { hex(0x2a2a2a) } else { look.bg },
                    hex(if bad { 0xca8a04 } else { 0x404040 }),
                ),
            };
            p.card(x, y, w, 22.0 * z, 6.0 * z, fill, line, 1.0);
            let ink = if problem.is_some() {
                hex(0xfacc15)
            } else {
                look.fg
            };
            p.label(
                a.rule.clone(),
                (x + 9.0 * z, at.1),
                size,
                ink,
                false,
                Align::Left,
                None,
            );
            p.label(
                took,
                (x + w - 9.0 * z, at.1),
                size,
                look.dim,
                false,
                Align::Right,
                None,
            );
        }
        if let Some(at) = self.dropping {
            let (w, h) = (W * z, H * z);
            p.card(
                at.0 - w / 2.0,
                at.1 - h / 2.0,
                w,
                h,
                9.0 * z,
                alpha(look.blue, 0.15),
                look.blue,
                1.5,
            );
        }
    }

    fn state_at(&self, key: HitKey) -> Option<String> {
        let states = &self.picture.as_ref()?.states;
        let on = matches!(key.kind, "state" | "rim");
        Some(states.get(key.a as usize).filter(|_| on)?.id.clone())
    }

    fn arrow_at(&self, key: HitKey) -> Option<String> {
        let arrows = &self.picture.as_ref()?.arrows;
        Some(
            arrows
                .get(key.a as usize)
                .filter(|_| key.kind == "arrow")?
                .id
                .clone(),
        )
    }

    fn state_under(&self, at: Pt) -> Option<String> {
        let view = self.views.get(&self.machine_id()?)?;
        let (x, y) = view.graph(at);
        let states = &self.picture.as_ref()?.states;
        let hit = |c: &&Card| x > c.at.0 && x < c.at.0 + W && y > c.at.1 && y < c.at.1 + H;
        Some(states.iter().find(hit)?.id.clone())
    }

    pub(super) fn on_machine(
        &mut self,
        key: HitKey,
        ev: Ev,
        e: Pointer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.notify();
        let Some(id) = self.machine_id() else { return };
        let Some(view) = self.views.get_mut(&id) else {
            return;
        };
        match ev {
            Ev::Wheel(_, dy) => {
                let zoom = (view.zoom * (dy * 0.0025).exp()).clamp(0.3, 2.0);
                let k = zoom / view.zoom;
                view.x = e.at.0 - (e.at.0 - view.x) * k;
                view.y = e.at.1 - (e.at.1 - view.y) * k;
                view.zoom = zoom;
                return;
            }
            Ev::Pan => {
                (view.x, view.y) = (view.x + e.delta.0, view.y + e.delta.1);
                return;
            }
            Ev::Drag if key == HitKey::BACK => {
                (view.x, view.y) = (view.x + e.delta.0, view.y + e.delta.1);
                return;
            }
            _ => {}
        }
        let view = *view;
        if let Some(state) = self.state_at(key) {
            match (ev, key.kind) {
                (Ev::Down, _) => {
                    self.model.select_node(&state);
                    let at = self.model.graph().nodes.get(&state).map(|n| &n.position);
                    self.grab = at.map_or((0.0, 0.0), |p| (p.x, p.y));
                }
                (Ev::Drag, "rim") => self.linking = Some((state, e.at)),
                (Ev::Drag, _) => {
                    let by = |a: f32, b: f32| (b - a) / view.zoom;
                    let x = self.grab.0 + by(e.start.0, e.at.0);
                    let y = self.grab.1 + by(e.start.1, e.at.1);
                    self.model.move_node(&state, x.round(), y.round());
                }
                (Ev::Drop, "rim") => {
                    self.linking = None;
                    if let Some(to) = self.state_under(e.at).filter(|to| *to != state) {
                        edit(self, window, cx, |m| {
                            m.add_transition(&state, &to).map(|_| ())
                        });
                    }
                }
                (Ev::Double, _) => self.enter(&state, window, cx),
                _ => {}
            }
        } else if let Some(arrow) = self.arrow_at(key) {
            match ev {
                Ev::Down => drop(self.model.select_node(&arrow)),
                Ev::Double => self.enter(&arrow, window, cx),
                _ => {}
            }
        } else {
            match ev {
                Ev::Click => self.model.selection = AnimSelection::None,
                Ev::Double => {
                    let at = window.mouse_position();
                    self.offer_states(at, view.graph(e.at), window, cx);
                }
                _ => {}
            }
        }
        if matches!(ev, Ev::Drop | Ev::Click) {
            self.model.end_gesture();
        }
    }

    pub(super) fn machine_menu(
        &mut self,
        key: HitKey,
        e: Pointer,
        mut menu: PopupMenu,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> PopupMenu {
        cx.notify();
        let me = cx.entity().downgrade();
        if let Some(arrow) = self.arrow_at(key) {
            self.model.select_node(&arrow);
            return menu
                .item(entry(
                    &me,
                    t!("SkeletalEditor.GraphMachine.OpenTheRuleAsAGraph").to_string(),
                    move |e, w, cx| e.enter(&arrow, w, cx),
                ))
                .separator()
                .item(entry(
                    &me,
                    t!("SkeletalEditor.GraphMachine.DeleteTransition").to_string(),
                    |e, w, cx| e.delete(w, cx),
                ));
        }
        if let Some(state) = self.state_at(key) {
            self.model.select_node(&state);
            let (open, first) = (state.clone(), state.clone());
            menu = menu
                .item(entry(
                    &me,
                    t!("SkeletalEditor.GraphMachine.OpenThePoseGraph").to_string(),
                    move |e, w, cx| e.enter(&open, w, cx),
                ))
                .item(entry(
                    &me,
                    t!("SkeletalEditor.GraphMachine.StartHere").to_string(),
                    move |e, w, cx| {
                        edit(e, w, cx, |m| m.set_default_state(&first));
                    },
                ))
                .separator();
            for c in self
                .picture
                .iter()
                .flat_map(|p| &p.states)
                .filter(|c| c.id != state)
            {
                let (from, to) = (state.clone(), c.id.clone());
                menu = menu.item(entry(
                    &me,
                    t!(
                        "SkeletalEditor.GraphMachine.AddTransitionToName",
                        name = c.name
                    )
                    .to_string(),
                    move |e, w, cx| {
                        edit(e, w, cx, |m| m.add_transition(&from, &to).map(|_| ()));
                    },
                ));
            }
            return menu.separator().item(entry(
                &me,
                t!("SkeletalEditor.GraphMachine.DeleteState").to_string(),
                |e, w, cx| e.delete(w, cx),
            ));
        }
        let size = self.machine.read(cx).size();
        let at = self.view(size).graph(e.at);
        for (label, plays) in self.state_choices() {
            let me = me.clone();
            menu = menu.item(PopupMenuItem::new(label).on_click(move |_, w, cx| {
                let _ = me.update(cx, |e, cx| e.add_state(plays.clone(), at, w, cx));
            }));
        }
        menu
    }

    /// What a new state can play: label, and asset kind, id and name.
    fn state_choices(&self) -> Vec<(String, Option<(&'static str, String, String)>)> {
        use crate::studio::assets::of_kind;
        let mut out = vec![(
            t!("SkeletalEditor.GraphMachine.NewEmptyState").to_string(),
            None,
        )];
        for kind in [BlendSpaceAssetKind::KIND, AnimationSequenceAssetKind::KIND] {
            for (id, name) in of_kind(self, kind) {
                out.push((
                    t!(
                        "SkeletalEditor.GraphMachine.NewStatePlayingName",
                        name = name
                    )
                    .to_string(),
                    Some((kind, id, name)),
                ));
            }
        }
        out
    }

    /// The list of states to add, `at` a place of the window and of the graph.
    pub(super) fn offer_states(
        &mut self,
        at: Point<Pixels>,
        place: Pt,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let items = self
            .state_choices()
            .into_iter()
            .map(|(label, plays)| {
                let icon = if plays.is_some() {
                    IconName::Movie
                } else {
                    IconName::Square
                };
                Item::new(label, move |e: &mut Self, w, cx| {
                    e.add_state(plays.clone(), place, w, cx)
                })
                .icon(icon)
            })
            .collect();
        crate::studio::fields::open(self, at, px(280.0), items, window, cx);
    }

    /// The middle of what the canvas shows, in the graph.
    pub(super) fn machine_middle(&mut self, cx: &App) -> Pt {
        let size = self.machine.read(cx).size();
        self.view(size).graph((size.0 * 0.4, size.1 * 0.5))
    }

    fn add_state(
        &mut self,
        plays: Option<(&'static str, String, String)>,
        at: Pt,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let at = ((at.0 - W / 2.0).round(), (at.1 - H / 2.0).round());
        edit(self, window, cx, |m| {
            m.as_one(&t!("SkeletalEditor.GraphMachine.AddState"), |m| {
                let name = plays.as_ref().map_or_else(
                    || t!("SkeletalEditor.GraphMachine.State").to_string(),
                    |p| p.2.clone(),
                );
                let id = m.add_state(&name, at)?;
                if let Some((kind, asset, _)) = &plays {
                    m.set_plays(&id, kind, asset)?;
                }
                Ok(())
            })
        });
    }

    pub(super) fn drop_on_machine(
        &mut self,
        asset: &AssetDrag,
        at: Pt,
        done: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let size = self.machine.read(cx).size();
        let over = at.0 > 0.0 && at.1 > 0.0 && at.0 < size.0 && at.1 < size.1;
        let kind = [AnimationSequenceAssetKind::KIND, BlendSpaceAssetKind::KIND]
            .into_iter()
            .find(|k| *k == asset.kind);
        self.dropping = (over && kind.is_some()).then_some(at);
        let Some(kind) = kind.filter(|_| over && done) else {
            return;
        };
        self.dropping = None;
        match self.state_under(at) {
            Some(state) => {
                edit(self, window, cx, |m| m.set_plays(&state, kind, &asset.id));
            }
            None => {
                let place = self.view(size).graph(at);
                let plays = (kind, asset.id.to_string(), asset.name.to_string());
                self.add_state(Some(plays), place, window, cx);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui::*` brings its own `test`.
    use core::prelude::v1::test;

    fn t(id: &str, from: &str, to: &str) -> Transition {
        Transition {
            id: id.into(),
            from: from.into(),
            to: to.into(),
            duration: 0.2,
            priority: 0,
        }
    }

    #[test]
    fn arrows_start_and_end_outside_their_states_and_never_share_a_line() {
        let all = [t("1", "a", "b"), t("2", "b", "a"), t("3", "a", "b")];
        let (a, b) = ((0.0, 0.0), (400.0, 90.0));
        let paths: Vec<_> = all
            .iter()
            .map(|t| {
                if t.from == "a" {
                    arrow_path(t, &all, a, b)
                } else {
                    arrow_path(t, &all, b, a)
                }
            })
            .collect();
        let inside = |p: Pt, c: Pt| p.0 > c.0 && p.0 < c.0 + W && p.1 > c.1 && p.1 < c.1 + H;
        for (path, _) in &paths {
            assert!(
                path.iter().all(|p| !inside(*p, a) && !inside(*p, b)),
                "{path:?}"
            );
        }
        for i in 0..3 {
            for j in 0..i {
                let (p, q) = (paths[i].1, paths[j].1);
                assert!(
                    (p.0 - q.0).hypot(p.1 - q.1) > 20.0,
                    "rules {i} and {j} overlap"
                );
            }
        }
    }

    #[test]
    fn a_state_can_lead_back_to_itself() {
        let own = t("1", "a", "a");
        let (path, _) = arrow_path(&own, std::slice::from_ref(&own), (0.0, 0.0), (0.0, 0.0));
        assert!(path.len() > 2 && path.iter().all(|p| p.0.is_finite() && p.1 < 0.0));
    }
}
