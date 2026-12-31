//! Sequence: pose in the viewport, time it in the dope sheet, shape it as curves.

use rust_i18n::t;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use editor_task_queue::{TaskDescription, TaskDuration};
use gpui::*;
use plugin_editor_api::PluginError;
use plugin_editor_api::UndoService;
use pulsar_reflection::{AssetKind, SkeletalMeshAssetKind, SkeletonAssetKind};
use skeletal_assets::curves::{CurveInterpolation, CurveValue};
use skeletal_assets::notifies::AnimationNotify;
use skeletal_assets::notify_schema::{AnimationNotifyState, NotifyPayloadSchema};
use skeletal_assets::runtime::clip::curves_at;
use skeletal_assets::runtime::pose::Curves;
use ui::button::{Button, ButtonVariants};
use ui::menu::PopupMenu;
use ui::{h_flex, v_flex, ActiveTheme, IconName, Selectable, Sizable};
use ui_common::in_task::InTask as _;

use super::events::{self, Events};
use crate::anim_editors::notify_edit::NotifyView;
use crate::anim_editors::selection::AnimSelection;
use crate::anim_editors::sequence_model::{channel, set_channel, KeyId, SequenceModel, CHANNELS};
use crate::anim_editors::store::FsStore;
use crate::core::migrate;
use crate::core::{
    evaluate_world_transforms, AnimationClip, KeyInterpolation, Mat4, SkeletalMeshId, SkeletonId,
    Transform, Vec3,
};
use crate::studio::bones::{self, TreeSpec};
use crate::studio::clock::{choices, tool, transport, Choice};
use crate::studio::fields::{self, Item, Num, Ui, NUM};
use crate::studio::rig::{self, RigSlot};
use crate::studio::shell::{edit, entry, used_by, Kind, Shell, Studio, Unloaded};
use crate::studio::stage::{rotate_in_world, Actor, Scene, Stage, StageEv, StageSpec, Tool, World};
use crate::studio::surface::{
    alpha, hex, mix, Align, Canvas2d, CanvasSpec, Ev, HitKey, Painter, Pointer, Pt, Rgba4,
};
use ui::timeline::{LaneEv, Lanes, Row, RULER};

const BONES: u32 = 3;
const GRAPH: u32 = 4;
const CHANNEL: u32 = 10;
const CURVE: u32 = 100;
const TRACK: u32 = 1000;

const CYAN: u32 = 0x06b6d4;
const CHANNEL_COLORS: [u32; 9] = [
    0x8f3337, 0x256d41, 0x345f96, 0xe2464c, 0x33c26a, 0x5794ea, 0xf0a5a8, 0x9fe0b8, 0xaccaf4,
];

/// The curve view's vertical scale.
#[derive(Clone, Copy, Default)]
struct Plot {
    y: f32,
    h: f32,
    lo: f32,
    hi: f32,
}

impl Plot {
    fn at(&self, v: f32) -> f32 {
        self.y + self.h - (v - self.lo) / (self.hi - self.lo).max(1e-6) * self.h
    }
    fn value(&self, y: f32) -> f32 {
        self.lo + (self.y + self.h - y) / self.h.max(1.0) * (self.hi - self.lo)
    }
}

/// What the pointer holds on the time surface.
#[derive(Default)]
enum Held {
    #[default]
    None,
    Key {
        id: KeyId,
        time: f32,
        value: f32,
    },
    CurveKey {
        curve: String,
        key: String,
    },
}

pub struct SequenceEditor {
    model: SequenceModel,
    shell: Shell<Self>,
    rig: RigSlot,
    stage: Entity<Stage<Self>>,
    time: Entity<Canvas2d<Self>>,
    lanes: Lanes,
    shut: HashSet<String>,
    bones_open: bool,
    only_selected: bool,
    curves: bool,
    shown: [bool; 9],
    onion: bool,
    trail: bool,
    in_place: bool,
    /// The clip held on the spot, for the generation it was made from.
    still: Option<(u64, AnimationClip)>,
    world: World,
    /// What the clip's curves are at the time shown.
    curves_now: Curves,
    /// The bone's transform and its parent's place when a ring was grabbed.
    turning: Option<(Transform, Option<Mat4>)>,
    /// Frames shown on the row for all bones.
    frames: Vec<i32>,
    /// Bones in the order of their rows.
    tracks: Vec<usize>,
    /// Top and height of each row on screen.
    places: Vec<(u32, f32, f32)>,
    plot: Plot,
    held: Held,
    grab: f32,
    unloaded: Option<Unloaded>,
    load: Option<Task<()>>,
}

studio_panel!(SequenceEditor, "animation-sequence-editor");
edits_asset!(SequenceEditor);

impl SequenceEditor {
    pub fn open(
        path: PathBuf,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Entity<Self>, PluginError> {
        let model = SequenceModel::open(Arc::new(FsStore), &path)
            .map_err(|message| PluginError::Other { message })?;
        let editor = Self::build(path, model, true, cx)?;
        let shown_in = window.window_handle();
        editor.update(cx, |this, _| this.shell.window = Some(shown_in));
        Ok(editor)
    }

    /// The editor for an old `.skelanim` folder: it is converted off the UI
    /// thread, then the sequence made from it is opened in this tab.
    pub fn open_legacy(
        folder: PathBuf,
        undo: Option<UndoService>,
        cx: &mut App,
    ) -> Result<Entity<Self>, PluginError> {
        let model = SequenceModel::placeholder(&folder)
            .map_err(|message| PluginError::Other { message })?;
        let editor = Self::build(folder.clone(), model, false, cx)?;
        editor.update(cx, |this, cx| {
            this.unloaded = Some(Unloaded::Reading(
                "SkeletalEditor.Sequence.ConvertingTheOldAnimationFolder",
            ));
            this.load = Some(cx.in_task(
                TaskDescription::new(
                    t!("SkeletalEditor.Sequence.ConvertSkelanimFolder").to_string(),
                    "animation",
                    TaskDuration::Short,
                ),
                move |ctx| {
                    ctx.set_phase(t!("SkeletalEditor.Sequence.Converting").to_string());
                    let made = migrate::migrate_folder(&folder).map_err(|e| e.to_string())?;
                    SequenceModel::open(Arc::new(FsStore), &made.sequence_path)
                },
                move |this: &mut Self, read, cx| {
                    match read {
                        Ok(model) => {
                            this.model = model;
                            this.unloaded = None;
                            if let Some(undo) = &undo {
                                this.adopt_undo(undo);
                            }
                            this.follow_rig(cx);
                        }
                        Err(error) => this.unloaded = Some(Unloaded::Failed(error)),
                    }
                    cx.notify();
                },
            ));
        });
        Ok(editor)
    }

    fn build(
        path: PathBuf,
        model: SequenceModel,
        read: bool,
        cx: &mut App,
    ) -> Result<Entity<Self>, PluginError> {
        Ok(cx.new(|cx| {
            let me = cx.entity();
            let stage = Stage::new(
                &me,
                StageSpec {
                    scene: Self::scene,
                    event: Self::on_stage,
                    tools: Self::stage_tools,
                },
                cx,
            );
            let time = Canvas2d::new(
                &me,
                CanvasSpec {
                    id: "sequence-time",
                    base: Self::paint_time,
                    over: |e: &mut Self, p| e.lanes.over(p, e.shell.clock.t),
                    event: Self::on_time,
                    menu: None,
                    drop: None,
                },
                cx,
            );
            let mut shell = Shell::new(&path, cx);
            plugin_editor_api::track_asset(cx);
            shell.live(&stage);
            shell.live(&time);
            let mut lanes = Lanes::new(|| t!("SkeletalEditor.Sequence.Frames").to_string(), 200.0);
            lanes.boxes = true;
            let mut this = Self {
                model,
                shell,
                rig: RigSlot::default(),
                stage,
                time,
                lanes,
                shut: HashSet::new(),
                bones_open: true,
                only_selected: false,
                curves: false,
                shown: [false, false, false, true, true, true, false, false, false],
                onion: false,
                trail: true,
                in_place: false,
                still: None,
                world: World::new(),
                curves_now: Curves::new(),
                turning: None,
                frames: Vec::new(),
                tracks: Vec::new(),
                places: Vec::new(),
                plot: Plot::default(),
                held: Held::None,
                grab: 0.0,
                unloaded: None,
                load: None,
            };
            // A converting folder's clip is followed once it is made.
            if read {
                this.follow_rig(cx);
            }
            this
        }))
    }

    fn follow_rig(&mut self, cx: &mut Context<Self>) {
        let a = self.model.asset();
        let skeleton = a.skeleton.as_ref().map(|s| s.as_str().to_string());
        let mesh = a.preview_mesh.as_ref().map(|m| m.as_str().to_string());
        rig::follow(
            self,
            |e| &mut e.rig,
            skeleton,
            mesh,
            |e, cx| {
                e.model.skeleton = e
                    .rig
                    .rig
                    .as_ref()
                    .map(|r| r.skeleton.clone())
                    .unwrap_or_default();
                e.pose();
                if e.rig.fresh {
                    e.stage.update(cx, |s, _| s.refit());
                }
            },
            cx,
        );
    }

    /// The clip as shown: held on the spot when asked to.
    fn shown_clip(&self) -> &AnimationClip {
        match &self.still {
            Some((_, clip)) if self.in_place => clip,
            _ => self.model.clip(),
        }
    }

    fn pose(&mut self) {
        let generation = self.model.doc.generation();
        if self.in_place && self.still.as_ref().map(|s| s.0) != Some(generation) {
            self.still = Some((generation, on_the_spot(&self.model)));
        }
        self.world = match &self.rig.rig {
            Some(rig) => {
                evaluate_world_transforms(&rig.skeleton, self.shown_clip(), self.shell.clock.t)
            }
            None => World::new(),
        };
        let curves = &self.model.asset().features.curves;
        self.curves_now = curves_at(curves, self.shell.clock.t);
    }

    fn seek(&mut self, t: f32) {
        self.shell.clock.playing = false;
        self.shell.clock.seek(t, self.model.length());
    }

    fn add_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let t = self.shell.clock.t;
        edit(self, window, cx, |m| match m.bone().map(str::to_string) {
            Some(bone) => m.add_key(&bone, t),
            None => Err(t!("SkeletalEditor.Sequence.SelectABoneToKey").to_string()),
        });
    }

