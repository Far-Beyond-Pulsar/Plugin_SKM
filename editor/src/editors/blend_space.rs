//! Blend Space: clips on a map. Move through it and watch the result beside it.

use rust_i18n::t;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::*;
use plugin_editor_api::PluginError;
use pulsar_reflection::{
    AnimationSequenceAssetKind, AssetKind, AssetRef, BlendSpaceAssetKind, SkeletonAssetKind,
};
use skeletal_assets::blend_space::{BlendSpaceAsset, EdgePolicy, SampleLoop, SyncMode};
use skeletal_assets::runtime::blendspace::smooth;
use skeletal_assets::runtime::pose::Curves;
use ui::button::{Button, ButtonVariants};
use ui::menu::PopupMenu;
use ui::timeline::Clock;
use ui::{h_flex, v_flex, ActiveTheme, Icon, IconName, Selectable, Sizable};
use ui_common::tokens;

use crate::anim_editors::blend_space_model::BlendSpaceModel;
use crate::anim_editors::graph_preview::ProjectAssets;
use crate::anim_editors::refs::ProjectRefIndex;
use crate::anim_editors::selection::AnimSelection;
use crate::anim_editors::skin_preview::{world_of, BlendSpacePreview, OverlaySource};
use crate::anim_editors::store::FsStore;
use crate::studio::assets;
use crate::studio::clock::{choices, play_bar, tool, Choice, LiveView};
use crate::studio::fields::{self, Item, Num, Ui, NUM};
use crate::studio::rig::{self, RigSlot};
use crate::studio::shell::{edit, entry, open_asset, used_by, Kind, Shell, Studio};
use crate::studio::stage::{Actor, Scene, Stage, StageSpec, World};
use crate::studio::surface::{
    alpha, hex, Align, AssetDrag, Canvas2d, CanvasSpec, Ev, HitKey, Painter, Pointer, Pt,
};

/// The map's rectangle on its canvas and the axes it spans.
#[derive(Clone, Copy, Default)]
struct Map {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    xs: (f32, f32),
    /// `None` for a one dimensional space.
    ys: Option<(f32, f32)>,
}

impl Map {
    fn of(asset: &BlendSpaceAsset, w: f32, h: f32) -> Self {
        let ys = asset.y_axis.as_ref().map(|a| (a.min, a.max));
        let left = if ys.is_some() { 56.0 } else { 28.0 };
        Self {
            x: left,
            y: 34.0,
            w: (w - left - 28.0).max(10.0),
            h: (h - 34.0 - 54.0).max(10.0),
            xs: (asset.x_axis.min, asset.x_axis.max),
            ys,
        }
    }
    fn at(&self, x: f32, y: f32) -> Pt {
        let u = |v: f32, (a, b): (f32, f32)| (v - a) / (b - a).max(1e-9);
        let down = self.ys.map_or(0.5, |ys| 1.0 - u(y, ys));
        (self.x + u(x, self.xs) * self.w, self.y + down * self.h)
    }
    /// The input under a place on the canvas, kept inside the axes.
    fn input(&self, p: Pt) -> (f32, f32) {
        let u = ((p.0 - self.x) / self.w).clamp(0.0, 1.0);
        let v = 1.0 - ((p.1 - self.y) / self.h).clamp(0.0, 1.0);
        let along = |(a, b): (f32, f32), k: f32| a + (b - a) * k;
        (along(self.xs, u), self.ys.map_or(0.0, |ys| along(ys, v)))
    }
}

pub struct BlendSpaceEditor {
    model: BlendSpaceModel,
    shell: Shell<Self>,
    rig: RigSlot,
    stage: Entity<Stage<Self>>,
    map: Entity<Canvas2d<Self>>,
    list: Entity<LiveView<Self>>,
    plot: Map,
    source: ProjectAssets,
    names: HashMap<String, SharedString>,
    preview: Option<BlendSpacePreview>,
    trouble: Option<String>,
    built: Option<u64>,
    world: World,
    curves: Curves,
    /// Where the puck was put. The input follows it by the axes' smoothing.
    puck: (f32, f32),
    /// Seconds along the automatic path.
    drive: Option<f32>,
    grab: Pt,
    dropping: Option<Pt>,
}

crate::editor_model!(BlendSpaceModel, BlendSpaceAssetKind::KIND);
studio_panel!(BlendSpaceEditor, "blend-space-editor");

impl BlendSpaceEditor {
    pub fn open(path: PathBuf, _: &mut Window, cx: &mut App) -> Result<Entity<Self>, PluginError> {
        let text = BlendSpaceAsset::default().to_text().unwrap_or_default();
        let mut model = BlendSpaceModel::open(Arc::new(FsStore), &path, &text)
            .map_err(|message| PluginError::Other { message })?;
        let a = model.asset();
        let middle = |a: &skeletal_assets::blend_space::BlendAxis| (a.min + a.max) * 0.5;
        let puck = (middle(&a.x_axis), a.y_axis.as_ref().map_or(0.0, middle));
        model.set_input(puck.0, puck.1);
        Ok(cx.new(|cx| {
            let me = cx.entity();
            let stage = Stage::new(
                &me,
                StageSpec {
                    scene: Self::scene,
                    event: |_, _, _, _| {},
                    tools: |_, _| Vec::new(),
                },
                cx,
            );
            let map = Canvas2d::new(
                &me,
                CanvasSpec {
                    id: "blend-map",
                    base: Self::paint_map,
                    over: Self::paint_samples,
                    event: Self::on_map,
                    menu: Some(Self::map_menu),
                    drop: Some(Self::on_drop),
                },
                cx,
            );
            let list = LiveView::new(&me, Self::samples, cx);
            let mut shell = Shell::new(&path, cx);
            shell.clock = Clock::playing();
            shell.live(&stage);
            shell.live(&map);
            shell.live(&list);
            let source = ProjectAssets::new(&shell.root);
            let mut this = Self {
                model,
                shell,
                rig: RigSlot::default(),
                stage,
                map,
                list,
                plot: Map::default(),
                source,
                names: HashMap::new(),
                preview: None,
                trouble: None,
                built: None,
                world: World::new(),
                curves: Curves::new(),
                puck,
                drive: None,
                grab: (0.0, 0.0),
                dropping: None,
            };
            this.follow_rig(cx);
            this
        }))
    }