    // ---- viewport -------------------------------------------------------

    fn scene(&self) -> Scene<'_> {
        let mut scene = Scene {
            message: self.rig.message(),
            onion: self.onion,
            trail: self.trail,
            ..Scene::default()
        };
        let Some(rig) = &self.rig.rig else {
            return scene;
        };
        let bone = self.model.bone();
        let mut actor = Actor::new(&rig.skeleton, &self.world);
        actor.mesh = rig.mesh.as_ref();
        actor.curves = Some(&self.curves_now);
        actor.selected = bone;
        actor.clip = Some((self.shown_clip(), self.shell.clock.t));
        scene.actors.push(actor);
        if !self.shell.clock.playing {
            scene.gizmo = bone
                .and_then(|b| self.world.get(b))
                .map(|m| (m.transform_point(Vec3::ZERO), Tool::Rotate));
        }
        scene
    }

    fn on_stage(&mut self, ev: StageEv, window: &mut Window, cx: &mut Context<Self>) {
        let t = self.shell.clock.t;
        match ev {
            StageEv::Pick(Some((_, bone)), _) => self.model.select_bone(&bone),
            StageEv::Pick(None, _) => {
                self.model.selection = AnimSelection::None;
                self.model.keys.clear();
            }
            StageEv::Begin => {
                self.turning = self.model.bone().map(|bone| {
                    let parent = self
                        .model
                        .skeleton
                        .bone(bone)
                        .and_then(|b| b.parent.clone());
                    (
                        self.model.pose(bone, t),
                        parent.and_then(|p| self.world.get(&p).copied()),
                    )
                });
            }
            StageEv::Rotate(axis, degrees) => {
                if let (Some((from, parent)), Some(bone)) =
                    (self.turning.clone(), self.model.bone().map(str::to_string))
                {
                    let to = rotate_in_world(parent.as_ref(), &from, axis, degrees);
                    edit(self, window, cx, |m| {
                        m.set_pose(&bone, t, "turn", |p| p.rotation = to.rotation)
                    });
                }
            }
            StageEv::End => {
                self.turning = None;
                self.model.doc.end_gesture();
            }
            _ => {}
        }
    }

    fn stage_tools(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        vec![
            tool(
                "s-onion",
                IconName::MultiWindow,
                t!("SkeletalEditor.Sequence.OnionSkin").to_string(),
                cx,
                |e, _, _| e.onion ^= true,
            )
            .xsmall()
            .selected(self.onion)
            .into_any_element(),
            tool(
                "s-trail",
                IconName::PathArrow,
                t!("SkeletalEditor.Sequence.MotionTrailOfTheSelectedBone").to_string(),
                cx,
                |e, _, _| e.trail ^= true,
            )
            .xsmall()
            .selected(self.trail)
            .into_any_element(),
            tool(
                "s-place",
                IconName::Running,
                t!("SkeletalEditor.Sequence.HoldTheCharacterOnTheSpot").to_string(),
                cx,
                |e, _, _| {
                    e.in_place ^= true;
                    e.pose();
                },
            )
            .label(t!("SkeletalEditor.Sequence.InPlace").to_string())
            .xsmall()
            .selected(self.in_place)
            .into_any_element(),
        ]
    }

    // ---- time surface ---------------------------------------------------

    fn rows(&mut self) -> Vec<Row> {
        let bone = self.model.bone().map(str::to_string);
        let t = self.shell.clock.t;
        if self.curves {
            let Some(bone) = bone else {
                return vec![Row::new(
                    BONES,
                    t!("SkeletalEditor.Sequence.SelectABone").to_string(),
                    28.0,
                )
                .dim(true)];
            };
            let pose = self.model.pose(&bone, t);
            let mut rows = vec![Row::new(BONES, self.model.bone_name(&bone), 26.0).header()];
            rows.extend((0..9).map(|c| {
                let digits = if c / 3 == 1 { 1 } else { 3 };
                let color = if self.shown[c] {
                    hex(CHANNEL_COLORS[c])
                } else {
                    hex(0x333333)
                };
                Row::new(CHANNEL + c as u32, t!(CHANNELS[c]).to_string(), 23.0)
                    .color(color)
                    .dim(!self.shown[c])
                    .right(format!("{:.digits$}", channel(&pose, c)))
            }));
            return rows;
        }
        let a = self.model.asset();
        let mut rows = events::rows(self).to_vec();
        for (i, curve) in a.features.curves.iter().enumerate() {
            let on =
                matches!(&self.model.selection, AnimSelection::Curve { id } if id == curve.id());
            rows.push(
                Row::new(CURVE + i as u32, curve.name(), 36.0)
                    .color(hex(CYAN))
                    .add(t!("SkeletalEditor.Sequence.AddAKeyAtThePlayhead").to_string())
                    .selected(on),
            );
        }
        // Rows follow the body, not the order keys were made in.
        let order: std::collections::HashMap<&str, usize> = self
            .model
            .skeleton
            .depth_first()
            .iter()
            .enumerate()
            .map(|(i, (b, _))| (b.id.as_str(), i))
            .collect();
        let mut tracks: Vec<usize> = (0..a.clip.tracks.len())
            .filter(|i| !self.only_selected || Some(&a.clip.tracks[*i].bone_id) == bone.as_ref())
            .collect();
        tracks.sort_by_key(|i| {
            let id = a.clip.tracks[*i].bone_id.as_str();
            order.get(id).copied().unwrap_or(usize::MAX)
        });
        rows.push(
            Row::new(BONES, t!("SkeletalEditor.Sequence.Bones").to_string(), 26.0)
                .header()
                .open(self.bones_open)
                .right(tracks.len().to_string()),
        );
        if self.bones_open {
            rows.extend(tracks.iter().map(|&i| {
                let id = &a.clip.tracks[i].bone_id;
                Row::new(TRACK + i as u32, self.model.bone_name(id), 24.0)
                    .indent(1)
                    .selected(Some(id) == bone.as_ref())
            }));
        }
        self.tracks = tracks;
        rows
    }

    fn paint_time(&mut self, p: &mut Painter) {
        let rows = self.rows();
        let mut lanes = self.lanes.clone();
        let mut places = Vec::new();
        let mut frames = Vec::new();
        let (length, fps) = (self.model.length(), self.model.fps());
        let this = &*self;
        lanes.paint(p, length, fps, &rows, |p, l, i, y, h| {
            let id = rows[i].id;
            places.push((id, y, h));
            if events::paint(this, p, l, id, y) || this.curves {
                return;
            }
            match id {
                BONES => frames = this.paint_all(p, l, y, h),
                TRACK.. => this.paint_track(p, l, (id - TRACK) as usize, y, h),
                CURVE.. => this.paint_curve(p, l, (id - CURVE) as usize, y, h),
                _ => {}
            }
        });
        self.lanes = lanes;
        self.places = places;
        self.frames = frames;
        if self.curves {
            self.paint_plot(p);
        }
    }

    /// Every frame with a key on any shown bone.
    fn paint_all(&self, p: &mut Painter, l: &Lanes, y: f32, h: f32) -> Vec<i32> {
        let fps = self.model.fps();
        let mut frames: BTreeMap<i32, (f32, bool)> = BTreeMap::new();
        for &i in &self.tracks {
            let track = &self.model.clip().tracks[i];
            for k in &track.keyframes {
                let on = self
                    .model
                    .keys
                    .contains(&(track.bone_id.clone(), k.time.to_bits()));
                let frame = (k.time * fps).round() as i32;
                frames.entry(frame).or_insert((k.time, true)).1 &= on;
            }
        }
        let mut last = f32::MIN;
        for (i, (time, on)) in frames.values().enumerate() {
            let x = l.x(*time);
            if x - last < 3.0 || x < l.gutter - 8.0 || x > p.w + 8.0 {
                continue;
            }
            last = x;
            let key = HitKey::new("all", i as u32, 0);
            let mid = y + h * 0.5;
            let hot = p.hit(
                key,
                x - 6.0,
                y + 3.0,
                12.0,
                h - 6.0,
                CursorStyle::ResizeLeftRight,
            );
            p.tip(t!("SkeletalEditor.Sequence.AllKeysOnThisFrame").to_string());
            let (fill, line) = if *on {
                (p.look.orange, p.look.fg)
            } else {
                (hex(if hot { 0x6b6b6b } else { 0x404040 }), hex(0x8a8a8a))
            };
            p.diamond((x, mid), 5.0, fill, line, 1.0);
        }
        frames.into_keys().collect()
    }

    fn paint_track(&self, p: &mut Painter, l: &Lanes, i: usize, y: f32, h: f32) {
        let track = &self.model.clip().tracks[i];
        let mid = y + h * 0.5;
        // Stretches where the pose holds still read as a bar.
        for pair in track.keyframes.windows(2) {
            let (a, b) = (l.x(pair[0].time), l.x(pair[1].time));
            if b < l.gutter || a > p.w || b - a < 9.0 {
                continue;
            }
            if (0..9).all(|c| channel(&pair[0].transform, c) == channel(&pair[1].transform, c)) {
                p.round(a, mid - 1.5, b - a, 3.0, 1.5, hex(0x4a4a4a));
            }
        }
        let mut last = f32::MIN;
        for (n, k) in track.keyframes.iter().enumerate() {
            let x = l.x(k.time);
            if x < l.gutter - 8.0 || x > p.w + 8.0 {
                continue;
            }
            let on = self
                .model
                .keys
                .contains(&(track.bone_id.clone(), k.time.to_bits()));
            // Baked clips key every frame: zoomed out, one mark stands for a few.
            if x - last < 3.0 && !on {
                continue;
            }
            last = x;
            let key = HitKey::new("key", i as u32, n as u32);
            let hot = p.hit(
                key,
                x - 6.0,
                y + 2.0,
                12.0,
                h - 4.0,
                CursorStyle::ResizeLeftRight,
            );
            let fill = if on {
                p.look.orange
            } else {
                hex(if hot { 0xe5e5e5 } else { 0xa3a3a3 })
            };
            self.key_shape(p, k.rotation_interpolation, (x, mid), fill, on);
        }
    }

    fn key_shape(&self, p: &mut Painter, mode: KeyInterpolation, at: Pt, fill: Rgba4, on: bool) {
        let line = if on { p.look.fg } else { p.look.bg };
        match mode {
            KeyInterpolation::Linear => p.diamond(at, 5.5, fill, line, 1.0),
            KeyInterpolation::CubicSpline => p.ring(at, 4.8, fill, line, 1.0),
            KeyInterpolation::Step => {
                p.card(at.0 - 4.0, at.1 - 4.0, 8.0, 8.0, 1.0, fill, line, 1.0)
            }
        }
    }

    fn paint_curve(&self, p: &mut Painter, l: &Lanes, i: usize, y: f32, h: f32) {
        let curve = &self.model.asset().features.curves[i];
        let (lo, hi) = curve_range(curve);
        let at = |v: f32| y + h - 7.0 - (v - lo) / (hi - lo) * (h - 14.0);
        let parts = if curve.is_vector() { 3 } else { 1 };
        for part in 0..parts {
            let color = if parts == 1 {
                hex(CYAN)
            } else {
                p.look.axes[part]
            };
            let mut line = Vec::new();
            let mut x = l.x(0.0).max(l.gutter);
            let end = l.x(self.model.length()).min(p.w);
            while x <= end {
                if let Some(v) = curve.sample(l.t(x)) {
                    line.push((x, at(part_of(v, part))));
                }
                x += 3.0;
            }
            p.path(&line, color, 1.5);
            for n in 0..curve.len() {
                let Some((_, t, v, _)) = curve.key(n) else {
                    continue;
                };
                let (x, y) = (l.x(t), at(part_of(v, part)));
                let key = HitKey::new("curve", i as u32, (n * 3 + part) as u32);
                let hot = p.hit(key, x - 6.0, y - 6.0, 12.0, 12.0, CursorStyle::OpenHand);
                p.tip(format!("{:.3}", part_of(v, part)));
                p.diamond(
                    (x, y),
                    if hot { 5.5 } else { 4.5 },
                    mix(p.look.bg, color, 0.6),
                    color,
                    1.0,
                );
            }
        }
    }

    /// The selected bone's channels over time.
    fn paint_plot(&mut self, p: &mut Painter) {
        let Some(top) = self.places.iter().find(|r| r.0 == CHANNEL).map(|r| r.1) else {
            return;
        };
        let top = top.max(RULER);
        let height = p.h - top;
        let bone = self.model.bone().unwrap_or_default().to_string();
        let Some(track) = self.model.clip().track(&bone).filter(|_| height > 40.0) else {
            let look = p.look;
            let mid = ((self.lanes.gutter + p.w) * 0.5, top + height * 0.5);
            p.label(
                t!("SkeletalEditor.Sequence.NoKeysOnThisBoneYet").to_string(),
                mid,
                12.0,
                look.dim,
                false,
                Align::Center,
                None,
            );
            return;
        };
        let shown: Vec<usize> = (0..9).filter(|c| self.shown[*c]).collect();
        if matches!(self.held, Held::None) {
            let values = || {
                track
                    .keyframes
                    .iter()
                    .flat_map(|k| shown.iter().map(|c| channel(&k.transform, *c)))
            };
            let (lo, hi) = (
                values().fold(f32::MAX, f32::min),
                values().fold(f32::MIN, f32::max),
            );
            let (lo, hi) = if lo > hi { (-1.0, 1.0) } else { (lo, hi) };
            let pad = ((hi - lo) * 0.16).max(0.02);
            (self.plot.lo, self.plot.hi) = (lo - pad, hi + pad);
        }
        (self.plot.y, self.plot.h) = (top, height);
        let (plot, l, g) = (self.plot, &self.lanes, self.lanes.gutter);
        let look = p.look;
        let degrees = shown.iter().any(|c| c / 3 == 1);
        p.clipped(g + 1.0, top, p.w - g - 1.0, height, |p| {
            p.fill(g, top, p.w - g, height, alpha(look.bg, 0.55));
            let raw = (plot.hi - plot.lo) / (height / 38.0).max(2.0);
            let step = [
                0.001, 0.002, 0.005, 0.01, 0.02, 0.05, 0.1, 0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0,
                30.0, 45.0, 90.0,
            ]
            .into_iter()
            .find(|s| *s >= raw)
            .unwrap_or(180.0);
            let mut v = (plot.lo / step).ceil() * step;
            while v < plot.hi {
                let y = plot.at(v).round();
                let c = alpha(look.border, if v.abs() < step * 0.1 { 1.0 } else { 0.5 });
                p.fill(g, y, p.w - g, 1.0, c);
                let unit = if degrees { "\u{b0}" } else { "" };
                let text = format!("{}{unit}", crate::studio::model::fmt_f32(v));
                p.label(
                    text,
                    (g + 6.0, y - 7.0),
                    10.5,
                    look.dim,
                    false,
                    Align::Left,
                    None,
                );
                v += step;
            }
            p.hit(
                HitKey::new("lane", GRAPH, 0),
                g,
                top,
                p.w - g,
                height,
                CursorStyle::Arrow,
            );

            let mut lines: Vec<Vec<Pt>> = vec![Vec::new(); 9];
            let mut x = l.x(0.0).max(g);
            let end = l.x(self.model.length()).min(p.w);
            while x <= end {
                if let Some(pose) = track.sample(l.t(x)) {
                    for &c in &shown {
                        lines[c].push((x, plot.at(channel(&pose, c))));
                    }
                }
                x += 2.0;
            }
            let half_turn = (plot.at(0.0) - plot.at(180.0)).abs();
            for &c in &shown {
                let color = hex(CHANNEL_COLORS[c]);
                // An angle that wraps around is not a vertical line.
                for run in lines[c].chunk_by(|a, b| c / 3 != 1 || (a.1 - b.1).abs() < half_turn) {
                    p.path(run, color, 2.0);
                }
            }
            for &c in &shown {
                let color = hex(CHANNEL_COLORS[c]);
                let mut last = f32::MIN;
                for (n, k) in track.keyframes.iter().enumerate() {
                    let id = (bone.clone(), k.time.to_bits());
                    let on = self.model.keys.contains(&id);
                    let at = (l.x(k.time), plot.at(channel(&k.transform, c)));
                    if at.0 < g - 60.0 || at.0 > p.w + 60.0 || (at.0 - last < 3.0 && !on) {
                        continue;
                    }
                    last = at.0;
                    if on && k.rotation_interpolation == KeyInterpolation::CubicSpline {
                        for (side, dir) in [(0u32, -1.0f32), (1, 1.0)] {
                            let slope = self.model.slope(&id, c, side == 0);
                            let to = (
                                at.0 + dir * 42.0,
                                plot.at(channel(&k.transform, c) + dir * slope * 42.0 / l.pps),
                            );
                            p.line(at, to, look.fg, 1.0);
                            let key = HitKey::new("slope", c as u32, n as u32 * 2 + side);
                            let hot = p.hit(
                                key,
                                to.0 - 7.0,
                                to.1 - 7.0,
                                14.0,
                                14.0,
                                CursorStyle::OpenHand,
                            );
                            p.tip(t!("SkeletalEditor.Sequence.Slope").to_string());
                            p.dot(to, if hot { 5.0 } else { 3.8 }, look.fg);
                        }
                    }
                    let key = HitKey::new("value", c as u32, n as u32);
                    let hot = p.hit(
                        key,
                        at.0 - 7.0,
                        at.1 - 7.0,
                        14.0,
                        14.0,
                        CursorStyle::OpenHand,
                    );
                    p.tip(
                        t!(
                            "SkeletalEditor.Sequence.CAtFrameFps",
                            c = format!("{:.3}", channel(&k.transform, c)),
                            fps = (k.time * self.model.fps()).round()
                        )
                        .to_string(),
                    );
                    let fill = if on { look.orange } else { color };
                    let line = if on { look.fg } else { look.bg };
                    p.diamond(at, if on || hot { 6.0 } else { 4.6 }, fill, line, 1.0);
                }
            }
        });
    }

    fn pick_keys(&mut self, keys: BTreeSet<KeyId>, add: bool) {
        if !add {
            self.model.keys = keys;
        } else if keys.is_subset(&self.model.keys) {
            self.model.keys.retain(|k| !keys.contains(k));
        } else {
            self.model.keys.extend(keys);
        }
    }

    /// The keys a mark of the dope sheet or curve view stands for.
    fn keys_of(&self, key: HitKey) -> Option<(BTreeSet<KeyId>, f32, Option<String>)> {
        let clip = self.model.clip();
        let one = |bone: &str, n: usize| {
            let k = clip.track(bone)?.keyframes.get(n)?;
            let id = (bone.to_string(), k.time.to_bits());
            Some((BTreeSet::from([id]), k.time, Some(bone.to_string())))
        };
        match key.kind {
            "key" => one(&clip.tracks.get(key.a as usize)?.bone_id, key.b as usize),
            "value" => one(self.model.bone()?, key.b as usize),
            "slope" => one(self.model.bone()?, key.b as usize / 2),
            "all" => {
                let frame = *self.frames.get(key.a as usize)?;
                let fps = self.model.fps();
                let keys: BTreeSet<KeyId> = self
                    .tracks
                    .iter()
                    .filter_map(|i| clip.tracks.get(*i))
                    .flat_map(|t| t.keyframes.iter().map(|k| (t.bone_id.clone(), k.time)))
                    .filter(|(_, t)| (t * fps).round() as i32 == frame)
                    .map(|(b, t)| (b, t.to_bits()))
                    .collect();
                let time = f32::from_bits(keys.first()?.1);
                Some((keys, time, None))
            }
            _ => None,
        }
    }

    fn on_key(
        &mut self,
        key: HitKey,
        ev: Ev,
        e: Pointer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ev {
            Ev::Click | Ev::Double => {
                let Some((keys, time, bone)) = self.keys_of(key).filter(|_| key.kind != "slope")
                else {
                    return;
                };
                let add = e.mods.shift || e.mods.secondary();
                if let Some(bone) = bone.filter(|_| !add) {
                    self.model.select_bone(&bone);
                }
                self.pick_keys(keys, add);
                self.seek(time);
            }
            Ev::Drag => {
                if e.first {
                    let Some((keys, time, bone)) = self.keys_of(key) else {
                        return;
                    };
                    if key.kind != "slope" && !keys.is_subset(&self.model.keys) {
                        if let Some(bone) = bone {
                            self.model.select_bone(&bone);
                        }
                        self.model.keys = keys.clone();
                    }
                    let Some(id) = keys.into_iter().next() else {
                        return;
                    };
                    let value = self
                        .model
                        .key(&id)
                        .map_or(0.0, |k| channel(&k.transform, key.a as usize % 9));
                    self.held = Held::Key { id, time, value };
                    if key.kind != "slope" {
                        self.model.begin_move();
                    }
                }
                let Held::Key { id, time, value } = &self.held else {
                    return;
                };
                let (id, time, value) = (id.clone(), *time, *value);
                let (plot, c) = (self.plot, key.a as usize);
                if key.kind == "slope" {
                    let dir = if key.b % 2 == 0 { -1.0 } else { 1.0 };
                    let dt = ((e.at.0 - self.lanes.x(time)) * dir / self.lanes.pps).max(0.01);
                    let slope = dir * (plot.value(e.at.1) - value) / dt;
                    edit(self, window, cx, |m| {
                        m.set_slope(&id, c, slope);
                        Ok(())
                    });
                    return;
                }
                let to = self
                    .lanes
                    .snapped(time + (e.at.0 - e.start.0) / self.lanes.pps, &[]);
                let length = self.model.length();
                edit(self, window, cx, |m| {
                    m.move_keys(to - time);
                    if key.kind == "value" && m.keys.len() == 1 {
                        let now = m.keys.iter().next().cloned();
                        if let Some(now) = now {
                            let v = value + plot.value(e.at.1) - plot.value(e.start.1);
                            m.set_key_value(&now, c, v);
                        }
                    }
                    Ok(())
                });
                self.shell.clock.seek(to, length);
            }
            _ => {}
        }
    }

    fn on_curve_key(
        &mut self,
        key: HitKey,
        ev: Ev,
        e: Pointer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (n, part) = (key.b as usize / 3, key.b as usize % 3);
        if matches!(ev, Ev::Down) || e.first {
            let curve = self.model.asset().features.curves.get(key.a as usize);
            let found = curve.and_then(|c| Some((c.id().to_string(), c.key(n)?.0.to_string())));
            let Some((curve, key)) = found else {
                return;
            };
            self.model.selection = AnimSelection::Curve { id: curve.clone() };
            self.held = Held::CurveKey { curve, key };
        }
        let Held::CurveKey {
            curve: id,
            key: name,
        } = &self.held
        else {
            return;
        };
        let (id, name) = (id.clone(), name.clone());
        let Some(row) = self.places.iter().find(|r| r.0 == CURVE + key.a).copied() else {
            return;
        };
        if matches!(ev, Ev::Drag) {
            let t = self
                .lanes
                .snapped(self.lanes.t(e.at.0), &[])
                .clamp(0.0, self.model.length());
            edit(self, window, cx, |m| {
                m.curve_edit(
                    &id,
                    &t!("SkeletalEditor.Sequence.EditCurve"),
                    Some("curve"),
                    |c, length| {
                        let (lo, hi) = curve_range(c);
                        let k = (row.1 + row.2 - 7.0 - e.at.1) / (row.2 - 14.0);
                        let to = lo + k.clamp(-0.25, 1.25) * (hi - lo);
                        let i = c
                            .key_index(&name)
                            .ok_or(t!("SkeletalEditor.Sequence.TheKeyIsGone").to_string())?;
                        let (_, _, value, mode) = c
                            .key(i)
                            .ok_or(t!("SkeletalEditor.Sequence.TheKeyIsGone").to_string())?;
                        let value = with_part(value, part, to);
                        c.set_key(name.clone(), t, value, mode, length)
                    },
                )
            });
        }
    }

    fn on_time(
        &mut self,
        key: HitKey,
        ev: Ev,
        e: Pointer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(ev, Ev::Wheel(..) | Ev::Pan) {
            self.lanes.event(key, ev, e);
            return;
        }
        cx.notify();
        if events::event(self, key, ev, e, window, cx) {
        } else if matches!(key.kind, "key" | "all" | "value" | "slope") {
            self.on_key(key, ev, e, window, cx);
        } else if key.kind == "curve" {
            self.on_curve_key(key, ev, e, window, cx);
        } else if let Some(ev) = self.lanes.event(key, ev, e) {
            self.on_lane(ev, e, window, cx);
        }
        if matches!(ev, Ev::Drop | Ev::Click | Ev::Double) {
            self.held = Held::None;
            self.model.end_move();
        }
    }

    fn on_lane(&mut self, ev: LaneEv, e: Pointer, window: &mut Window, cx: &mut Context<Self>) {
        if events::lane_event(self, ev, window, cx) {
            return;
        }
        let track = |e: &Self, id: u32| {
            let t = e.model.clip().tracks.get(id.checked_sub(TRACK)? as usize)?;
            Some(t.bone_id.clone())
        };
        let curve = |e: &Self, id: u32| {
            let i = id.checked_sub(CURVE).filter(|_| id < TRACK)?;
            let c = e.model.asset().features.curves.get(i as usize)?;
            Some(c.id().to_string())
        };
        match ev {
            LaneEv::Seek(t) => self.seek(t),
            LaneEv::Toggle(BONES) => self.bones_open ^= true,
            LaneEv::Pick(BONES) if !self.curves => self.bones_open ^= true,
            LaneEv::Pick(id) if self.curves && (CHANNEL..CHANNEL + 9).contains(&id) => {
                self.shown[(id - CHANNEL) as usize] ^= true;
            }
            LaneEv::Pick(id) => {
                if let Some(bone) = track(self, id) {
                    self.model.select_bone(&bone);
                } else if let Some(id) = curve(self, id) {
                    self.model.selection = AnimSelection::Curve { id };
                }
            }
            LaneEv::Add(row) | LaneEv::Double(row, _) => {
                let t = match ev {
                    LaneEv::Double(_, t) => t,
                    _ => self.shell.clock.t,
                };
                if let Some(id) = curve(self, row) {
                    let value = self
                        .model
                        .curve(&id)
                        .and_then(|c| c.sample(t))
                        .map_or(0.0, |v| part_of(v, 0));
                    edit(self, window, cx, |m| m.add_curve_key(&id, t, value));
                    self.model.selection = AnimSelection::Curve { id };
                    return;
                }
                let bone = track(self, row).or_else(|| {
                    let bone = self.model.bone().map(str::to_string);
                    bone.filter(|_| row == GRAPH)
                });
                if let Some(bone) = bone {
                    self.model.select_bone(&bone);
                    self.seek(t);
                    edit(self, window, cx, |m| m.add_key(&bone, t));
                }
            }
            LaneEv::Empty(_) => {
                self.model.keys.clear();
                if self.model.bone().is_none() {
                    self.model.selection = AnimSelection::None;
                }
            }
            LaneEv::Box(done) => {
                let keys = self.boxed();
                let add = e.mods.shift;
                match add {
                    true => self.model.keys.extend(keys),
                    false => self.model.keys = keys,
                }
                if done {
                    self.lanes.marquee = None;
                }
            }
            _ => {}
        }
    }

    /// The keys inside the selection box.
    fn boxed(&self) -> BTreeSet<KeyId> {
        let clip = self.model.clip();
        let l = &self.lanes;
        let mut out = BTreeSet::new();
        if self.curves {
            let Some(track) = self.model.bone().and_then(|b| clip.track(b)) else {
                return out;
            };
            for k in &track.keyframes {
                let hit = (0..9)
                    .filter(|c| self.shown[*c])
                    .any(|c| l.in_box(l.x(k.time), self.plot.at(channel(&k.transform, c))));
                if hit {
                    out.insert((track.bone_id.clone(), k.time.to_bits()));
                }
            }
            return out;
        }
        for (id, y, h) in &self.places {
            let track = id
                .checked_sub(TRACK)
                .and_then(|i| clip.tracks.get(i as usize));
            for (track, k) in track
                .into_iter()
                .flat_map(|t| t.keyframes.iter().map(move |k| (t, k)))
            {
                if l.in_box(l.x(k.time), y + h * 0.5) {
                    out.insert((track.bone_id.clone(), k.time.to_bits()));
                }
            }
        }
        out
    }

    // ---- properties -----------------------------------------------------

    fn clip_properties(&self, ui: &Ui<Self>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let a = self.model.asset();
        let skeleton = a.skeleton.as_ref().map(|s| s.as_str().to_string());
        let mesh = a.preview_mesh.as_ref().map(|m| m.as_str().to_string());
        let name = ui.text(
            "clip-name",
            &a.clip.name,
            &t!("SkeletalEditor.Sequence.Name"),
            |e, v, w, cx| {
                edit(e, w, cx, |m| {
                    m.doc.apply(&t!("SkeletalEditor.Sequence.RenameClip"), |a| {
                        a.clip.name = v
                    });
                    Ok(())
                });
            },
            cx,
        );
        let length = Num {
            min: 0.05,
            max: 3600.0,
            step: 0.01,
            unit: "s",
            axis: None,
        };
        let length = ui.number(
            "clip-length",
            a.clip.duration,
            length,
            |e, v, w, cx| {
                edit(e, w, cx, |m| {
                    m.set_length(v);
                    Ok(())
                });
            },
            cx,
        );
        let now = a.clip.fps;
        let rate = ui.choice(
            "clip-fps",
            t!("SkeletalEditor.Sequence.NowFps", now = now.round()).to_string(),
            move |_, _| {
                [12.0, 15.0, 24.0, 25.0, 30.0, 48.0, 50.0, 60.0, 90.0, 120.0]
                    .into_iter()
                    .map(|fps: f32| {
                        Item::new(
                            t!("SkeletalEditor.Sequence.FpsFps", fps = fps).to_string(),
                            move |e: &mut Self, w, cx| {
                                edit(e, w, cx, |m| {
                                    m.doc
                                        .apply(&t!("SkeletalEditor.Sequence.SetFrameRate"), |a| {
                                            a.clip.fps = fps
                                        });
                                    Ok(())
                                });
                            },
                        )
                        .checked(fps == now)
                    })
                    .collect()
            },
            cx,
        );
        let status = self
            .shell
            .status_of(SkeletonAssetKind::KIND, skeleton.as_deref(), None);
        let pick = ui.reference(
            "clip-skeleton",
            SkeletonAssetKind::KIND,
            None,
            skeleton.clone(),
            &status,
            |e, id, w, cx| {
                edit(e, w, cx, |m| {
                    m.doc
                        .apply(&t!("SkeletalEditor.Sequence.SetSkeleton"), |a| {
                            a.skeleton = id.as_deref().and_then(SkeletonId::parse);
                        });
                    Ok(())
                });
            },
            cx,
        );
        let kind = SkeletalMeshAssetKind::KIND;
        let status = self
            .shell
            .status_of(kind, mesh.as_deref(), skeleton.as_deref());
        let shown_with = ui.reference(
            "clip-mesh",
            kind,
            skeleton,
            mesh,
            &status,
            |e, id, w, cx| {
                edit(e, w, cx, |m| {
                    m.doc
                        .apply(&t!("SkeletalEditor.Sequence.SetPreviewMesh"), |a| {
                            a.preview_mesh = id.as_deref().and_then(SkeletalMeshId::parse);
                        });
                    Ok(())
                });
            },
            cx,
        );
        let root = &a.features.root_motion;
        let extract = ui.switch("root-on", root.enabled, |e, v, w, cx| {
            edit(e, w, cx, |m| {
                m.doc.apply(&t!("SkeletalEditor.Sequence.RootMotion"), |a| {
                    a.features.root_motion.enabled = v
                });
                Ok(())
            });
        });
        let source = root.source_bone.clone();
        let from = source
            .as_deref()
            .map_or(t!("SkeletalEditor.Sequence.FirstBone").to_string(), |b| {
                self.model.bone_name(b)
            });
        let from = ui.choice(
            "root-bone",
            from,
            move |e, _| {
                let bones = e
                    .model
                    .skeleton
                    .bones
                    .iter()
                    .map(|b| (b.name.clone(), Some(b.id.clone())));
                [(t!("SkeletalEditor.Sequence.FirstBone").to_string(), None)]
                    .into_iter()
                    .chain(bones)
                    .map(|(label, id)| {
                        let on = id == source;
                        Item::new(label, move |e: &mut Self, w, cx| {
                            let id = id.clone();
                            edit(e, w, cx, |m| {
                                m.doc
                                    .apply(&t!("SkeletalEditor.Sequence.RootMotionBone"), |a| {
                                        a.features.root_motion.source_bone = id;
                                    });
                                Ok(())
                            });
                        })
                        .checked(on)
                    })
                    .collect()
            },
            cx,
        );
        let axes = (0..3)
            .map(|i| {
                let on = root.translation[i];
                Button::new(("root-axis", i))
                    .label(["X", "Y", "Z"][i])
                    .ghost()
                    .xsmall()
                    .selected(on)
                    .on_click(cx.listener(move |e, _, w, cx| {
                        edit(e, w, cx, |m| {
                            m.doc
                                .apply(&t!("SkeletalEditor.Sequence.RootMotionAxes"), |a| {
                                    a.features.root_motion.translation[i] ^= true;
                                });
                            Ok(())
                        });
                    }))
                    .into_any_element()
            })
            .collect();
        let turn = ui.switch("root-turn", root.rotation, |e, v, w, cx| {
            edit(e, w, cx, |m| {
                m.doc
                    .apply(&t!("SkeletalEditor.Sequence.RootMotionTurning"), |a| {
                        a.features.root_motion.rotation = v
                    });
                Ok(())
            });
        });
        let mut motion = vec![ui.row(&t!("SkeletalEditor.Sequence.Extract"), vec![extract], cx)];
        if root.enabled {
            motion.push(ui.row(&t!("SkeletalEditor.Sequence.From"), vec![from], cx));
            motion.push(ui.row(&t!("SkeletalEditor.Sequence.MoveAlong"), axes, cx));
            motion.push(ui.row(&t!("SkeletalEditor.Sequence.Turn"), vec![turn], cx));
        }
        let mut curves: Vec<AnyElement> = a
            .features
            .curves
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let id = c.id().to_string();
                let row = Button::new(("curve-row", i))
                    .label(c.name().to_string())
                    .icon(IconName::Activity)
                    .ghost()
                    .xsmall()
                    .on_click(cx.listener(move |e, _, _, cx| {
                        e.model.selection = AnimSelection::Curve { id: id.clone() };
                        cx.notify();
                    }));
                h_flex().w_full().child(row).into_any_element()
            })
            .collect();
        curves.push(
            Button::new("curve-add")
                .label(t!("SkeletalEditor.Sequence.AddCurve").to_string())
                .icon(IconName::Plus)
                .outline()
                .xsmall()
                .on_click(cx.listener(|e, _, w, cx| {
                    edit(e, w, cx, |m| {
                        m.add_curve();
                        Ok(())
                    });
                }))
                .into_any_element(),
        );
        vec![
            ui.heading(
                IconName::Movie,
                a.clip.name.clone(),
                t!("SkeletalEditor.Sequence.AnimationSequence").to_string(),
                Vec::new(),
                cx,
            ),
            ui.section(
                t!("SkeletalEditor.Sequence.Clip").to_string(),
                None,
                vec![
                    ui.row(&t!("SkeletalEditor.Sequence.Name"), vec![name], cx),
                    ui.row(&t!("SkeletalEditor.Sequence.Length"), vec![length], cx),
                    ui.row(&t!("SkeletalEditor.Sequence.FrameRate"), vec![rate], cx),
                    ui.row(&t!("SkeletalEditor.Sequence.Skeleton"), vec![pick], cx),
                    ui.row(
                        &t!("SkeletalEditor.Sequence.ShowWith"),
                        vec![shown_with],
                        cx,
                    ),
                ],
                cx,
            ),
            ui.section(
                t!("SkeletalEditor.Sequence.RootMotion").to_string(),
                None,
                motion,
                cx,
            ),
            ui.section(
                t!("SkeletalEditor.Sequence.Curves").to_string(),
                None,
                curves,
                cx,
            ),
            used_by(self, ui, cx),
        ]
    }

    fn curve_properties(&self, id: &str, ui: &Ui<Self>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(curve) = self.model.curve(id) else {
            return Vec::new();
        };
        let who = id.to_string();
        let name = ui.text(
            "curve-name",
            curve.name(),
            &t!("SkeletalEditor.Sequence.Name"),
            move |e, v, w, cx| {
                edit(e, w, cx, |m| {
                    m.curve_edit(
                        &who,
                        &t!("SkeletalEditor.Sequence.RenameCurve"),
                        None,
                        |c, _| c.rename(v),
                    )
                });
            },
            cx,
        );
        let keys: Vec<AnyElement> = (0..curve.len())
            .filter_map(|i| curve.key(i))
            .filter(|k| matches!(k.2, CurveValue::Float(_)))
            .map(|(key, time, value, mode)| {
                let (id, name) = (id.to_string(), key.to_string());
                let set = move |e: &mut Self, v: f32, w: &mut Window, cx: &mut Context<Self>| {
                    edit(e, w, cx, |m| {
                        m.curve_edit(
                            &id,
                            &t!("SkeletalEditor.Sequence.EditCurve"),
                            Some("curve"),
                            |c, length| {
                                c.set_key(name.clone(), time, CurveValue::Float(v), mode, length)
                            },
                        )
                    });
                };
                let field = ui.number(&format!("ck-{key}"), part_of(value, 0), NUM, set, cx);
                let (id, name) = (curve.id().to_string(), key.to_string());
                let hold = tool_button(
                    format!("hold-{key}"),
                    IconName::Square,
                    t!("SkeletalEditor.Sequence.HoldUntilTheNextKey").to_string(),
                )
                .selected(mode == CurveInterpolation::Step)
                .on_click(cx.listener(move |e, _, w, cx| {
                    let to = match mode {
                        CurveInterpolation::Step => CurveInterpolation::Linear,
                        _ => CurveInterpolation::Step,
                    };
                    edit(e, w, cx, |m| {
                        m.curve_edit(
                            &id,
                            &t!("SkeletalEditor.Sequence.HoldCurveKey"),
                            None,
                            |c, length| c.set_key(name.clone(), time, value, to, length),
                        )
                    });
                }));
                let (id, name) = (curve.id().to_string(), key.to_string());
                let drop = tool_button(
                    format!("drop-{key}"),
                    IconName::Close,
                    t!("SkeletalEditor.Sequence.DeleteThisKey").to_string(),
                )
                .on_click(cx.listener(move |e, _, w, cx| {
                    edit(e, w, cx, |m| {
                        m.curve_edit(
                            &id,
                            &t!("SkeletalEditor.Sequence.DeleteCurveKey"),
                            None,
                            |c, _| {
                                c.remove_key(&name);
                                Ok(())
                            },
                        )
                    });
                }));
                let label = t!(
                    "SkeletalEditor.Sequence.FrameFps",
                    fps = (time * self.model.fps()).round()
                )
                .to_string();
                ui.row(
                    &label,
                    vec![field, hold.into_any_element(), drop.into_any_element()],
                    cx,
                )
            })
            .collect();
        vec![
            ui.heading(
                IconName::Activity,
                curve.name().to_string(),
                t!("SkeletalEditor.Sequence.Curve").to_string(),
                vec![ui.trash(cx)],
                cx,
            ),
            // Japanese and Chinese name "Curve" and "Curves" alike.
            ui.section_as(
                "selected-curve",
                t!("SkeletalEditor.Sequence.Curve").to_string(),
                None,
                vec![ui.row(&t!("SkeletalEditor.Sequence.Name"), vec![name], cx)],
                cx,
            ),
            ui.section(
                t!("SkeletalEditor.Sequence.Keys").to_string(),
                None,
                keys,
                cx,
            ),
            ui.note(
                t!("SkeletalEditor.Sequence.DoubleClickTheCurveSLane").to_string(),
                cx,
            ),
        ]
    }

    fn bone_properties(
        &self,
        bone: &str,
        ui: &Ui<Self>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let t = self.shell.clock.t;
        let pose = self.model.pose(bone, t);
        let here = self.model.key_at(bone, t).map(|k| k.time.to_bits());
        let count = self
            .model
            .clip()
            .track(bone)
            .map_or(0, |t| t.keyframes.len());
        let theme = cx.theme().clone();
        let row = |label: String, from: usize, step: f32, cx: &mut Context<Self>| {
            let mut controls: Vec<AnyElement> = (from..from + 3)
                .map(|c| {
                    let bone = bone.to_string();
                    let num = NUM.step(step).axis(c % 3);
                    ui.number(
                        CHANNELS[c],
                        channel(&pose, c),
                        num,
                        move |e, v, w, cx| {
                            let t = e.shell.clock.t;
                            edit(e, w, cx, |m| {
                                m.set_pose(&bone, t, "pose", |p| set_channel(p, c, v))
                            });
                        },
                        cx,
                    )
                })
                .collect();
            let (id, color, tip) = match here {
                Some(_) => (
                    bone.to_string(),
                    theme.warning,
                    t!("SkeletalEditor.Sequence.RemoveTheKeyOnThisFrame").to_string(),
                ),
                None if count > 0 => (
                    bone.to_string(),
                    theme.foreground,
                    t!("SkeletalEditor.Sequence.AddAKeyOnThisFrame").to_string(),
                ),
                None => (
                    bone.to_string(),
                    theme.muted_foreground,
                    t!("SkeletalEditor.Sequence.NotAnimatedAddAKey").to_string(),
                ),
            };
            controls.push(
                tool_button(
                    format!("key-{from}"),
                    if here.is_some() {
                        IconName::Keyframe
                    } else {
                        IconName::KeyframePlus
                    },
                    tip,
                )
                .text_color(color)
                .on_click(cx.listener(move |e, _, w, cx| {
                    let t = e.shell.clock.t;
                    edit(e, w, cx, |m| match here {
                        Some(time) => {
                            m.keys = BTreeSet::from([(id.clone(), time)]);
                            m.delete_keys();
                            Ok(())
                        }
                        None => m.add_key(&id, t),
                    });
                }))
                .into_any_element(),
            );
            ui.row(&label, controls, cx)
        };
        let transform = vec![
            row(
                t!("SkeletalEditor.Sequence.Position").to_string(),
                0,
                0.002,
                cx,
            ),
            row(
                t!("SkeletalEditor.Sequence.Rotation").to_string(),
                3,
                0.5,
                cx,
            ),
            row(
                t!("SkeletalEditor.Sequence.Scale").to_string(),
                6,
                0.005,
                cx,
            ),
        ];
        let kind = match count {
            0 => t!("SkeletalEditor.Sequence.BoneNotAnimated").to_string(),
            1 => t!("SkeletalEditor.Sequence.Bone1Key").to_string(),
            n => t!("SkeletalEditor.Sequence.BoneNKeys", n = n).to_string(),
        };
        let mut out = vec![
            ui.heading(
                IconName::SelectPoint3d,
                self.model.bone_name(bone),
                kind,
                Vec::new(),
                cx,
            ),
            ui.section(
                t!("SkeletalEditor.Sequence.Transform").to_string(),
                None,
                transform,
                cx,
            ),
            ui.note(
                if self.model.auto_key {
                    t!("SkeletalEditor.Sequence.EditsWriteAKeyAtThe").to_string()
                } else {
                    t!("SkeletalEditor.Sequence.AutoKeyIsOffEditsOnly").to_string()
                },
                cx,
            ),
        ];
        if count > 0 {
            let button = |id: &str, icon, label: String| {
                Button::new(SharedString::from(id.to_string()))
                    .icon(icon)
                    .label(label)
                    .outline()
                    .xsmall()
            };
            let who = bone.to_string();
            let smooth = button(
                "smooth-all",
                IconName::EaseInOut,
                t!("SkeletalEditor.Sequence.SmoothAll").to_string(),
            )
            .on_click(cx.listener(move |e, _, w, cx| {
                edit(e, w, cx, |m| {
                    m.smooth(Some(&who));
                    Ok(())
                });
            }));
            let who = bone.to_string();
            let clear = button(
                "clear-all",
                IconName::Trash,
                t!("SkeletalEditor.Sequence.Clear").to_string(),
            )
            .on_click(cx.listener(move |e, _, w, cx| {
                edit(e, w, cx, |m| {
                    m.select_track(&who);
                    m.delete_keys();
                    Ok(())
                });
            }));
            let jump = |id: &str, icon, label, forward: bool| {
                button(id, icon, label).on_click(cx.listener(move |e, _, _, cx| {
                    e.jump(forward);
                    cx.notify();
                }))
            };
            out.push(ui.section(
                t!("SkeletalEditor.Sequence.Keys").to_string(),
                None,
                vec![
                        h_flex()
                            .gap_1()
                            .child(jump(
                                "key-prev",
                                IconName::ArrowLeft,
                                t!("SkeletalEditor.Sequence.Previous").to_string(),
                                false,
                            ))
                            .child(jump(
                                "key-next",
                                IconName::ArrowRight,
                                t!("SkeletalEditor.Sequence.Next").to_string(),
                                true,
                            ))
                            .into_any_element(),
                        h_flex()
                            .gap_1()
                            .child(smooth)
                            .child(clear)
                            .into_any_element(),
                    ],
                cx,
            ));
        }
        out
    }

    /// Go to the next or previous key of the bone.
    fn jump(&mut self, forward: bool) {
        let t = self.shell.clock.t;
        let track = self.model.bone().and_then(|b| self.model.clip().track(b));
        let times = track.into_iter().flat_map(|t| &t.keyframes).map(|k| k.time);
        let to = if forward {
            times.filter(|k| *k > t + 1e-3).reduce(f32::min)
        } else {
            times.filter(|k| *k < t - 1e-3).reduce(f32::max)
        };
        if let Some(to) = to {
            self.seek(to);
        }
    }

    fn time_tools(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = vec![
            tool(
                "auto-key",
                IconName::Keyframe,
                t!("SkeletalEditor.Sequence.ChangingAPoseWritesAKey").to_string(),
                cx,
                |e, _, _| e.model.auto_key ^= true,
            )
            .label(t!("SkeletalEditor.Sequence.AutoKey").to_string())
            .selected(self.model.auto_key)
            .into_any_element(),
            tool(
                "add-key",
                IconName::KeyframePlus,
                t!("SkeletalEditor.Sequence.KeyTheSelectedBoneK").to_string(),
                cx,
                |e, w, cx| e.add_key(w, cx),
            )
            .into_any_element(),
            tool(
                "snap",
                IconName::Magnet,
                t!("SkeletalEditor.Sequence.SnapToFrames").to_string(),
                cx,
                |e, _, _| e.lanes.snap ^= true,
            )
            .selected(self.lanes.snap)
            .into_any_element(),
            div().flex_1().into_any_element(),
        ];
        if !self.model.keys.is_empty() {
            let n = self.model.keys.len();
            let mode = self.model.interpolation();
            out.push(
                div()
                    .text_xs()
                    .flex_shrink_0()
                    .text_color(cx.theme().muted_foreground)
                    .child(if n == 1 {
                        t!("SkeletalEditor.Sequence.1Key").to_string()
                    } else {
                        t!("SkeletalEditor.Sequence.NKeys", n = n).to_string()
                    })
                    .into_any_element(),
            );
            fn set(
                e: &mut SequenceEditor,
                mode: KeyInterpolation,
                w: &mut Window,
                cx: &mut Context<SequenceEditor>,
            ) {
                edit(e, w, cx, |m| {
                    m.set_interpolation(mode);
                    Ok(())
                });
            }
            out.push(choices(
                "ease",
                vec![
                    Choice {
                        icon: Some(IconName::Linear),
                        label: String::new(),
                        tip: t!("SkeletalEditor.Sequence.Linear").to_string(),
                        on: mode == Some(KeyInterpolation::Linear),
                        run: |e, w, cx| set(e, KeyInterpolation::Linear, w, cx),
                    },
                    Choice {
                        icon: Some(IconName::EaseInOut),
                        label: String::new(),
                        tip: t!("SkeletalEditor.Sequence.Smooth").to_string(),
                        on: mode == Some(KeyInterpolation::CubicSpline),
                        run: |e, w, cx| set(e, KeyInterpolation::CubicSpline, w, cx),
                    },
                    Choice {
                        icon: Some(IconName::Square),
                        label: String::new(),
                        tip: t!("SkeletalEditor.Sequence.Hold").to_string(),
                        on: mode == Some(KeyInterpolation::Step),
                        run: |e, w, cx| set(e, KeyInterpolation::Step, w, cx),
                    },
                ],
                cx,
            ));
        }
        if !self.curves {
            out.push(choices(
                "filter",
                vec![
                    Choice {
                        icon: None,
                        label: t!("SkeletalEditor.Sequence.Keyed").to_string(),
                        tip: t!("SkeletalEditor.Sequence.EveryBoneWithKeys").to_string(),
                        on: !self.only_selected,
                        run: |e: &mut Self, _, _| e.only_selected = false,
                    },
                    Choice {
                        icon: None,
                        label: t!("SkeletalEditor.Sequence.Selected").to_string(),
                        tip: t!("SkeletalEditor.Sequence.OnlyTheSelectedBone").to_string(),
                        on: self.only_selected,
                        run: |e, _, _| e.only_selected = true,
                    },
                ],
                cx,
            ));
        }
        out.push(choices(
            "view",
            vec![
                Choice {
                    icon: Some(IconName::Keyframes),
                    label: t!("SkeletalEditor.Sequence.Keys").to_string(),
                    tip: String::new(),
                    on: !self.curves,
                    run: |e: &mut Self, _, _| e.curves = false,
                },
                Choice {
                    icon: Some(IconName::EaseInOut),
                    label: t!("SkeletalEditor.Sequence.Curves").to_string(),
                    tip: String::new(),
                    on: self.curves,
                    run: |e, _, _| e.curves = true,
                },
            ],
            cx,
        ));
        out.push(
            tool(
                "fit",
                IconName::ScaleFrameEnlarge,
                t!("SkeletalEditor.Sequence.FitTheWholeClip").to_string(),
                cx,
                |e, _, _| e.lanes.fit(),
            )
            .into_any_element(),
        );
        out
    }
}

fn tool_button(id: String, icon: IconName, tip: String) -> Button {
    Button::new(SharedString::from(id))
        .icon(icon)
        .ghost()
        .xsmall()
        .tooltip(tip)
}

fn part_of(value: CurveValue, part: usize) -> f32 {
    match value {
        CurveValue::Float(v) => v,
        CurveValue::Vector(v) => v.to_array()[part.min(2)],
    }
}

fn with_part(value: CurveValue, part: usize, to: f32) -> CurveValue {
    match value {
        CurveValue::Float(_) => CurveValue::Float(to),
        CurveValue::Vector(mut v) => {
            match part {
                0 => v.x = to,
                1 => v.y = to,
                _ => v.z = to,
            }
            CurveValue::Vector(v)
        }
    }
}

/// The values a curve's lane spans: at least zero to one.
fn curve_range(curve: &skeletal_assets::curves::AnimationCurve) -> (f32, f32) {
    let parts = if curve.is_vector() { 3 } else { 1 };
    (0..curve.len())
        .filter_map(|i| curve.key(i))
        .flat_map(|k| (0..parts).map(move |p| part_of(k.2, p)))
        .fold((0.0, 1.0), |(lo, hi), v| (lo.min(v), hi.max(v)))
}

/// The clip with its root staying where it starts.
fn on_the_spot(model: &SequenceModel) -> AnimationClip {
    let mut clip = model.clip().clone();
    let source = model.asset().features.root_motion.source_bone.clone();
    let root = source.or_else(|| {
        let root = model.skeleton.bones.iter().find(|b| b.parent.is_none());
        root.map(|b| b.id.clone())
    });
    if let Some(track) = root.and_then(|r| clip.track_mut(&r)) {
        let from = track.keyframes.first().map(|k| k.transform.translation);
        for key in &mut track.keyframes {
            if let Some(from) = from {
                key.transform.translation.x = from.x;
                key.transform.translation.z = from.z;
            }
            for tangent in [&mut key.in_tangent, &mut key.out_tangent] {
                tangent.translation[0] = 0.0;
                tangent.translation[2] = 0.0;
            }
        }
    }
    clip
}