    fn follow_rig(&mut self, cx: &mut Context<Self>) {
        let skeleton = Studio::skeleton(self);
        rig::follow(
            self,
            |e| &mut e.rig,
            skeleton,
            None,
            |e, cx| {
                e.built = None;
                e.pose(0.0);
                if e.rig.fresh {
                    e.stage.update(cx, |s, _| s.refit());
                }
            },
            cx,
        );
    }

    /// Whether the character plays an older version of the document.
    fn stale(&self) -> bool {
        self.built != Some(self.model.doc.generation()) && !self.model.doc.in_gesture()
    }

    fn rebuild(&mut self) {
        let Some(rig) = &self.rig.rig else {
            return;
        };
        self.built = Some(self.model.doc.generation());
        // The puck is eased here, so that it also moves while paused.
        let mut asset = self.model.asset().clone();
        asset.x_axis.smoothing_time = 0.0;
        if let Some(y) = &mut asset.y_axis {
            y.smoothing_time = 0.0;
        }
        let asset = Arc::new(asset);
        let overlay = OverlaySource {
            base: &self.source,
            blend_space: Some(asset.clone()),
            montage: None,
        };
        match BlendSpacePreview::build(&asset, rig, &overlay) {
            Ok(preview) => (self.preview, self.trouble) = (Some(preview), None),
            Err(errors) => {
                self.preview = None;
                self.trouble = errors.first().map(|d| d.message.clone());
            }
        }
    }

    fn pose(&mut self, dt: f32) {
        if self.stale() {
            self.rebuild();
        }
        let Some(rig) = &self.rig.rig else {
            return;
        };
        self.curves.clear();
        self.world = match &mut self.preview {
            Some(preview) => {
                preview.set_input(self.model.input.0, self.model.input.1);
                let pose = preview.advance(dt);
                self.curves.clone_from(&pose.curves);
                world_of(rig, &pose)
            }
            None => rig::bind_world(&rig.skeleton),
        };
    }