impl Events for SequenceEditor {
    fn notifies(&self) -> &[AnimationNotify] {
        &self.model.asset().features.notifies
    }
    fn states(&self) -> &[AnimationNotifyState] {
        &self.model.asset().features.notify_states
    }
    fn schemas(&self) -> &[NotifyPayloadSchema] {
        &self.model.asset().features.notify_schemas
    }
    fn event_selection(&self) -> &AnimSelection {
        &self.model.selection
    }
    fn select_event(&mut self, id: &str) {
        self.model.select_event(id);
    }
    fn lanes_ref(&self) -> &Lanes {
        &self.lanes
    }
    fn grab(&mut self) -> &mut f32 {
        &mut self.grab
    }
    fn change_events<R>(
        model: &mut SequenceModel,
        label: &str,
        gesture: Option<&str>,
        edit: impl FnOnce(&mut NotifyView<'_>, f32) -> (bool, R),
    ) -> R {
        model.notify_edit(label, gesture, edit)
    }
}

impl Studio for SequenceEditor {
    type Model = SequenceModel;
    const KIND: Kind = Kind {
        title: "SkeletalEditor.Sequence.Sequence",
        icon: IconName::Movie,
        left: "SkeletalEditor.Sequence.Bones",
        center: "SkeletalEditor.Sequence.Viewport",
        bottom: Some(("SkeletalEditor.Sequence.Timeline", 316.0)),
        assets: true,
    };