    fn scene(&self) -> Scene<'_> {
        let empty = self.model.asset().samples.is_empty();
        let mut scene = Scene {
            message: self.rig.message(),
            caption: match empty {
                true => Some(t!("SkeletalEditor.BlendSpace.DragAClipFromAssetsOnto").to_string()),
                false => self.trouble.clone(),
            },
            ..Scene::default()
        };
        if let Some(rig) = &self.rig.rig {
            let mut actor = Actor::new(&rig.skeleton, &self.world);
            actor.mesh = rig.mesh.as_ref();
            actor.curves = Some(&self.curves);
            actor.pickable = false;
            scene.actors.push(actor);
        }
        scene
    }

    fn name(&mut self, sequence: Option<&str>) -> SharedString {
        let Some(id) = sequence else {
            return t!("SkeletalEditor.BlendSpace.NoClip").to_string().into();
        };
        if let Some(name) = self.names.get(id) {
            return name.clone();
        }
        use skeletal_assets::runtime::graph::compile::AssetSource;
        let name = self.source.sequence(id).map(|a| a.clip.name.clone());
        let name: SharedString = name
            .unwrap_or_else(|| t!("SkeletalEditor.BlendSpace.MissingClip").to_string())
            .into();
        self.names.insert(id.to_string(), name.clone());
        name
    }

    fn weights(&mut self) -> HashMap<String, f32> {
        self.model.preview().weights.into_iter().collect()
    }

    // ---- map ------------------------------------------------------------

    fn paint_map(&mut self, p: &mut Painter) {
        let map = Map::of(self.model.asset(), p.w, p.h);
        self.plot = map;
        let a = self.model.asset();
        let look = p.look;
        p.card(
            map.x,
            map.y,
            map.w,
            map.h,
            2.0,
            look.panel,
            look.border,
            1.0,
        );
        let steps = |n: u32| (0..=n * 2).map(move |i| (i as f32 / (n * 2) as f32, i % 2 == 0));
        let print = |v: f32| crate::studio::model::fmt_f32((v * 100.0).round() / 100.0);
        for (u, whole) in steps(a.x_axis.grid_divisions.clamp(1, 32)) {
            let x = (map.x + u * map.w).round();
            p.fill(
                x,
                map.y,
                1.0,
                map.h,
                alpha(look.border, if whole { 0.9 } else { 0.4 }),
            );
            if whole {
                let v = a.x_axis.min + u * a.x_axis.span();
                p.label(
                    print(v),
                    (x, map.y + map.h + 14.0),
                    11.0,
                    look.dim,
                    false,
                    Align::Center,
                    None,
                );
            }
        }
        let below = (map.x + map.w * 0.5, map.y + map.h + 36.0);
        p.label(
            a.x_axis.name.clone(),
            below,
            12.0,
            look.fg,
            true,
            Align::Center,
            None,
        );
        if let Some(axis) = &a.y_axis {
            for (u, whole) in steps(axis.grid_divisions.clamp(1, 32)) {
                let y = (map.y + (1.0 - u) * map.h).round();
                p.fill(
                    map.x,
                    y,
                    map.w,
                    1.0,
                    alpha(look.border, if whole { 0.9 } else { 0.4 }),
                );
                if whole {
                    let v = axis.min + u * axis.span();
                    p.label(
                        print(v),
                        (map.x - 8.0, y),
                        11.0,
                        look.dim,
                        false,
                        Align::Right,
                        None,
                    );
                }
            }
            p.label(
                axis.name.clone(),
                (map.x, map.y - 16.0),
                12.0,
                look.fg,
                true,
                Align::Left,
                None,
            );
        } else {
            let y = map.y + map.h * 0.5;
            p.fill(map.x, y - 1.0, map.w, 2.0, hex(0x525252));
        }
    }

    /// What moves with the puck: the triangle it is in, shares and the puck.
    fn paint_samples(&mut self, p: &mut Painter) {
        let map = self.plot;
        let blend = self.model.preview();
        let samples: Vec<(String, Pt, Option<String>, String)> = self
            .model
            .asset()
            .samples
            .iter()
            .map(|s| {
                let clip = s.sequence.as_ref().map(|r| r.as_str().to_string());
                let place = match s.y {
                    Some(y) => format!("{:.0}, {y:.0}", s.x),
                    None => format!("{:.2}", s.x),
                };
                (s.id.clone(), map.at(s.x, s.y.unwrap_or(0.0)), clip, place)
            })
            .collect();
        let place = |id: &str| samples.iter().find(|s| s.0 == id).map(|s| s.1);
        let share = |id: &str| {
            blend
                .weights
                .iter()
                .find(|w| w.0 == id)
                .map_or(0.0, |w| w.1)
        };
        let look = p.look;
        let here = map.at(self.model.input.0, self.model.input.1);
        let gray = hex(0x3a3a3a);
        for corners in &blend.triangles {
            let Some(q) = corners
                .iter()
                .map(|c| place(c))
                .collect::<Option<Vec<Pt>>>()
            else {
                continue;
            };
            let live =
                blend.weights.len() > 1 && blend.weights.iter().all(|w| corners.contains(&w.0));
            if live {
                p.triangle(q[0], q[1], q[2], alpha(look.blue, 0.13));
            }
            let (c, w) = if live { (look.blue, 1.5) } else { (gray, 1.0) };
            p.path(&[q[0], q[1], q[2], q[0]], c, w);
        }
        for (id, weight) in &blend.weights {
            if let Some(to) = place(id) {
                p.line(
                    here,
                    to,
                    alpha(hex(0x93c5fd), 0.25 + weight * 0.7),
                    1.0 + weight * 3.0,
                );
            }
        }
        let picked = self.model.selected_sample().map(|s| s.id.clone());
        for (i, (id, (x, y), clip, coordinates)) in samples.iter().enumerate() {
            let (on, v) = (picked.as_ref() == Some(id), share(id));
            let key = HitKey::new("sample", i as u32, 0);
            let hot = p.hit(key, x - 11.0, y - 11.0, 22.0, 22.0, CursorStyle::OpenHand);
            let name = self.name(clip.as_deref());
            p.tip(format!("{name} ({coordinates})"));
            if v > 0.005 {
                let turn = |k: f32| {
                    let a = k * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
                    (x + a.cos() * 12.0, y + a.sin() * 12.0)
                };
                let n = (v * 40.0).ceil().max(1.0) as usize;
                let ring: Vec<Pt> = (0..=n).map(|k| turn(v * k as f32 / n as f32)).collect();
                p.path(&ring, look.blue, 3.5);
            }
            let fill = if on {
                look.blue
            } else {
                hex(if hot { 0x525252 } else { 0x262626 })
            };
            p.ring(
                (*x, *y),
                7.0,
                fill,
                if on { look.fg } else { hex(0xd4d4d4) },
                1.5,
            );
            let live = v > 0.005 || on;
            let text = match v > 0.005 {
                true => format!("{name}  {:.0}%", v * 100.0),
                false => name.to_string(),
            };
            let wide = p.text_width(&text, 12.0) + 10.0;
            let (left, top) = if live {
                let flip = x + wide + 15.0 > map.x + map.w;
                (if flip { x - wide - 15.0 } else { x + 15.0 }, y - 9.0)
            } else {
                let last = (map.x + map.w - wide - 2.0).max(map.x + 2.0);
                let low = *y > map.y + map.h - 30.0;
                (
                    (x - wide * 0.5).clamp(map.x + 2.0, last),
                    if low { y - 28.0 } else { y + 10.0 },
                )
            };
            p.round(left, top, wide, 18.0, 4.0, alpha(look.bg, 0.8));
            p.text_in(
                text,
                left + 5.0,
                top + 9.0,
                if live { look.fg } else { look.dim },
                wide,
            );
        }
        let goal = map.at(self.puck.0, self.puck.1);
        if (goal.0 - here.0).hypot(goal.1 - here.1) > 3.0 {
            p.ring(
                goal,
                6.0,
                alpha(look.orange, 0.0),
                alpha(look.orange, 0.6),
                1.5,
            );
        }
        let hot = p.hit(
            HitKey::new("puck", 0, 0),
            goal.0 - 13.0,
            goal.1 - 13.0,
            26.0,
            26.0,
            CursorStyle::OpenHand,
        );
        p.tip(t!("SkeletalEditor.BlendSpace.DragToPreviewShiftForFine").to_string());
        p.ring(
            here,
            if hot { 10.0 } else { 8.5 },
            look.orange,
            look.fg,
            2.0,
        );
        p.line((here.0 - 4.0, here.1), (here.0 + 4.0, here.1), look.fg, 1.4);
        p.line((here.0, here.1 - 4.0), (here.0, here.1 + 4.0), look.fg, 1.4);
        if let Some(at) = self.dropping {
            let (x, y) = map.input(at);
            let (x, y) = self.model.snapped_place(x, y);
            p.ring(map.at(x, y), 12.0, alpha(look.blue, 0.15), look.blue, 1.5);
        }
    }

    fn move_puck(&mut self, to: (f32, f32)) {
        self.puck = to;
        self.drive = None;
        if !self.shell.clock.playing {
            self.model.set_input(to.0, to.1);
        }
    }

    fn sample_id(&self, key: HitKey) -> Option<String> {
        let i = (key.kind == "sample").then_some(key.a as usize)?;
        Some(self.model.asset().samples.get(i)?.id.clone())
    }

    fn on_map(
        &mut self,
        key: HitKey,
        ev: Ev,
        e: Pointer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(ev, Ev::Wheel(..) | Ev::Pan) {
            return;
        }
        let map = self.plot;
        if key.kind == "puck" {
            match ev {
                Ev::Down => self.grab = map.at(self.puck.0, self.puck.1),
                Ev::Drag => {
                    let k = if e.mods.shift { 0.25 } else { 1.0 };
                    self.grab = (self.grab.0 + e.delta.0 * k, self.grab.1 + e.delta.1 * k);
                    self.move_puck(map.input(self.grab));
                }
                _ => {}
            }
            if !self.shell.clock.playing {
                self.pose(0.0);
                self.stage.update(cx, |_, cx| cx.notify());
                self.list.update(cx, |_, cx| cx.notify());
            }
            return;
        }
        cx.notify();
        if let Some(id) = self.sample_id(key) {
            match ev {
                Ev::Down => {
                    self.model.select_sample(&id);
                    let s = self
                        .model
                        .selected_sample()
                        .map(|s| (s.x, s.y.unwrap_or(0.0)));
                    self.grab = s.map_or(e.at, |(x, y)| map.at(x, y));
                }
                Ev::Drag => {
                    let at = (
                        self.grab.0 + e.at.0 - e.start.0,
                        self.grab.1 + e.at.1 - e.start.1,
                    );
                    let (x, y) = map.input(at);
                    edit(self, window, cx, |m| {
                        m.move_sample(&id, x, y);
                        Ok(())
                    });
                }
                Ev::Double => self.open_clip(window, cx),
                _ => {}
            }
        } else {
            match ev {
                Ev::Click => self.model.clear_selection(),
                Ev::Double => self.move_puck(map.input(e.at)),
                _ => {}
            }
        }
        if matches!(ev, Ev::Drop | Ev::Click) {
            self.model.end_gesture();
            self.pose(0.0);
        }
    }

    fn map_menu(
        &mut self,
        key: HitKey,
        e: Pointer,
        mut menu: PopupMenu,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> PopupMenu {
        let me = cx.entity().downgrade();
        if let Some(id) = self.sample_id(key) {
            self.model.select_sample(&id);
            cx.notify();
            return menu
                .item(entry(
                    &me,
                    t!("SkeletalEditor.BlendSpace.MoveThePuckHere").to_string(),
                    |e, _, _| {
                        let s = e.model.selected_sample().map(|s| (s.x, s.y.unwrap_or(0.0)));
                        if let Some(at) = s {
                            e.move_puck(at);
                        }
                    },
                ))
                .item(entry(
                    &me,
                    t!("SkeletalEditor.BlendSpace.OpenTheSequence").to_string(),
                    |e, w, cx| e.open_clip(w, cx),
                ))
                .item(entry(
                    &me,
                    t!("SkeletalEditor.BlendSpace.Delete").to_string(),
                    |e, w, cx| e.delete(w, cx),
                ));
        }
        let (x, y) = self.plot.input(e.at);
        for (id, name) in assets::sequences(self) {
            let me = me.clone();
            menu = menu.item(
                ui::menu::PopupMenuItem::new(
                    t!("SkeletalEditor.BlendSpace.AddNameHere", name = name).to_string(),
                )
                .on_click(move |_, window, cx| {
                    let _ = me.update(cx, |e, cx| e.add(&id, (x, y), window, cx));
                }),
            );
        }
        menu
    }

    fn add(&mut self, clip: &str, at: (f32, f32), window: &mut Window, cx: &mut Context<Self>) {
        let clip = AssetRef::<AnimationSequenceAssetKind>::parse(clip);
        edit(self, window, cx, |m| {
            m.add_sample(at.0, at.1, clip);
            Ok(())
        });
    }

    fn on_drop(
        &mut self,
        asset: &AssetDrag,
        at: Pt,
        done: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (m, reach) = (self.plot, 30.0);
        let over = at.0 > m.x - reach
            && at.1 > m.y - reach
            && at.0 < m.x + m.w + reach
            && at.1 < m.y + m.h + reach;
        let takes = over && asset.kind == AnimationSequenceAssetKind::KIND;
        self.dropping = takes.then_some(at);
        if takes && done {
            self.dropping = None;
            self.add(&asset.id, m.input(at), window, cx);
        }
    }

    fn open_clip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let clip = self
            .model
            .selected_sample()
            .and_then(|s| s.sequence.clone());
        let path = clip.and_then(|c| {
            ProjectRefIndex::new(&self.shell.root)
                .locate_path(AnimationSequenceAssetKind::KIND, c.as_str())
        });
        if let Some(path) = path {
            open_asset(path, window, cx);
        }
    }

    // ---- panels ---------------------------------------------------------

    /// The samples with the share each has of the result.
    fn samples(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let weights = self.weights();
        let theme = cx.theme().clone();
        let picked = self.model.selected_sample().map(|s| s.id.clone());
        #[expect(clippy::needless_collect, reason = "a row needs `self` mutably")]
        let samples: Vec<_> = self
            .model
            .asset()
            .samples
            .iter()
            .map(|s| (s.id.clone(), s.sequence.clone(), s.x, s.y))
            .collect();
        let rows: Vec<AnyElement> = samples
            .into_iter()
            .enumerate()
            .map(|(i, (id, clip, x, y))| {
                let name = self.name(clip.as_ref().map(|c| c.as_str()));
                let share = weights.get(&id).copied().unwrap_or(0.0);
                let on = picked.as_ref() == Some(&id);
                let place = match y {
                    Some(y) => format!("{x:.0}, {y:.0}"),
                    None => format!("{x:.2}"),
                };
                h_flex()
                    .id(("sample", i))
                    .w_full()
                    .h(px(42.0))
                    .px_2()
                    .gap_2()
                    .items_center()
                    .rounded(theme.radius)
                    .cursor_pointer()
                    .bg(if on {
                        theme.list_active
                    } else {
                        theme.transparent
                    })
                    .hover(|s| s.bg(theme.secondary))
                    .on_click(cx.listener(move |e, click: &ClickEvent, _, cx| {
                        e.model.select_sample(&id);
                        if click.click_count() > 1 {
                            e.move_puck((x, y.unwrap_or(0.0)));
                        }
                        cx.notify();
                    }))
                    .child(
                        Icon::new(IconName::Movie)
                            .size(tokens::ICON_BUTTON)
                            .text_color(theme.muted_foreground),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1p5()
                            .child(
                                h_flex()
                                    .text_xs()
                                    .gap_1()
                                    .child(div().flex_1().min_w_0().truncate().child(name))
                                    .child(div().text_color(theme.muted_foreground).child(place)),
                            )
                            .child(
                                div()
                                    .h(px(3.0))
                                    .w_full()
                                    .rounded_full()
                                    .bg(theme.secondary)
                                    .child(
                                        div()
                                            .h_full()
                                            .rounded_full()
                                            .bg(theme.blue)
                                            .w(relative(share)),
                                    ),
                            ),
                    )
                    .into_any_element()
            })
            .collect();
        v_flex()
            .id("blend-samples")
            .size_full()
            .overflow_y_scroll()
            .p_1()
            .gap_0p5()
            .children(rows)
            .into_any_element()
    }

    fn sample_properties(
        &mut self,
        ui: &Ui<Self>,
        cx: &mut Context<Self>,
    ) -> Option<Vec<AnyElement>> {
        let s = self.model.selected_sample()?.clone();
        let current = s.sequence.as_ref().map(|c| c.as_str().to_string());
        let name = self.name(current.as_deref());
        let a = self.model.asset();
        let kind = AnimationSequenceAssetKind::KIND;
        let skeleton = Studio::skeleton(self);
        let status = self
            .shell
            .status_of(kind, current.as_deref(), skeleton.as_deref());
        let id = s.id.clone();
        let clip = ui.reference(
            "sample-clip",
            kind,
            skeleton,
            current,
            &status,
            move |e, clip, w, cx| {
                edit(e, w, cx, |m| {
                    m.set_sample_sequence(&id, clip.as_deref().and_then(AssetRef::parse));
                    Ok(())
                });
            },
            cx,
        );
        let mut rows = vec![ui.row(&t!("SkeletalEditor.BlendSpace.Sequence"), vec![clip], cx)];
        let id = s.id.clone();
        let x = ui.slider(
            "sample-x",
            s.x,
            Num::range(a.x_axis.min, a.x_axis.max),
            move |e, v, w, cx| {
                edit(e, w, cx, |m| m.set_sample_position(&id, Some(v), None));
            },
            cx,
        );
        rows.push(ui.row(&a.x_axis.name, vec![x], cx));
        if let (Some(axis), Some(y)) = (&a.y_axis, s.y) {
            let id = s.id.clone();
            let y = ui.slider(
                "sample-y",
                y,
                Num::range(axis.min, axis.max),
                move |e, v, w, cx| {
                    edit(e, w, cx, |m| m.set_sample_position(&id, None, Some(v)));
                },
                cx,
            );
            rows.push(ui.row(&axis.name, vec![y], cx));
        }
        let id = s.id.clone();
        let speed = ui.slider(
            "sample-rate",
            s.play_rate,
            Num::range(0.25, 2.0).step(0.01).unit("\u{d7}"),
            move |e, v, w, cx| {
                edit(e, w, cx, |m| m.set_sample_rate(&id, v));
            },
            cx,
        );
        let id = s.id.clone();
        let phase = ui.slider(
            "sample-phase",
            s.phase_offset,
            Num::range(0.0, 0.99).step(0.01),
            move |e, v, w, cx| {
                edit(e, w, cx, |m| m.set_sample_phase(&id, v));
            },
            cx,
        );
        let (id, now) = (s.id.clone(), s.looping);
        const LOOPS: [(&str, SampleLoop); 3] = [
            (
                "SkeletalEditor.BlendSpace.AsThePlayerSays",
                SampleLoop::Inherit,
            ),
            ("SkeletalEditor.BlendSpace.Always", SampleLoop::Loop),
            ("SkeletalEditor.BlendSpace.PlayOnce", SampleLoop::Once),
        ];
        let label = LOOPS
            .iter()
            .find(|l| l.1 == now)
            .map_or_else(String::new, |l| t!(l.0).to_string());
        let looping = ui.choice(
            "sample-loop",
            label,
            move |_, _| {
                LOOPS
                    .iter()
                    .map(|&(label, value)| {
                        let id = id.clone();
                        Item::new(t!(label).to_string(), move |e: &mut Self, w, cx| {
                            edit(e, w, cx, |m| {
                                m.set_sample_loop(&id, value);
                                Ok(())
                            });
                        })
                        .checked(value == now)
                    })
                    .collect()
            },
            cx,
        );
        rows.push(ui.row(&t!("SkeletalEditor.BlendSpace.Speed"), vec![speed], cx));
        rows.push(ui.row(
            &t!("SkeletalEditor.BlendSpace.PhaseOffset"),
            vec![phase],
            cx,
        ));
        rows.push(ui.row(&t!("SkeletalEditor.BlendSpace.Loop"), vec![looping], cx));
        if a.sync.mode == SyncMode::Markers {
            let id = s.id.clone();
            let group = s.sync_group.clone().unwrap_or_default();
            let group = ui.text(
                "sample-group",
                &group,
                &t!("SkeletalEditor.BlendSpace.None"),
                move |e, v, w, cx| {
                    edit(e, w, cx, |m| {
                        m.set_sample_sync_group(&id, Some(v));
                        Ok(())
                    });
                },
                cx,
            );
            rows.push(ui.row(&t!("SkeletalEditor.BlendSpace.SyncGroup"), vec![group], cx));
        }
        let open = Button::new("sample-open")
            .icon(IconName::OpenInWindow)
            .ghost()
            .xsmall()
            .tooltip(t!("SkeletalEditor.BlendSpace.OpenTheSequence").to_string())
            .on_click(cx.listener(|e, _, w, cx| e.open_clip(w, cx)))
            .into_any_element();
        Some(vec![
            ui.heading(
                IconName::Movie,
                name,
                t!("SkeletalEditor.BlendSpace.Sample").to_string(),
                vec![open, ui.trash(cx)],
                cx,
            ),
            ui.section(
                t!("SkeletalEditor.BlendSpace.Sample").to_string(),
                None,
                rows,
                cx,
            ),
        ])
    }

    fn axis_properties(
        &self,
        vertical: bool,
        ui: &Ui<Self>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let a = self.model.asset();
        let axis = if vertical {
            a.y_axis.as_ref()?
        } else {
            &a.x_axis
        };
        let (side, key) = if vertical {
            (t!("SkeletalEditor.BlendSpace.Vertical").to_string(), "y")
        } else {
            (t!("SkeletalEditor.BlendSpace.Horizontal").to_string(), "x")
        };
        let key = |field: &str| format!("axis-{key}-{field}");
        let name = ui.text(
            &key("name"),
            &axis.name,
            &t!("SkeletalEditor.BlendSpace.Name"),
            move |e, v, w, cx| {
                edit(e, w, cx, |m| m.set_axis(vertical, |a| a.name = v));
            },
            cx,
        );
        let step = NUM.step((axis.span() / 200.0).max(0.01));
        let low = ui.number(
            &key("min"),
            axis.min,
            step,
            move |e, v, w, cx| {
                edit(e, w, cx, |m| m.set_axis(vertical, |a| a.min = v));
            },
            cx,
        );
        let high = ui.number(
            &key("max"),
            axis.max,
            step,
            move |e, v, w, cx| {
                edit(e, w, cx, |m| m.set_axis(vertical, |a| a.max = v));
            },
            cx,
        );
        let grid = Num::range(1.0, 32.0).step(0.1);
        let grid = ui.number(
            &key("grid"),
            axis.grid_divisions as f32,
            grid,
            move |e, v, w, cx| {
                edit(e, w, cx, |m| {
                    m.set_axis(vertical, |a| a.grid_divisions = v.round() as u32)
                });
            },
            cx,
        );
        let wraps = axis.edge == EdgePolicy::Wrap;
        let label = if wraps {
            t!("SkeletalEditor.BlendSpace.WrapAround").to_string()
        } else {
            t!("SkeletalEditor.BlendSpace.StopAtTheEdge").to_string()
        };
        let edge = ui.choice(
            &key("edge"),
            label,
            move |_, _| {
                [
                    ("SkeletalEditor.BlendSpace.StopAtTheEdge", EdgePolicy::Clamp),
                    ("SkeletalEditor.BlendSpace.WrapAround", EdgePolicy::Wrap),
                ]
                .into_iter()
                .map(|(label, edge)| {
                    Item::new(t!(label).to_string(), move |e: &mut Self, w, cx| {
                        edit(e, w, cx, |m| m.set_axis(vertical, |a| a.edge = edge));
                    })
                    .checked(wraps == (edge == EdgePolicy::Wrap))
                })
                .collect()
            },
            cx,
        );
        let ease = Num::range(0.0, 1.0).step(0.005).unit("s");
        let ease = ui.slider(
            &key("ease"),
            axis.smoothing_time,
            ease,
            move |e, v, w, cx| {
                edit(e, w, cx, |m| m.set_axis(vertical, |a| a.smoothing_time = v));
            },
            cx,
        );
        Some(ui.section(
            format!("{side}: {}", axis.name),
            None,
            vec![
                ui.row(&t!("SkeletalEditor.BlendSpace.Name"), vec![name], cx),
                ui.row(&t!("SkeletalEditor.BlendSpace.Range"), vec![low, high], cx),
                ui.row(&t!("SkeletalEditor.BlendSpace.Grid"), vec![grid], cx),
                ui.row(
                    &t!("SkeletalEditor.BlendSpace.OutsideRange"),
                    vec![edge],
                    cx,
                ),
                ui.row(&t!("SkeletalEditor.BlendSpace.Smoothing"), vec![ease], cx),
            ],
            cx,
        ))
    }

    fn space_properties(&mut self, ui: &Ui<Self>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        #[expect(clippy::needless_collect, reason = "a row needs `self` mutably")]
        let clips: Vec<(String, Option<String>, f32)> = self
            .model
            .asset()
            .samples
            .iter()
            .map(|s| {
                (
                    s.id.clone(),
                    s.sequence.as_ref().map(|c| c.as_str().to_string()),
                    s.x,
                )
            })
            .collect();
        let leaders: Vec<(String, String)> = clips
            .into_iter()
            .map(|(id, clip, x)| (id, format!("{} at {x:.0}", self.name(clip.as_deref()))))
            .collect();
        let a = self.model.asset();
        let name = ui.text(
            "blend-name",
            &a.name,
            &t!("SkeletalEditor.BlendSpace.Name"),
            |e, v, w, cx| {
                edit(e, w, cx, |m| {
                    m.rename(&v);
                    Ok(())
                });
            },
            cx,
        );
        let skeleton = Studio::skeleton(self);
        let status = self
            .shell
            .status_of(SkeletonAssetKind::KIND, skeleton.as_deref(), None);
        let skeleton = ui.reference(
            "blend-skeleton",
            SkeletonAssetKind::KIND,
            None,
            skeleton,
            &status,
            |e, id, w, cx| {
                edit(e, w, cx, |m| {
                    m.doc
                        .apply(&t!("SkeletalEditor.BlendSpace.SetSkeleton"), |a| {
                            a.skeleton = id.as_deref().and_then(AssetRef::parse);
                        });
                    Ok(())
                });
            },
            cx,
        );
        let mode = a.sync.mode;
        const MODES: [(&str, SyncMode); 3] = [
            ("SkeletalEditor.BlendSpace.DoNotMatch", SyncMode::None),
            ("SkeletalEditor.BlendSpace.CyclePosition", SyncMode::Phase),
            ("SkeletalEditor.BlendSpace.SyncGroups", SyncMode::Markers),
        ];
        let label = MODES
            .iter()
            .find(|m| m.1 == mode)
            .map_or_else(String::new, |m| t!(m.0).to_string());
        let sync = ui.choice(
            "blend-sync",
            label,
            move |_, _| {
                MODES
                    .iter()
                    .map(|&(label, value)| {
                        Item::new(t!(label).to_string(), move |e: &mut Self, w, cx| {
                            edit(e, w, cx, |m| {
                                m.set_sync_mode(value);
                                Ok(())
                            });
                        })
                        .checked(value == mode)
                    })
                    .collect()
            },
            cx,
        );
        let mut step = vec![ui.row(&t!("SkeletalEditor.BlendSpace.MatchBy"), vec![sync], cx)];
        if mode != SyncMode::None {
            let now = a.sync.leader.clone();
            let label = leaders.iter().find(|l| Some(&l.0) == now.as_ref());
            let label = label.map_or(
                t!("SkeletalEditor.BlendSpace.SharedByWeight").to_string(),
                |l| l.1.clone(),
            );
            let leader = ui.choice(
                "blend-leader",
                label,
                move |_, _| {
                    [(
                        None,
                        t!("SkeletalEditor.BlendSpace.SharedByWeight").to_string(),
                    )]
                    .into_iter()
                    .chain(leaders.iter().map(|l| (Some(l.0.clone()), l.1.clone())))
                    .map(|(id, label)| {
                        let on = id == now;
                        Item::new(label, move |e: &mut Self, w, cx| {
                            edit(e, w, cx, |m| m.set_sync_leader(id.clone()));
                        })
                        .checked(on)
                    })
                    .collect()
                },
                cx,
            );
            step.push(ui.row(
                &t!("SkeletalEditor.BlendSpace.CycleLength"),
                vec![leader],
                cx,
            ));
        }
        step.push(ui.note(
            match mode {
                SyncMode::None => t!("SkeletalEditor.BlendSpace.EachClipRunsOnItsOwn").to_string(),
                SyncMode::Phase => {
                    t!("SkeletalEditor.BlendSpace.AllClipsShareOneCycleSo").to_string()
                }
                SyncMode::Markers => {
                    t!("SkeletalEditor.BlendSpace.ClipsWithASyncGroupShare").to_string()
                }
            },
            cx,
        ));
        let title = a.name.clone();
        let mut out = vec![
            ui.heading(
                IconName::Group,
                title,
                t!("SkeletalEditor.BlendSpace.BlendSpace").to_string(),
                Vec::new(),
                cx,
            ),
            ui.section(
                t!("SkeletalEditor.BlendSpace.BlendSpace").to_string(),
                None,
                vec![
                    ui.row(&t!("SkeletalEditor.BlendSpace.Name"), vec![name], cx),
                    ui.row(
                        &t!("SkeletalEditor.BlendSpace.Skeleton"),
                        vec![skeleton],
                        cx,
                    ),
                ],
                cx,
            ),
        ];
        out.extend(self.axis_properties(false, ui, cx));
        out.extend(self.axis_properties(true, ui, cx));
        out.push(ui.section(
            t!("SkeletalEditor.BlendSpace.KeepClipsInStep").to_string(),
            None,
            step,
            cx,
        ));
        out.push(used_by(self, ui, cx));
        out
    }

    fn map_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let two = self.model.asset().is_2d();
        fn set(
            e: &mut BlendSpaceEditor,
            two: bool,
            w: &mut Window,
            cx: &mut Context<BlendSpaceEditor>,
        ) {
            edit(e, w, cx, |m| {
                m.set_two_dimensional(two);
                Ok(())
            });
            let y = e.model.asset().y_axis.as_ref();
            e.puck.1 = y.map_or(0.0, |y| (y.min + y.max) * 0.5);
        }
        h_flex()
            .w_full()
            .h(px(36.0))
            .flex_shrink_0()
            .px_2()
            .gap_1()
            .items_center()
            .border_t_1()
            .border_color(theme.border)
            .child(choices(
                "blend-dimensions",
                vec![
                    Choice {
                        icon: None,
                        label: "1D".to_string(),
                        tip: t!("SkeletalEditor.BlendSpace.OneAxis").to_string(),
                        on: !two,
                        run: |e: &mut Self, w, cx| set(e, false, w, cx),
                    },
                    Choice {
                        icon: None,
                        label: "2D".to_string(),
                        tip: t!("SkeletalEditor.BlendSpace.TwoAxes").to_string(),
                        on: two,
                        run: |e, w, cx| set(e, true, w, cx),
                    },
                ],
                cx,
            ))
            .child(
                tool(
                    "blend-snap",
                    IconName::Magnet,
                    t!("SkeletalEditor.BlendSpace.SnapSamplesToTheGrid").to_string(),
                    cx,
                    |e, _, _| e.model.snap_to_grid ^= true,
                )
                .selected(self.model.snap_to_grid),
            )
            .child(div().flex_1())
            .child(
                tool(
                    "blend-drive",
                    IconName::Running,
                    t!("SkeletalEditor.BlendSpace.SweepThePuckAroundTheMap").to_string(),
                    cx,
                    |e, _, _| {
                        e.drive = if e.drive.is_some() { None } else { Some(0.0) };
                        e.shell.clock.playing |= e.drive.is_some();
                    },
                )
                .label(t!("SkeletalEditor.BlendSpace.AutoDrive").to_string())
                .selected(self.drive.is_some()),
            )
            .into_any_element()
    }
}

impl Studio for BlendSpaceEditor {
    type Model = BlendSpaceModel;
    const KIND: Kind = Kind {
        title: "SkeletalEditor.BlendSpace.BlendSpace2",
        icon: IconName::Group,
        left: "SkeletalEditor.BlendSpace.Samples",
        center: "SkeletalEditor.BlendSpace.Map",
        bottom: None,
        assets: true,
    };

    fn model(&self) -> &BlendSpaceModel {
        &self.model
    }
    fn model_mut(&mut self) -> &mut BlendSpaceModel {
        &mut self.model
    }
    fn shell(&self) -> &Shell<Self> {
        &self.shell
    }
    fn shell_mut(&mut self) -> &mut Shell<Self> {
        &mut self.shell
    }

    fn left(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let me = cx.entity().downgrade();
        v_flex()
            .size_full()
            .child(div().flex_1().min_h_0().child(self.list.clone()))
            .child(
                div().p_2().child(
                    Button::new("sample-add")
                        .icon(IconName::Plus)
                        .label(t!("SkeletalEditor.BlendSpace.AddSample").to_string())
                        .outline()
                        .small()
                        .on_click(move |click, window, cx| {
                            let at = click.position();
                            let _ = me.update(cx, |e, cx| {
                                let clips = assets::sequences(e);
                                let items = clips
                                    .into_iter()
                                    .map(|(id, name)| {
                                        Item::new(name, move |e: &mut Self, w, cx| {
                                            let at = e.model.input;
                                            e.add(&id, at, w, cx);
                                        })
                                        .icon(IconName::Movie)
                                    })
                                    .collect();
                                fields::open(e, at, px(220.0), items, window, cx);
                            });
                        }),
                ),
            )
            .into_any_element()
    }