    fn unloaded(&self) -> Option<&Unloaded> {
        self.unloaded.as_ref()
    }

    fn model(&self) -> &SequenceModel {
        &self.model
    }
    fn model_mut(&mut self) -> &mut SequenceModel {
        &mut self.model
    }
    fn shell(&self) -> &Shell<Self> {
        &self.shell
    }
    fn shell_mut(&mut self) -> &mut Shell<Self> {
        &mut self.shell
    }

    fn left(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let rows = bones::rows(&self.model.skeleton, &self.shut, &self.shell.query(cx));
        let spec = TreeSpec {
            selected: self.model.bone().map(str::to_string),
            pick: |e: &mut Self, bone, _, _, _| e.model.select_bone(&bone),
            fold: |e| &mut e.shut,
            trail: Some(std::rc::Rc::new(|e: &Self, bone: &str, cx: &App| {
                let n = e.model.clip().track(bone)?.keyframes.len();
                Some(
                    div()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("\u{25c6} {n}"))
                        .into_any_element(),
                )
            })),
            menu: None,
        };
        let search = self.shell.search.clone();
        v_flex()
            .size_full()
            .children(search.map(|s| fields::search_box(&s, cx)))
            .child(div().flex_1().min_h_0().child(bones::tree(rows, spec, cx)))
            .into_any_element()
    }

    fn center(&mut self, _: &mut Window, _: &mut Context<Self>) -> AnyElement {
        self.stage.clone().into_any_element()
    }

    fn right(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let ui = Ui::new(self, cx);
        let rows = events::properties(self, &ui, cx).unwrap_or_else(|| {
            match self.model.selection.clone() {
                AnimSelection::Bone { id } => self.bone_properties(&id, &ui, cx),
                AnimSelection::Curve { id } => self.curve_properties(&id, &ui, cx),
                _ => self.clip_properties(&ui, cx),
            }
        });
        v_flex()
            .id("sequence-properties")
            .size_full()
            .overflow_y_scroll()
            .children(rows)
            .into_any_element()
    }

    fn bottom(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let tools = self.time_tools(cx);
        v_flex()
            .size_full()
            .child(transport(self, tools, cx))
            .child(div().flex_1().min_h_0().child(self.time.clone()))
            .into_any_element()
    }

    fn span(&self) -> (f32, f32) {
        (self.model.length(), self.model.fps())
    }
    fn tick(&mut self, _: f32, _: &mut Window, _: &mut Context<Self>) {
        self.pose();
    }

    fn menu(&self, menu: PopupMenu, me: WeakEntity<Self>) -> PopupMenu {
        menu.item(entry(
            &me,
            t!("SkeletalEditor.Sequence.CopyKeys").to_string(),
            |e, _, _| {
                e.model.copy();
            },
        ))
        .item(entry(
            &me,
            t!("SkeletalEditor.Sequence.PasteAtThePlayhead").to_string(),
            |e, w, cx| {
                let t = e.shell.clock.t;
                edit(e, w, cx, |m| m.paste(t));
            },
        ))
        .item(entry(
            &me,
            t!("SkeletalEditor.Sequence.SelectAllKeys").to_string(),
            |e, _, _| e.model.select_all(),
        ))
        .item(entry(
            &me,
            t!("SkeletalEditor.Sequence.Delete").to_string(),
            |e, w, cx| e.delete(w, cx),
        ))
        .separator()
        .item(entry(
            &me,
            t!("SkeletalEditor.Sequence.AddNotifyAtThePlayhead").to_string(),
            |e, w, cx| events::add(e, false, e.shell.clock.t, w, cx),
        ))
        .item(entry(
            &me,
            t!("SkeletalEditor.Sequence.AddNotifyStateAtThePlayhead").to_string(),
            |e, w, cx| events::add(e, true, e.shell.clock.t, w, cx),
        ))
        .item(entry(
            &me,
            t!("SkeletalEditor.Sequence.AddCurve").to_string(),
            |e, w, cx| {
                edit(e, w, cx, |m| {
                    m.add_curve();
                    Ok(())
                });
            },
        ))
        .separator()
        .item(entry(
            &me,
            t!("SkeletalEditor.Sequence.MirrorLeftAndRight").to_string(),
            |e, w, cx| {
                edit(e, w, cx, |m| {
                    m.mirror();
                    Ok(())
                });
            },
        ))
        .item(entry(
            &me,
            t!("SkeletalEditor.Sequence.SmoothEveryKey").to_string(),
            |e, w, cx| {
                edit(e, w, cx, |m| {
                    m.smooth(None);
                    Ok(())
                });
            },
        ))
        .item(entry(
            &me,
            t!("SkeletalEditor.Sequence.ClipSettings").to_string(),
            |e, _, _| {
                e.model.selection = AnimSelection::None;
            },
        ))
    }