    fn center(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let border = cx.theme().border;
        h_flex()
            .size_full()
            .items_stretch()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().flex_1().min_h_0().child(self.stage.clone()))
                    .child(play_bar(self, Vec::new(), cx)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .border_l_1()
                    .border_color(border)
                    .child(div().flex_1().min_h_0().child(self.map.clone()))
                    .child(self.map_bar(cx)),
            )
            .into_any_element()
    }

    fn right(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let ui = Ui::new(self, cx);
        let rows = match self.sample_properties(&ui, cx) {
            Some(rows) => rows,
            None => self.space_properties(&ui, cx),
        };
        v_flex()
            .id("blend-properties")
            .size_full()
            .overflow_y_scroll()
            .children(rows)
            .into_any_element()
    }

    fn time_text(&self) -> String {
        let a = self.model.asset();
        let print = |v: f32, span: f32| match span > 20.0 {
            true => format!("{v:.0}"),
            false => format!("{v:.2}"),
        };
        let (x, y) = self.model.input;
        let mut out = format!("{} {}", a.x_axis.name, print(x, a.x_axis.span()));
        if let Some(axis) = &a.y_axis {
            out += &format!("   {} {}", axis.name, print(y, axis.span()));
        }
        out
    }

    fn run(&mut self, dt: f32) -> f32 {
        let clock = &self.shell.clock;
        if clock.playing {
            dt * clock.rate
        } else {
            0.0
        }
    }

    fn moving(&self) -> bool {
        self.stale() && self.rig.rig.is_some()
    }

    fn tick(&mut self, dt: f32, _: &mut Window, _: &mut Context<Self>) {
        let a = self.model.asset();
        let (x, y) = (&a.x_axis, a.y_axis.as_ref());
        if let Some(t) = &mut self.drive {
            *t += dt * 0.5;
            let t = *t;
            let along = |a: &skeletal_assets::blend_space::BlendAxis, k: f32| a.min + a.span() * k;
            self.puck = (
                along(x, 0.5 + 0.42 * t.sin()),
                y.map_or(0.0, |y| along(y, 0.42 - 0.34 * (t * 1.7).cos())),
            );
        }
        let at = self.model.input;
        let next = (
            smooth(at.0, self.puck.0, dt, x.smoothing_time),
            smooth(at.1, self.puck.1, dt, y.map_or(0.0, |y| y.smoothing_time)),
        );
        if dt > 0.0 {
            self.model.set_input(next.0, next.1);
        }
        self.pose(dt);
    }

    fn menu(&self, menu: PopupMenu, me: WeakEntity<Self>) -> PopupMenu {
        menu.item(entry(
            &me,
            t!("SkeletalEditor.BlendSpace.DeleteSample").to_string(),
            |e, w, cx| e.delete(w, cx),
        ))
        .separator()
        .item(entry(
            &me,
            t!("SkeletalEditor.BlendSpace.AxesAndSync").to_string(),
            |e, _, _| e.model.clear_selection(),
        ))
    }

    fn hints(&self) -> Vec<(&'static str, &'static str)> {
        vec![
            (
                "SkeletalEditor.BlendSpace.DragPuck",
                "SkeletalEditor.BlendSpace.Preview",
            ),
            (
                "SkeletalEditor.BlendSpace.DragFromAssets",
                "SkeletalEditor.BlendSpace.AddASample",
            ),
            (
                "SkeletalEditor.BlendSpace.RightClick",
                "SkeletalEditor.BlendSpace.AddHere",
            ),
            (
                "SkeletalEditor.BlendSpace.ShiftDragPuck",
                "SkeletalEditor.BlendSpace.Slow",
            ),
            (
                "SkeletalEditor.BlendSpace.Del",
                "SkeletalEditor.BlendSpace.Delete2",
            ),
        ]
    }

    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let AnimSelection::BlendSample { id } = self.model.selection.clone() else {
            return;
        };
        edit(self, window, cx, |m| {
            m.delete_sample(&id);
            Ok(())
        });
    }

    fn select_location(&mut self, at: &str, _: &mut Window, _: &mut Context<Self>) {
        self.model.select_sample(at);
    }

    fn after_change(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.follow_rig(cx);
        let a = self.model.asset();
        let keep =
            |v: f32, a: &skeletal_assets::blend_space::BlendAxis| v.clamp(a.min, a.max.max(a.min));
        let inside = |p: (f32, f32)| {
            (
                keep(p.0, &a.x_axis),
                a.y_axis.as_ref().map_or(0.0, |y| keep(p.1, y)),
            )
        };
        let (puck, input) = (inside(self.puck), inside(self.model.input));
        self.puck = puck;
        self.model.set_input(input.0, input.1);
        self.pose(0.0);
    }

    fn assets_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.built = None;
        self.after_change(window, cx);
    }

    fn skeleton(&self) -> Option<String> {
        self.model
            .asset()
            .skeleton
            .as_ref()
            .map(|s| s.as_str().to_string())
    }
}