    fn hints(&self) -> Vec<(&'static str, &'static str)> {
        vec![
            (
                "SkeletalEditor.Sequence.Drag",
                "SkeletalEditor.Sequence.Scrub",
            ),
            (
                "SkeletalEditor.Sequence.DoubleClickLane",
                "SkeletalEditor.Sequence.Add",
            ),
            (
                "SkeletalEditor.Sequence.K",
                "SkeletalEditor.Sequence.KeyBone",
            ),
            (
                "SkeletalEditor.Sequence.CtrlWheel",
                "SkeletalEditor.Sequence.Zoom",
            ),
            (
                "SkeletalEditor.Sequence.Del",
                "SkeletalEditor.Sequence.Delete2",
            ),
        ]
    }

    fn key(&mut self, key: &Keystroke, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let t = self.shell.clock.t;
        match (key.modifiers.secondary(), key.key.as_str()) {
            (false, "k") => self.add_key(window, cx),
            (true, "c") => {
                self.model.copy();
            }
            (true, "x") => {
                self.model.copy();
                self.delete(window, cx);
            }
            (true, "v") => {
                edit(self, window, cx, |m| m.paste(t));
            }
            (true, "a") => self.model.select_all(),
            (true, "left") => self.jump(false),
            (true, "right") => self.jump(true),
            _ => return false,
        }
        true
    }

    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        edit(self, window, cx, |m| {
            m.delete_selected();
            Ok(())
        });
    }

    fn select_location(&mut self, at: &str, _: &mut Window, _: &mut Context<Self>) {
        let f = &self.model.asset().features;
        let event =
            f.notifies.iter().any(|n| n.id == at) || f.notify_states.iter().any(|n| n.id == at);
        if event {
            self.model.select_event(at);
        } else if self.model.clip().track(at).is_some() || self.model.skeleton.bone(at).is_some() {
            self.model.select_bone(at);
        }
    }

    fn after_change(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.model.prune();
        let length = self.model.length();
        let t = self.shell.clock.t;
        self.shell.clock.seek(t, length);
        self.follow_rig(cx);
        self.pose();
    }

    fn skeleton(&self) -> Option<String> {
        self.model
            .asset()
            .skeleton
            .as_ref()
            .map(|s| s.as_str().to_string())
    }
}
