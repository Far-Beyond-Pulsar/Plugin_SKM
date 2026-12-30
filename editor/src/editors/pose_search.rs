//! Pose Search: ask what the game would pick here, and see why. The question
//! is on the left, the answer stands in the viewport as a ghost, and every
//! clip is a lane of cost over time.

use rust_i18n::t;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use gpui::prelude::FluentBuilder;
use gpui::*;
use plugin_editor_api::PluginError;
use pulsar_reflection::{
    AnimationSequenceAssetKind, AssetKind, AssetRef, BlendSpaceAssetKind, SkeletonAssetKind,
};
use skeletal_assets::diagnostics::Diagnostic;
use skeletal_assets::pose_db::{ChannelKind, Normalization, PoseSource, TimeRange};
use skeletal_assets::runtime::clip::CompiledClip;
use skeletal_assets::runtime::graph::compile::{compile_pose_db, AssetSource};
use skeletal_assets::runtime::graph::CompiledPoseDb;
use skeletal_assets::runtime::pose::Pose;
use skeletal_assets::runtime::posesearch::{DesiredTrajectory, FrameFeatures};
use ui::button::{Button, ButtonVariants};
use ui::menu::{DropdownMenu, PopupMenu};
use ui::{h_flex, v_flex, ActiveTheme, Icon, IconName, Sizable, StyledExt};

use crate::anim_editors::graph_preview::ProjectAssets;
use crate::anim_editors::ik_rig_model::words;
use crate::anim_editors::pose_db_model::{bone_of, PoseDbModel};
use crate::anim_editors::refs::ProjectRefIndex;
use crate::anim_editors::selection::AnimSelection;
use crate::anim_editors::skin_preview::world_of;
use crate::anim_editors::store::FsStore;
use crate::core::{Skeleton, Vec3};
use crate::studio::assets;
use crate::studio::clock::{transport, LiveView};
use crate::studio::fields::{self, Item, Num, Ui, NUM};
use crate::studio::rig::{self, RigSlot};
use crate::studio::shell::{edit, entry, open_asset, used_by, Kind, Shell, Studio};
use crate::studio::stage::{Actor, Scene, Stage, StageSpec, World};
use crate::studio::surface::{
    alpha, hex, mix, to_hsla, Align, AssetDrag, Canvas2d, CanvasSpec, Ev, HitKey, Painter, Pointer,
    Pt, Rgba4, ORANGE,
};
use ui::timeline::{LaneEv, Lanes, Row, RULER};

/// What each channel is drawn in, in the order they are listed.
const COLORS: [u32; 8] = [
    0x3b82f6, 0x22c55e, 0xf97316, 0xa78bfa, 0xeab308, 0x06b6d4, 0xf472b6, 0x94a3b8,
];
const INTERVALS: [(&str, f32); 4] = [
    ("1/60 s", 1.0 / 60.0),
    ("1/30 s", 1.0 / 30.0),
    ("1/15 s", 1.0 / 15.0),
    ("1/10 s", 0.1),
];
const SHOWN: usize = 5;

fn color(channel: usize) -> Rgba4 {
    hex(COLORS[channel % COLORS.len()])
}

/// An index being built.
#[derive(Default)]
struct Job {
    done: AtomicUsize,
    of: AtomicUsize,
    stop: AtomicBool,
}

/// One clip as it is searched, or a source that is not.
struct Lane {
    source: String,
    name: String,
    duration: f32,
    /// Its clip in the index and its poses there.
    poses: Option<(usize, Range<usize>)>,
}

struct Question {
    id: String,
    clip: CompiledClip,
    looping: bool,
}

#[derive(Default)]
struct Answer {
    costs: Vec<f32>,
    low: f32,
    high: f32,
    /// Poses of the best matches, best first.
    top: Vec<usize>,
    query: Vec<f32>,
}

#[derive(Clone, Copy, PartialEq)]
enum Shown {
    Match(usize),
    /// A pose picked in its lane.
    Pose(usize),
}

pub struct PoseSearchEditor {
    model: PoseDbModel,
    shell: Shell<Self>,
    rig: RigSlot,
    files: ProjectAssets,
    stage: Entity<Stage<Self>>,
    costs: Entity<Canvas2d<Self>>,
    matches: Entity<LiveView<Self>>,
    legend: Entity<LiveView<Self>>,
    state: Entity<LiveView<Self>>,
    lanes: Lanes,
    rows: Vec<Lane>,
    db: Option<CompiledPoseDb>,
    /// The settings the index was made with, or is being made with.
    indexed: Option<String>,
    job: Option<Arc<Job>>,
    question: Option<Question>,
    speed: f32,
    answer: Answer,
    shown: Shown,
    now: World,
    ghost: World,
    /// How fast the shown match moves over the ground.
    ghost_speed: f32,
    posed_at: f32,
}

studio_panel!(PoseSearchEditor, "pose-search-editor");

impl PoseSearchEditor {
    pub fn open(path: PathBuf, _: &mut Window, cx: &mut App) -> Result<Entity<Self>, PluginError> {
        let model = PoseDbModel::open(Arc::new(FsStore), &path)
            .map_err(|message| PluginError::Other { message })?;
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
            let costs = Canvas2d::new(
                &me,
                CanvasSpec {
                    id: "pose-costs",
                    base: Self::paint,
                    over: Self::paint_over,
                    event: Self::on_costs,
                    menu: Some(Self::costs_menu),
                    drop: Some(Self::on_drop),
                },
                cx,
            );
            let matches = LiveView::new(&me, Self::match_cards, cx);
            let legend = LiveView::new(&me, Self::who, cx);
            let state = LiveView::new(&me, Self::index_state, cx);
            let mut shell = Shell::new(&path, cx);
            shell.live(&stage);
            shell.live(&costs);
            shell.live(&matches);
            shell.live(&legend);
            shell.live(&state);
            let files = ProjectAssets::new(&shell.root);
            let mut this = Self {
                model,
                shell,
                rig: RigSlot::default(),
                files,
                stage,
                costs,
                matches,
                legend,
                state,
                lanes: Lanes::new(
                    || t!("SkeletalEditor.PoseSearch.CostLowIsBest").to_string(),
                    190.0,
                ),
                rows: Vec::new(),
                db: None,
                indexed: None,
                job: None,
                question: None,
                speed: 1.5,
                answer: Answer::default(),
                shown: Shown::Match(0),
                now: World::new(),
                ghost: World::new(),
                ghost_speed: 0.0,
                posed_at: 0.0,
            };
            this.lanes.snap = false;
            this.follow(cx);
            this
        }))
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        let skeleton = Studio::skeleton(self);
        rig::follow(self, |e| &mut e.rig, skeleton, None, Self::arrived, cx);
        self.index(cx);
        self.list();
        self.ask();
    }

    fn arrived(&mut self, cx: &mut Context<Self>) {
        self.model.skeleton = self.rig.rig.as_ref().map(|r| r.skeleton.clone());
        self.shell.recheck();
        self.indexed = None;
        self.db = None;
        let first = self.model.asset().sources.iter().filter(|s| s.enabled);
        let mut clips = first.filter_map(|s| match &s.source {
            PoseSource::Sequence { sequence } => Some(sequence.as_str().to_string()),
            _ => None,
        });
        let clip = clips.clone().nth(1).or_else(|| clips.next());
        self.question = None;
        if let Some(id) = clip.or_else(|| assets::sequences(self).first().map(|c| c.0.clone())) {
            self.set_question(&id);
        }
        self.follow(cx);
        if self.rig.fresh {
            self.stage.update(cx, |s, _| s.refit());
        }
    }

    fn set_question(&mut self, id: &str) {
        let Some((rig, asset)) = self.rig.rig.clone().zip(self.files.sequence(id)) else {
            return;
        };
        let sources = &self.model.asset().sources;
        let looping = sources.iter().any(|s| {
            s.looping
                && matches!(&s.source, PoseSource::Sequence { sequence } if sequence.as_str() == id)
        });
        let clip = CompiledClip::compile(&asset, &rig.runtime);
        let moved = clip.trajectory_between(&rig.runtime, 0.0, clip.duration as f64, false);
        let speed = moved.translation.length() / clip.duration.max(1e-3);
        if speed > 0.05 {
            self.speed = speed;
        }
        self.shell.clock.t = clip.duration * 0.3;
        self.shown = Shown::Match(0);
        self.question = Some(Question {
            id: id.to_string(),
            clip,
            looping,
        });
    }

    // ---- the index --------------------------------------------------------

    /// Bring the index in line with the settings. Weights apply at once, all
    /// else is built in the background while the last answer stays.
    fn index(&mut self, cx: &mut Context<Self>) {
        let wanted = self.model.asset().settings_hash();
        if self.indexed.as_ref() == Some(&wanted) {
            if let Some(db) = &mut self.db {
                db.index.reweigh(self.model.asset(), &mut db.clips);
            }
            return;
        }
        let Some(rig) = self
            .rig
            .rig
            .clone()
            .filter(|_| !self.model.doc.in_gesture())
        else {
            return;
        };
        self.indexed = Some(wanted);
        if let Some(old) = self.job.take() {
            old.stop.store(true, Ordering::Relaxed);
        }
        let job = Arc::new(Job::default());
        self.job = Some(job.clone());
        let asset = self.model.asset().clone();
        let runtime = rig.runtime.clone();
        // Read again: a clip may have changed since the last time.
        self.files = ProjectAssets::new(&self.shell.root);
        let files = ProjectAssets::new(&self.shell.root);
        cx.spawn(async move |me, cx| {
            let seen = job.clone();
            let work = cx.background_executor().spawn(async move {
                compile_pose_db(&files, &asset, &runtime, &mut |done, of| {
                    seen.done.store(done, Ordering::Relaxed);
                    seen.of.store(of, Ordering::Relaxed);
                    !seen.stop.load(Ordering::Relaxed)
                })
            });
            let (db, found) = work.await;
            let _ = me.update(cx, |e, cx| e.built(&job, db, found, cx));
        })
        .detach();
    }

    fn built(
        &mut self,
        job: &Arc<Job>,
        db: Option<CompiledPoseDb>,
        found: Vec<Diagnostic>,
        cx: &mut Context<Self>,
    ) {
        // A later change started another one.
        if !self.job.as_ref().is_some_and(|j| Arc::ptr_eq(j, job)) {
            return;
        }
        self.job = None;
        self.db = db;
        self.model.found = found;
        self.shell.recheck();
        self.index(cx);
        self.list();
        self.ask();
        cx.notify();
    }

    fn source_name(&self, source: &PoseSource) -> String {
        match source {
            PoseSource::Sequence { sequence } => {
                let clip = self.files.sequence(sequence.as_str());
                clip.map_or(
                    t!("SkeletalEditor.PoseSearch.MissingClip").to_string(),
                    |c| c.clip.name.clone(),
                )
            }
            PoseSource::BlendSpace { blend_space } => {
                let space = self.files.blend_space(blend_space.as_str());
                space.map_or(
                    t!("SkeletalEditor.PoseSearch.MissingBlendSpace").to_string(),
                    |s| s.name.clone(),
                )
            }
        }
    }

    /// The lanes: what is in the index, then what is not.
    fn list(&mut self) {
        let mut rows = Vec::new();
        for source in &self.model.asset().sources {
            let name = self.source_name(&source.source);
            let before = rows.len();
            if let Some(db) = self.db.as_ref().filter(|_| source.enabled) {
                for (i, clip) in db.clips.iter().enumerate() {
                    if clip.source_id.split(['/', '~']).next() != Some(&source.id) {
                        continue;
                    }
                    // Poses are in the order of their clips.
                    let first = db.index.entries.partition_point(|e| (e.clip as usize) < i);
                    let last = db.index.entries.partition_point(|e| (e.clip as usize) <= i);
                    let mut name = name.clone();
                    if let Some((_, sample)) = clip.source_id.split_once('/') {
                        let sample = sample.trim_end_matches("~mirrored");
                        let clip = self.sample_name(&source.source, sample).unwrap_or_default();
                        name = format!("{name}: {clip}");
                    }
                    if clip.mirrored {
                        name.push_str(" (mirrored)");
                    }
                    rows.push(Lane {
                        source: source.id.clone(),
                        name,
                        duration: clip.clip.duration,
                        poses: Some((i, first..last)),
                    });
                }
            }
            if rows.len() == before {
                rows.push(Lane {
                    source: source.id.clone(),
                    name,
                    duration: 0.0,
                    poses: None,
                });
            }
        }
        self.rows = rows;
        let poses = self.db.as_ref().map_or(0, |db| db.index.entries.len());
        if matches!(self.shown, Shown::Pose(i) if i >= poses) {
            self.shown = Shown::Match(0);
        }
    }

    fn sample_name(&self, source: &PoseSource, sample: &str) -> Option<String> {
        let PoseSource::BlendSpace { blend_space } = source else {
            return None;
        };
        let space = self.files.blend_space(blend_space.as_str())?;
        let sample = space.samples.iter().find(|s| s.id == sample)?;
        let clip = self.files.sequence(sample.sequence.as_ref()?.as_str())?;
        Some(clip.clip.name.clone())
    }

    // ---- the answer -------------------------------------------------------

    /// Ask again. Costs one pass over the indexed poses.
    fn ask(&mut self) {
        self.posed_at = self.shell.clock.t;
        self.answer.top.clear();
        let (Some(rig), Some(q)) = (self.rig.rig.clone(), &self.question) else {
            (self.now, self.ghost) = Default::default();
            return;
        };
        let t = self.posed_at.min(q.clip.duration);
        let sample = |t: f32| {
            let mut pose = q.clip.sample(&rig.runtime, t);
            q.clip.remove_root_motion(&rig.runtime, &mut pose.bones, t);
            pose
        };
        let pose = sample(t);
        self.now = world_of(&rig, &pose);
        let Some(db) = &self.db else {
            self.ghost = World::new();
            return;
        };
        let dt = 1.0 / 30.0;
        let past = if t >= dt || !q.looping {
            (t - dt).max(0.0)
        } else {
            t - dt + q.clip.duration
        };
        let step = if t >= dt || q.looping {
            dt
        } else {
            t.max(1e-3)
        };
        let phase = t / q.clip.duration.max(1e-3);
        let frame = FrameFeatures::from_pose(&rig.runtime, &pose, Some(&sample(past)), step, phase);
        let want = DesiredTrajectory::from_array([0.0, 0.0, self.speed]);
        let a = &mut self.answer;
        a.query = db
            .index
            .query_vector(&db.asset, &rig.runtime, &frame, &want);
        db.index.costs(&db.clips, &a.query, &mut a.costs);
        a.low = a.costs.iter().copied().fold(f32::INFINITY, f32::min);
        a.high = a.costs.iter().copied().fold(0.0, f32::max);
        // Neighbours of a match say the same thing again.
        let entries = &db.index.entries;
        for _ in 0..SHOWN {
            let best = (0..entries.len())
                .filter(|&i| {
                    a.top.iter().all(|&t| {
                        entries[t].clip != entries[i].clip
                            || (entries[t].time - entries[i].time).abs() > 0.09
                    })
                })
                .min_by(|&x, &y| a.costs[x].total_cmp(&a.costs[y]));
            let Some(best) = best else { break };
            a.top.push(best);
        }
        self.pose_ghost();
    }

    fn shown_pose(&self) -> Option<usize> {
        match self.shown {
            Shown::Match(k) => self.answer.top.get(k).or(self.answer.top.first()).copied(),
            Shown::Pose(i) => Some(i),
        }
    }

    fn pose_ghost(&mut self) {
        let (Some(rig), Some(db), Some(i)) = (&self.rig.rig, &self.db, self.shown_pose()) else {
            self.ghost = World::new();
            return;
        };
        let entry = db.index.entries[i];
        let c = &db.clips[entry.clip as usize];
        let mut pose: Pose = c.clip.sample(&rig.runtime, entry.time);
        c.clip
            .remove_root_motion(&rig.runtime, &mut pose.bones, entry.time);
        if let Some(mirror) = db.mirror.as_ref().filter(|_| c.mirrored) {
            pose = mirror.mirror(&rig.runtime, &pose);
        }
        self.ghost = world_of(rig, &pose);
        let length = c.clip.duration as f64;
        let moved = c.clip.trajectory_between(&rig.runtime, 0.0, length, false);
        self.ghost_speed = moved.translation.length() / c.clip.duration.max(1e-3);
    }

    fn show(&mut self, shown: Shown) {
        self.shown = shown;
        self.pose_ghost();
    }

    /// Where an indexed pose comes from, in words.
    fn pose_name(&self, pose: usize) -> String {
        let Some(db) = &self.db else {
            return String::new();
        };
        let entry = db.index.entries[pose];
        let clip = entry.clip as usize;
        let row = self
            .rows
            .iter()
            .find(|r| r.poses.as_ref().is_some_and(|p| p.0 == clip));
        format!("{} at {:.2} s", row.map_or("?", |r| &r.name), entry.time)
    }

    fn scene(&self) -> Scene<'_> {
        let mut scene = Scene::default();
        let Some(rig) = &self.rig.rig else {
            scene.message = self.rig.message();
            return scene;
        };
        if self.now.is_empty() {
            scene.message = Some(t!("SkeletalEditor.PoseSearch.PickAClipOnTheLeft").to_string());
            return scene;
        }
        let actor = |world| {
            let mut actor = Actor::new(&rig.skeleton, world);
            actor.mesh = rig.mesh.as_ref();
            actor.pickable = false;
            actor.bones = false;
            actor
        };
        scene.actors.push(actor(&self.now));
        let mut arrows = vec![(self.speed, 0.0, hex(0xfafafa))];
        if !self.ghost.is_empty() {
            let mut ghost = actor(&self.ghost);
            ghost.color = Some(alpha(hex(ORANGE), 0.42));
            scene.actors.push(ghost);
            arrows.push((self.ghost_speed, 0.06, hex(ORANGE)));
        }
        // How far each gets in half a second.
        for (speed, x, color) in arrows {
            let far = speed * 0.5;
            if far > 0.02 {
                let at = |dx: f32, z: f32| Vec3::new(x + dx, 0.01, z);
                scene.lines.push((at(0.0, 0.0), at(0.0, far), 3.0, color));
                let back = (far - 0.09).max(0.0);
                scene
                    .lines
                    .push((at(-0.05, back), at(0.0, far), 3.0, color));
                scene.lines.push((at(0.05, back), at(0.0, far), 3.0, color));
            }
        }
        scene
    }

    // ---- the lanes --------------------------------------------------------

    fn picked_source(&self) -> Option<&str> {
        match &self.model.selection {
            AnimSelection::PoseSource { id } => Some(id),
            _ => None,
        }
    }

    fn span_of_lanes(&self) -> f32 {
        self.rows.iter().map(|r| r.duration).fold(0.25, f32::max)
    }

    fn paint(&mut self, p: &mut Painter) {
        let count = self.rows.len().max(1) as f32;
        let height = ((p.h - RULER) / count).clamp(44.0, 74.0);
        let picked = self.picked_source();
        let best = |lane: &Lane| {
            let poses = lane.poses.as_ref()?.1.clone();
            let costs = self.answer.costs.get(poses)?;
            costs.iter().copied().min_by(f32::total_cmp)
        };
        let rows: Vec<Row> = self
            .rows
            .iter()
            .enumerate()
            .map(|(i, lane)| {
                Row::new(i as u32, lane.name.clone(), height)
                    .selected(picked == Some(&lane.source))
                    .dim(lane.poses.is_none())
            })
            .collect();
        let bests: Vec<String> = self
            .rows
            .iter()
            .map(|r| match (best(r), &r.poses) {
                (Some(cost), _) => t!(
                    "SkeletalEditor.PoseSearch.BestCost",
                    cost = format!("{:.2}", cost)
                )
                .to_string(),
                (None, Some(_)) => String::new(),
                (None, None) if self.job.is_some() => {
                    t!("SkeletalEditor.PoseSearch.Indexing").to_string()
                }
                (None, None) => t!("SkeletalEditor.PoseSearch.NotSearched").to_string(),
            })
            .collect();
        let mut lanes = self.lanes.clone();
        let mut places = Vec::with_capacity(rows.len());
        let this = &*self;
        lanes.paint(p, this.span_of_lanes(), 30.0, &rows, |p, l, i, y, h| {
            places.push((i, y, h));
            this.paint_lane(p, l, i, y, h);
        });
        for (i, y, h) in places {
            let dim = p.look.dim;
            p.clipped(0.0, RULER, lanes.gutter, p.h - RULER, |p| {
                p.label(
                    bests[i].clone(),
                    (12.0, y + h * 0.5 + 15.0),
                    11.0,
                    dim,
                    false,
                    Align::Left,
                    None,
                );
            });
        }
        self.lanes = lanes;
    }

    fn paint_lane(&self, p: &mut Painter, l: &Lanes, i: usize, y: f32, h: f32) {
        let look = p.look;
        let lane = &self.rows[i];
        let (Some(db), Some((_, poses))) = (&self.db, &lane.poses) else {
            return;
        };
        let (x0, x1) = (l.x(0.0), l.x(lane.duration));
        p.card(
            x0,
            y + 5.0,
            x1 - x0,
            h - 10.0,
            3.0,
            alpha(look.bg, 0.6),
            look.border,
            1.0,
        );
        p.hit(
            HitKey::new("cost", i as u32, 0),
            x0,
            y + 5.0,
            x1 - x0,
            h - 10.0,
            CursorStyle::Crosshair,
        );
        let base = y + h - 8.0;
        let step = self
            .db
            .as_ref()
            .map_or(0.03, |db| db.asset.sampling.interval)
            * l.pps;
        let (low, span) = (
            self.answer.low,
            (self.answer.high - self.answer.low).max(1e-6),
        );
        let bar = |p: &mut Painter, x: f32, w: f32, cost: f32| {
            let k = ((cost - low) / span).clamp(0.0, 1.0).sqrt();
            let color = mix(look.green, mix(look.red, look.bg, 0.3), k);
            let tall = 3.0 + k * (h - 20.0);
            p.fill(x, base - tall, w, tall, color);
        };
        // More poses than pixels: a column shows the best of its own.
        let wide = step.max(1.0);
        let mut column: Option<(f32, f32)> = None;
        for pose in poses.clone() {
            let Some(&cost) = self.answer.costs.get(pose) else {
                break;
            };
            let x = l.x(db.index.entries[pose].time);
            if step >= 1.0 {
                bar(p, x + 0.5, (wide - 1.0).max(1.0), cost);
                continue;
            }
            match &mut column {
                Some((at, best)) if x - *at < 1.0 => *best = best.min(cost),
                _ => {
                    if let Some((at, best)) = column {
                        bar(p, at, 1.0, best);
                    }
                    column = Some((x, cost));
                }
            }
        }
        if let Some((at, best)) = column {
            bar(p, at, 1.0, best);
        }
        let cut = self
            .model
            .source(&lane.source)
            .map_or(&[][..], |s| &s.exclusions);
        for (j, range) in cut.iter().enumerate() {
            let (a, b) = (l.x(range.start), l.x(range.end.min(lane.duration)));
            p.fill(a, y + 5.0, b - a, h - 10.0, alpha(look.dim, 0.35));
            for (side, x) in [a, b].into_iter().enumerate() {
                let key = HitKey::new("cut", i as u32, (j * 2 + side) as u32);
                p.line((x, y + 5.0), (x, y + h - 5.0), look.fg, 1.5);
                p.hit(
                    key,
                    x - 5.0,
                    y + 5.0,
                    10.0,
                    h - 10.0,
                    CursorStyle::ResizeLeftRight,
                );
                p.tip(t!("SkeletalEditor.PoseSearch.LeftOutOfTheSearchDrag").to_string());
            }
        }
        for (k, &pose) in self.answer.top.iter().enumerate() {
            if !poses.contains(&pose) {
                continue;
            }
            let on = self.shown == Shown::Match(k);
            let x = l.x(db.index.entries[pose].time) + step * 0.5;
            let color = if on {
                look.fg
            } else {
                mix(look.dim, look.fg, 0.4)
            };
            p.line((x, y + 5.0), (x, base), color, if on { 2.0 } else { 1.0 });
            let fill = if on { look.fg } else { look.raised };
            p.round(x - 9.0, y + 4.0, 18.0, 16.0, 4.0, fill);
            let text = if on { look.bg } else { look.fg };
            p.label(
                (k + 1).to_string(),
                (x, y + 12.0),
                11.0,
                text,
                true,
                Align::Center,
                None,
            );
            p.hit(
                HitKey::new("match", k as u32, 0),
                x - 10.0,
                y + 3.0,
                20.0,
                18.0,
                CursorStyle::PointingHand,
            );
            p.tip(t!("SkeletalEditor.PoseSearch.MatchK", k = k + 1).to_string());
        }
        if let Shown::Pose(pose) = self.shown {
            if poses.contains(&pose) {
                let x = l.x(db.index.entries[pose].time) + step * 0.5;
                p.line((x, y), (x, y + h), look.orange, 2.0);
            }
        }
    }

    fn paint_over(&mut self, _: &mut Painter) {}

    fn pose_at(&self, lane: usize, x: f32) -> Option<usize> {
        let poses = self.rows.get(lane)?.poses.as_ref()?.1.clone();
        let db = self.db.as_ref()?;
        let t = self.lanes.t(x);
        poses.min_by(|&a, &b| {
            let far = |i: usize| (db.index.entries[i].time - t).abs();
            far(a).total_cmp(&far(b))
        })
    }

    fn on_costs(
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
        match (key.kind, ev) {
            ("cost", Ev::Down | Ev::Drag) => {
                if let Some(pose) = self.pose_at(key.a as usize, e.at.0) {
                    self.show(Shown::Pose(pose));
                }
            }
            ("match", Ev::Down) => self.show(Shown::Match(key.a as usize)),
            ("cut", Ev::Drag) => {
                let Some(lane) = self.rows.get(key.a as usize) else {
                    return;
                };
                let (id, end) = (lane.source.clone(), lane.duration);
                let t = self.lanes.t(e.at.0).clamp(0.0, end);
                let (j, last) = ((key.b / 2) as usize, key.b % 2 == 1);
                edit(self, window, cx, |m| {
                    m.edit_source(&id, "SkeletalEditor.PoseSearch.LeaveOut", |s| {
                        // Kept apart from the next one, or they would join under the pointer.
                        let near = |r: Option<&TimeRange>, f: fn(&TimeRange) -> f32| r.map(f);
                        let low = j
                            .checked_sub(1)
                            .and_then(|i| near(s.exclusions.get(i), |r| r.end));
                        let high = near(s.exclusions.get(j + 1), |r| r.start);
                        if let Some(r) = s.exclusions.get_mut(j) {
                            if last {
                                r.end = t.clamp(r.start + 0.01, high.unwrap_or(end) - 0.001);
                            } else {
                                r.start = t.clamp(low.map_or(0.0, |l| l + 0.001), r.end - 0.01);
                            }
                        }
                    })
                });
            }
            ("cut", Ev::Drop) => {
                self.model.doc.end_gesture();
                self.index(cx);
            }
            _ => match self.lanes.event(key, ev, e) {
                Some(LaneEv::Pick(i) | LaneEv::Empty(i)) => {
                    if let Some(lane) = self.rows.get(i as usize) {
                        let id = lane.source.clone();
                        self.model.selection = AnimSelection::PoseSource { id };
                    }
                }
                _ => return,
            },
        }
        cx.notify();
    }

    fn costs_menu(
        &mut self,
        key: HitKey,
        e: Pointer,
        menu: PopupMenu,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> PopupMenu {
        let me = cx.entity().downgrade();
        let Some(lane) = self
            .rows
            .get(key.a as usize)
            .filter(|_| matches!(key.kind, "cost" | "cut"))
        else {
            return menu;
        };
        let (id, t) = (
            lane.source.clone(),
            self.lanes.t(e.at.0).clamp(0.0, lane.duration),
        );
        if key.kind == "cut" {
            let j = (key.b / 2) as usize;
            return menu.item(entry(
                &me,
                t!("SkeletalEditor.PoseSearch.SearchThisPartAgain").to_string(),
                move |e: &mut Self, w, cx| {
                    edit(e, w, cx, |m| {
                        m.edit_source(&id, "SkeletalEditor.PoseSearch.SearchAgain", |s| {
                            if j < s.exclusions.len() {
                                s.exclusions.remove(j);
                            }
                        })
                    });
                },
            ));
        }
        let end = lane.duration;
        let cut = |label: String, start: f32, end: f32| {
            let id = id.clone();
            entry(&me, label, move |e: &mut Self, w, cx| {
                edit(e, w, cx, |m| {
                    m.edit_source(&id, "SkeletalEditor.PoseSearch.LeaveOut", |s| {
                        s.exclusions.push(TimeRange { start, end })
                    })
                });
            })
        };
        menu.item(cut(
            t!("SkeletalEditor.PoseSearch.LeaveOutEverythingBeforeHere").to_string(),
            0.0,
            t,
        ))
        .item(cut(
            t!("SkeletalEditor.PoseSearch.LeaveOutAroundHere").to_string(),
            t - 0.05,
            t + 0.05,
        ))
        .item(cut(
            t!("SkeletalEditor.PoseSearch.LeaveOutEverythingAfterHere").to_string(),
            t,
            end,
        ))
    }

    fn on_drop(
        &mut self,
        asset: &AssetDrag,
        _: Pt,
        done: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if done && asset.kind == AnimationSequenceAssetKind::KIND {
            self.add_clip(AnimationSequenceAssetKind::KIND, &asset.id, window, cx);
        }
    }

    fn add_clip(&mut self, kind: &str, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let source = if kind == BlendSpaceAssetKind::KIND {
            AssetRef::parse(id).map(|blend_space| PoseSource::BlendSpace { blend_space })
        } else {
            AssetRef::parse(id).map(|sequence| PoseSource::Sequence { sequence })
        };
        if let Some(source) = source {
            edit(self, window, cx, |m| m.add_source(source));
        }
    }

    // ---- live parts -------------------------------------------------------

    fn who(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let mut who = vec![(
            hex(0xb0b0b0),
            t!("SkeletalEditor.PoseSearch.Now").to_string(),
        )];
        if let Some(pose) = self.shown_pose() {
            who.push((hex(ORANGE), self.pose_name(pose)));
        }
        fields::legend(who, cx)
    }

    fn index_state(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (icon, color, text) = match (&self.job, &self.db) {
            (Some(job), _) => {
                let of = job.of.load(Ordering::Relaxed).max(1);
                let part = job.done.load(Ordering::Relaxed) * 100 / of;
                (
                    IconName::Refresh,
                    theme.blue,
                    t!("SkeletalEditor.PoseSearch.IndexingMin", min = part.min(100)).to_string(),
                )
            }
            (None, Some(db)) => {
                let text = t!(
                    "SkeletalEditor.PoseSearch.EntriesPosesIndexed",
                    entries = db.index.entries.len()
                )
                .to_string();
                (IconName::Check, theme.green, text)
            }
            (None, None) => (
                IconName::TriangleAlert,
                theme.yellow,
                t!("SkeletalEditor.PoseSearch.NothingIndexed").to_string(),
            ),
        };
        h_flex()
            .h(px(36.0))
            .px_2()
            .gap_1()
            .items_center()
            .text_xs()
            .child(Icon::new(icon).size(px(14.0)).text_color(color))
            .child(text)
            .into_any_element()
    }

    /// The best matches, each with what it costs channel by channel.
    fn match_cards(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let Some(db) = &self.db else {
            return div().into_any_element();
        };
        let mut list: Vec<(Shown, usize)> = Vec::new();
        if let Shown::Pose(pose) = self.shown {
            list.push((self.shown, pose));
        }
        list.extend(
            self.answer
                .top
                .iter()
                .enumerate()
                .map(|(k, &p)| (Shown::Match(k), p)),
        );
        let cost = |pose: usize| self.answer.costs.get(pose).copied().unwrap_or(0.0);
        let most = list.iter().map(|l| cost(l.1)).fold(0.01, f32::max);
        let cards: Vec<AnyElement> = list
            .iter()
            .enumerate()
            .map(|(i, &(shown, pose))| {
                let on = self.shown == shown;
                let (_, parts) = db.index.cost(pose, &self.answer.query);
                let bias = db.clips[db.index.entries[pose].clip as usize]
                    .cost_bias
                    .max(0.0);
                let parts = parts.into_iter().enumerate().map(|(c, v)| (color(c), v));
                let bars = parts
                    .chain([(hex(0x737373), bias)])
                    .map(|(color, v)| div().h_full().w(relative(v / most)).bg(to_hsla(color)));
                let label = match shown {
                    Shown::Match(k) => (k + 1).to_string(),
                    Shown::Pose(_) => t!("SkeletalEditor.PoseSearch.Picked").to_string(),
                };
                v_flex()
                    .id(("match", i))
                    .w_full()
                    .px_2()
                    .py_1p5()
                    .gap_1p5()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(if on { theme.blue } else { theme.border })
                    .bg(if on {
                        theme.list_active
                    } else {
                        theme.background
                    })
                    .cursor_pointer()
                    .hover(|s| s.border_color(theme.blue))
                    .on_click(cx.listener(move |e, _, _, cx| {
                        e.show(shown);
                        cx.notify();
                    }))
                    .child(
                        h_flex()
                            .gap_2()
                            .text_xs()
                            .child(div().font_semibold().child(label))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .child(self.pose_name(pose)),
                            )
                            .child(
                                div()
                                    .text_color(theme.muted_foreground)
                                    .child(format!("{:.2}", cost(pose))),
                            ),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .h(px(6.0))
                            .rounded(px(3.0))
                            .overflow_hidden()
                            .bg(theme.secondary)
                            .children(bars),
                    )
                    .into_any_element()
            })
            .collect();
        v_flex()
            .w_full()
            .gap_1p5()
            .children(cards)
            .into_any_element()
    }

    // ---- side panels ------------------------------------------------------

    fn title(&self, text: String, add: Option<AnyElement>, cx: &App) -> AnyElement {
        let theme = cx.theme();
        h_flex()
            .w_full()
            .h(px(30.0))
            .px_3()
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .child(div().flex_1().text_xs().font_semibold().child(text))
            .children(add)
            .into_any_element()
    }

    fn clip_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme().clone();
        let picked = self.picked_source();
        let sources = self.model.asset().sources.iter().enumerate();
        sources
            .map(|(i, s)| {
                let (id, eye) = (s.id.clone(), s.id.clone());
                let on = picked == Some(&s.id);
                let mut name = self.source_name(&s.source);
                if s.mirrored {
                    name.push_str(&t!("SkeletalEditor.PoseSearch.Mirrored"));
                }
                let (icon, tip) = if s.enabled {
                    (
                        IconName::Eye,
                        t!("SkeletalEditor.PoseSearch.LeaveOutOfTheSearch").to_string(),
                    )
                } else {
                    (
                        IconName::EyeOff,
                        t!("SkeletalEditor.PoseSearch.SearchIt").to_string(),
                    )
                };
                h_flex()
                    .id(("source", i))
                    .w_full()
                    .h(px(28.0))
                    .px_2()
                    .gap_2()
                    .items_center()
                    .text_xs()
                    .cursor_pointer()
                    .rounded(theme.radius)
                    .bg(if on {
                        theme.list_active
                    } else {
                        theme.transparent
                    })
                    .hover(|r| r.bg(theme.secondary))
                    .when(!s.enabled, |r| r.text_color(theme.muted_foreground))
                    .on_click(cx.listener(move |e, _, _, cx| {
                        e.model.selection = AnimSelection::PoseSource { id: id.clone() };
                        cx.notify();
                    }))
                    .child(
                        Icon::new(IconName::Movie)
                            .size(px(14.0))
                            .text_color(theme.muted_foreground),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .child(
                        Button::new(("source-eye", i))
                            .icon(icon)
                            .ghost()
                            .xsmall()
                            .tooltip(tip)
                            .on_click(cx.listener(move |e, _, w, cx| {
                                cx.stop_propagation();
                                edit(e, w, cx, |m| {
                                    m.edit_source(
                                        &eye,
                                        "SkeletalEditor.PoseSearch.SearchClip",
                                        |s| s.enabled ^= true,
                                    )
                                });
                            })),
                    )
                    .into_any_element()
            })
            .collect()
    }

    fn add_clip_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let me = cx.entity().downgrade();
        Button::new("add-source")
            .icon(IconName::Plus)
            .ghost()
            .xsmall()
            .tooltip(t!("SkeletalEditor.PoseSearch.SearchAnotherClip").to_string())
            .popup_menu(move |mut menu, _, cx| {
                let Some(e) = me.upgrade() else { return menu };
                for (title, kind) in [
                    (
                        "SkeletalEditor.PoseSearch.Clips",
                        AnimationSequenceAssetKind::KIND,
                    ),
                    (
                        "SkeletalEditor.PoseSearch.BlendSpaces",
                        BlendSpaceAssetKind::KIND,
                    ),
                ] {
                    menu = menu.label(t!(title).to_string());
                    for (id, name) in assets::of_kind(e.read(cx), kind) {
                        menu = menu.item(entry(&me, name, move |e, w, cx| {
                            e.add_clip(kind, &id, w, cx)
                        }));
                    }
                }
                menu
            })
            .into_any_element()
    }

    fn add_channel_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let me = cx.entity().downgrade();
        Button::new("add-channel")
            .icon(IconName::Plus)
            .ghost()
            .xsmall()
            .tooltip(t!("SkeletalEditor.PoseSearch.CompareSomethingElseToo").to_string())
            .popup_menu(move |menu, _, _| {
                type Make = fn(String) -> ChannelKind;
                let bones: [(&str, &str, Make); 3] = [
                    (
                        "SkeletalEditor.PoseSearch.WhereABoneIs",
                        "position",
                        |bone| ChannelKind::BonePosition { bone },
                    ),
                    (
                        "SkeletalEditor.PoseSearch.HowABoneMoves",
                        "movement",
                        |bone| ChannelKind::BoneVelocity { bone },
                    ),
                    (
                        "SkeletalEditor.PoseSearch.HowABoneIsTurned",
                        "rotation",
                        |bone| ChannelKind::BoneRotation { bone },
                    ),
                ];
                let mut menu = menu;
                for (label, what, make) in bones {
                    menu = menu.item(entry(
                        &me,
                        t!(label).to_string(),
                        move |e: &mut Self, w, cx| {
                            let bone = e.model.skeleton.as_ref().and_then(|s| {
                                let foot = s
                                    .bones
                                    .iter()
                                    .find(|b| b.name.to_lowercase().contains("foot"));
                                foot.or(s.bones.first())
                            });
                            let Some((id, name)) = bone.map(|b| (b.id.clone(), b.name.clone()))
                            else {
                                return;
                            };
                            edit(e, w, cx, |m| {
                                m.add_channel(&format!("{name} {what}"), make(id));
                                Ok(())
                            });
                        },
                    ));
                }
                let others: [(&str, &str, fn() -> ChannelKind); 3] = [
                    (
                        "SkeletalEditor.PoseSearch.ThePathAhead",
                        "Path ahead",
                        || ChannelKind::Trajectory {
                            offsets: vec![0.2, 0.5],
                            position: true,
                            facing: true,
                            velocity: false,
                        },
                    ),
                    (
                        "SkeletalEditor.PoseSearch.WhereItIsInItsCycle",
                        "Cycle position",
                        || ChannelKind::Phase,
                    ),
                    ("SkeletalEditor.PoseSearch.ACurve", "Curve", || {
                        ChannelKind::Curve {
                            curve: "Speed".into(),
                        }
                    }),
                ];
                for (label, name, make) in others {
                    menu = menu.item(entry(
                        &me,
                        t!(label).to_string(),
                        move |e: &mut Self, w, cx| {
                            edit(e, w, cx, |m| {
                                m.add_channel(name, make());
                                Ok(())
                            });
                        },
                    ));
                }
                menu
            })
            .into_any_element()
    }

    fn channel_rows(&self, ui: &Ui<Self>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme().clone();
        let picked = match self.model.selection {
            AnimSelection::PoseChannel { index } => Some(index),
            _ => None,
        };
        let channels = self.model.asset().channels.clone();
        channels
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let weight = ui.slider(
                    &format!("weight-{i}"),
                    c.weight,
                    Num::range(0.0, 4.0).step(0.02),
                    move |e, v, w, cx| {
                        edit(e, w, cx, |m| {
                            m.edit_channel(i, "SkeletalEditor.PoseSearch.Weight", |c| c.weight = v)
                        });
                    },
                    cx,
                );
                h_flex()
                    .w_full()
                    .h(px(28.0))
                    .px_2()
                    .gap_2()
                    .items_center()
                    .text_xs()
                    .rounded(theme.radius)
                    .bg(if picked == Some(i) {
                        theme.list_active
                    } else {
                        theme.transparent
                    })
                    .child(
                        h_flex()
                            .id(("channel", i))
                            .w(px(112.0))
                            .gap_2()
                            .items_center()
                            .cursor_pointer()
                            .hover(|s| s.text_color(theme.blue))
                            .on_click(cx.listener(move |e, _, _, cx| {
                                e.model.selection = AnimSelection::PoseChannel { index: i };
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .size(px(8.0))
                                    .flex_shrink_0()
                                    .rounded(px(2.0))
                                    .bg(to_hsla(color(i))),
                            )
                            .child(div().min_w_0().truncate().child(words(&c.name))),
                    )
                    .child(h_flex().flex_1().min_w_0().child(weight))
                    .into_any_element()
            })
            .collect()
    }

    fn source_properties(
        &self,
        id: &str,
        ui: &Ui<Self>,
        cx: &mut Context<Self>,
    ) -> Option<Vec<AnyElement>> {
        let s = self.model.source(id)?.clone();
        let (kind, asset, what) = match &s.source {
            PoseSource::Sequence { sequence } => (
                AnimationSequenceAssetKind::KIND,
                sequence.as_str().to_string(),
                t!("SkeletalEditor.PoseSearch.SearchedClip").to_string(),
            ),
            PoseSource::BlendSpace { blend_space } => (
                BlendSpaceAssetKind::KIND,
                blend_space.as_str().to_string(),
                t!("SkeletalEditor.PoseSearch.SearchedBlendSpace").to_string(),
            ),
        };
        let open = Button::new("open-source")
            .icon(IconName::OpenInWindow)
            .ghost()
            .xsmall()
            .tooltip(t!("SkeletalEditor.PoseSearch.OpenIt").to_string())
            .on_click(cx.listener(move |e, _, window, cx| {
                let index = ProjectRefIndex::new(&e.shell.root);
                if let Some(path) = index.locate_path(kind, &asset) {
                    open_asset(path, window, cx);
                }
            }))
            .into_any_element();
        type Flag = fn(&mut skeletal_assets::pose_db::PoseDbSource) -> &mut bool;
        let flag = |key: &str, now: bool, label: &'static str, field: Flag| {
            let id = id.to_string();
            ui.switch(key, now, move |e, on, w, cx| {
                edit(e, w, cx, |m| m.edit_source(&id, label, |s| *field(s) = on));
            })
        };
        let mirrored = flag(
            "source-mirror",
            s.mirrored,
            "SkeletalEditor.PoseSearch.MirrorClip",
            |s| &mut s.mirrored,
        );
        let looping = flag(
            "source-loop",
            s.looping,
            "SkeletalEditor.PoseSearch.LoopClip",
            |s| &mut s.looping,
        );
        let own = id.to_string();
        let avoid = ui.slider(
            "source-bias",
            s.cost_bias,
            Num::range(0.0, 3.0).step(0.01),
            move |e, v, w, cx| {
                edit(e, w, cx, |m| {
                    m.edit_source(&own, "SkeletalEditor.PoseSearch.AvoidClip", |s| {
                        s.cost_bias = v
                    })
                });
            },
            cx,
        );
        let own = id.to_string();
        let mut cut = vec![Button::new("cut-start")
            .icon(IconName::Plus)
            .label(t!("SkeletalEditor.PoseSearch.First01S").to_string())
            .outline()
            .xsmall()
            .on_click(cx.listener(move |e, _, w, cx| {
                let start = TimeRange {
                    start: 0.0,
                    end: 0.1,
                };
                edit(e, w, cx, |m| {
                    m.edit_source(&own, "SkeletalEditor.PoseSearch.LeaveOut", |s| {
                        s.exclusions.push(start)
                    })
                });
            }))
            .into_any_element()];
        if !s.exclusions.is_empty() {
            let own = id.to_string();
            cut.push(
                Button::new("cut-clear")
                    .label(t!("SkeletalEditor.PoseSearch.Clear").to_string())
                    .ghost()
                    .xsmall()
                    .on_click(cx.listener(move |e, _, w, cx| {
                        edit(e, w, cx, |m| {
                            m.edit_source(&own, "SkeletalEditor.PoseSearch.SearchAllOfIt", |s| {
                                s.exclusions.clear()
                            })
                        });
                    }))
                    .into_any_element(),
            );
        }
        Some(vec![
            ui.heading(
                IconName::Movie,
                self.source_name(&s.source),
                what,
                vec![open, ui.trash(cx)],
                cx,
            ),
            ui.section(
                t!("SkeletalEditor.PoseSearch.Clip").to_string(),
                None,
                vec![
                    ui.row(
                        &t!("SkeletalEditor.PoseSearch.AlsoMirrored"),
                        vec![mirrored],
                        cx,
                    ),
                    ui.row(&t!("SkeletalEditor.PoseSearch.Loops"), vec![looping], cx),
                    ui.row(&t!("SkeletalEditor.PoseSearch.AvoidBy"), vec![avoid], cx),
                    ui.row(&t!("SkeletalEditor.PoseSearch.LeftOut"), cut, cx),
                    ui.note(
                        t!("SkeletalEditor.PoseSearch.RightClickALaneToLeave").to_string(),
                        cx,
                    ),
                ],
                cx,
            ),
        ])
    }

    fn channel_properties(
        &self,
        index: usize,
        ui: &Ui<Self>,
        cx: &mut Context<Self>,
    ) -> Option<Vec<AnyElement>> {
        let c = self.model.asset().channels.get(index)?.clone();
        let name = ui.text(
            "channel-name",
            &c.name,
            &t!("SkeletalEditor.PoseSearch.Name"),
            move |e, v, w, cx| {
                edit(e, w, cx, |m| {
                    m.edit_channel(index, "SkeletalEditor.PoseSearch.Rename", |c| c.name = v)
                });
            },
            cx,
        );
        let weight = ui.slider(
            "channel-weight",
            c.weight,
            Num::range(0.0, 4.0).step(0.02),
            move |e, v, w, cx| {
                edit(e, w, cx, |m| {
                    m.edit_channel(index, "SkeletalEditor.PoseSearch.Weight", |c| c.weight = v)
                });
            },
            cx,
        );
        let even = ui.switch(
            "channel-even",
            c.normalization == Normalization::Standardize,
            move |e, on, w, cx| {
                let to = if on {
                    Normalization::Standardize
                } else {
                    Normalization::None
                };
                edit(e, w, cx, |m| {
                    m.edit_channel(index, "SkeletalEditor.PoseSearch.EvenOut", |c| {
                        c.normalization = to
                    })
                });
            },
        );
        let mut rows = vec![
            ui.row(&t!("SkeletalEditor.PoseSearch.Name"), vec![name], cx),
            ui.row(&t!("SkeletalEditor.PoseSearch.Weight"), vec![weight], cx),
        ];
        let what = match &c.kind {
            ChannelKind::BonePosition { .. } => {
                t!("SkeletalEditor.PoseSearch.WhereABoneIs").to_string()
            }
            ChannelKind::BoneVelocity { .. } => {
                t!("SkeletalEditor.PoseSearch.HowABoneMoves").to_string()
            }
            ChannelKind::BoneRotation { .. } => {
                t!("SkeletalEditor.PoseSearch.HowABoneIsTurned").to_string()
            }
            ChannelKind::Trajectory { .. } => {
                t!("SkeletalEditor.PoseSearch.ThePathAhead").to_string()
            }
            ChannelKind::Phase => t!("SkeletalEditor.PoseSearch.WhereItIsInItsCycle").to_string(),
            ChannelKind::Curve { .. } => t!("SkeletalEditor.PoseSearch.ACurve").to_string(),
        };
        if let Some(now) = bone_of(&c.kind).cloned() {
            let bones = |s: &Skeleton| {
                s.depth_first()
                    .iter()
                    .map(|(b, _)| (b.id.clone(), b.name.clone()))
                    .collect::<Vec<_>>()
            };
            let known = self.model.skeleton.as_ref().map(bones).unwrap_or_default();
            let label = known
                .iter()
                .find(|b| b.0 == now)
                .map_or(format!("{now} (missing)"), |b| b.1.clone());
            let pick = ui.choice(
                "channel-bone",
                label,
                move |_, _| {
                    known
                        .iter()
                        .map(|(id, name)| {
                            let to = id.clone();
                            Item::new(name.clone(), move |e: &mut Self, w, cx| {
                                edit(e, w, cx, |m| {
                                    m.edit_channel(index, "SkeletalEditor.PoseSearch.Bone", |c| {
                                        if let ChannelKind::BonePosition { bone }
                                        | ChannelKind::BoneVelocity { bone }
                                        | ChannelKind::BoneRotation { bone } = &mut c.kind
                                        {
                                            *bone = to.clone();
                                        }
                                    })
                                });
                            })
                            .checked(*id == now)
                        })
                        .collect()
                },
                cx,
            );
            rows.push(ui.row(&t!("SkeletalEditor.PoseSearch.Bone"), vec![pick], cx));
        }
        if let ChannelKind::Curve { curve } = &c.kind {
            let field = ui.text(
                "channel-curve",
                curve,
                &t!("SkeletalEditor.PoseSearch.CurveName"),
                move |e, v, w, cx| {
                    edit(e, w, cx, |m| {
                        m.edit_channel(index, "SkeletalEditor.PoseSearch.Curve", |c| {
                            c.kind = ChannelKind::Curve { curve: v }
                        })
                    });
                },
                cx,
            );
            rows.push(ui.row(&t!("SkeletalEditor.PoseSearch.Curve"), vec![field], cx));
        }
        if let ChannelKind::Trajectory {
            offsets,
            position,
            facing,
            velocity,
        } = &c.kind
        {
            let text = offsets
                .iter()
                .map(|o| format!("{o}"))
                .collect::<Vec<_>>()
                .join(", ");
            let times = ui.text(
                "channel-times",
                &text,
                "0.2, 0.5",
                move |e, v, w, cx| {
                    let times: Vec<f32> =
                        v.split(',').filter_map(|t| t.trim().parse().ok()).collect();
                    edit(e, w, cx, |m| {
                        m.edit_channel(index, "SkeletalEditor.PoseSearch.Path", |c| {
                            if let ChannelKind::Trajectory { offsets, .. } = &mut c.kind {
                                *offsets = times;
                            }
                        })
                    });
                },
                cx,
            );
            rows.push(ui.row(&t!("SkeletalEditor.PoseSearch.AtSeconds"), vec![times], cx));
            type Part = fn(&mut ChannelKind) -> Option<&mut bool>;
            let parts: [(&str, bool, Part); 3] = [
                ("SkeletalEditor.PoseSearch.Place", *position, |k| match k {
                    ChannelKind::Trajectory { position, .. } => Some(position),
                    _ => None,
                }),
                ("SkeletalEditor.PoseSearch.Facing", *facing, |k| match k {
                    ChannelKind::Trajectory { facing, .. } => Some(facing),
                    _ => None,
                }),
                ("SkeletalEditor.PoseSearch.Speed", *velocity, |k| match k {
                    ChannelKind::Trajectory { velocity, .. } => Some(velocity),
                    _ => None,
                }),
            ];
            for (label, now, part) in parts {
                let on = ui.switch(&format!("channel-{label}"), now, move |e, on, w, cx| {
                    edit(e, w, cx, |m| {
                        m.edit_channel(index, "SkeletalEditor.PoseSearch.Path", |c| {
                            if let Some(v) = part(&mut c.kind) {
                                *v = on;
                            }
                        })
                    });
                });
                rows.push(ui.row(&t!(label), vec![on], cx));
            }
        }
        rows.push(ui.row(&t!("SkeletalEditor.PoseSearch.EvenOut"), vec![even], cx));
        rows.push(ui.note(
            t!("SkeletalEditor.PoseSearch.EveningOutMakesOneUnitOf").to_string(),
            cx,
        ));
        Some(vec![
            ui.heading(
                IconName::Settings,
                words(&c.name),
                what,
                vec![ui.trash(cx)],
                cx,
            ),
            ui.section(
                t!("SkeletalEditor.PoseSearch.WhatIsCompared").to_string(),
                None,
                rows,
                cx,
            ),
        ])
    }

    fn database_properties(&mut self, ui: &Ui<Self>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let a = self.model.asset().clone();
        let name = ui.text(
            "db-name",
            &a.name,
            &t!("SkeletalEditor.PoseSearch.Name"),
            |e, v, w, cx| {
                edit(e, w, cx, |m| {
                    m.edit_settings("SkeletalEditor.PoseSearch.Rename", |a| a.name = v)
                });
            },
            cx,
        );
        let id = a.skeleton.as_ref().map(|s| s.as_str().to_string());
        let status = self
            .shell
            .status_of(SkeletonAssetKind::KIND, id.as_deref(), None);
        let skeleton = ui.reference(
            "db-skeleton",
            SkeletonAssetKind::KIND,
            None,
            id,
            &status,
            |e, id, w, cx| {
                let id = id.as_deref().and_then(AssetRef::parse);
                edit(e, w, cx, |m| {
                    m.edit_settings("SkeletalEditor.PoseSearch.Skeleton", |a| a.skeleton = id)
                });
            },
            cx,
        );
        let blend = ui.slider(
            "db-blend",
            a.search.blend_time,
            Num::range(0.0, 1.0).step(0.005).unit("s"),
            |e, v, w, cx| {
                edit(e, w, cx, |m| {
                    m.edit_settings("SkeletalEditor.PoseSearch.BlendTime", |a| {
                        a.search.blend_time = v
                    })
                });
            },
            cx,
        );
        let stay = ui.slider(
            "db-stay",
            a.search.continuing_pose_bias,
            Num::range(0.0, 3.0).step(0.01),
            |e, v, w, cx| {
                edit(e, w, cx, |m| {
                    m.edit_settings("SkeletalEditor.PoseSearch.KeepGoing", |a| {
                        a.search.continuing_pose_bias = v
                    })
                });
            },
            cx,
        );
        vec![
            ui.heading(
                IconName::Database,
                a.name.clone(),
                t!("SkeletalEditor.PoseSearch.PoseDatabase").to_string(),
                Vec::new(),
                cx,
            ),
            ui.section(
                t!("SkeletalEditor.PoseSearch.Database").to_string(),
                None,
                vec![
                    ui.row(&t!("SkeletalEditor.PoseSearch.Name"), vec![name], cx),
                    ui.row(
                        &t!("SkeletalEditor.PoseSearch.Skeleton"),
                        vec![skeleton],
                        cx,
                    ),
                ],
                cx,
            ),
            ui.section(
                t!("SkeletalEditor.PoseSearch.WhenAMatchIsPlayed").to_string(),
                None,
                vec![
                    ui.row(&t!("SkeletalEditor.PoseSearch.BlendIn"), vec![blend], cx),
                    ui.row(&t!("SkeletalEditor.PoseSearch.KeepGoing"), vec![stay], cx),
                    ui.note(
                        t!("SkeletalEditor.PoseSearch.KeepGoingHowMuchBetterAnother").to_string(),
                        cx,
                    ),
                ],
                cx,
            ),
        ]
    }

    fn index_section(&self, ui: &Ui<Self>, cx: &mut Context<Self>) -> AnyElement {
        let sampling = &self.model.asset().sampling;
        let now = sampling.interval;
        let label = INTERVALS.iter().find(|i| (i.1 - now).abs() < 1e-4);
        let label = label.map_or(format!("{now:.3} s"), |i| i.0.to_string());
        let every = ui.choice(
            "index-every",
            label,
            move |_, _| {
                INTERVALS
                    .iter()
                    .map(|&(label, v)| {
                        Item::new(label, move |e: &mut Self, w, cx| {
                            edit(e, w, cx, |m| {
                                m.edit_settings("SkeletalEditor.PoseSearch.Sampling", |a| {
                                    a.sampling.interval = v
                                })
                            });
                        })
                        .checked((v - now).abs() < 1e-4)
                    })
                    .collect()
            },
            cx,
        );
        let margin = ui.number(
            "index-margin",
            sampling.end_margin,
            NUM.step(0.005).unit("s"),
            |e, v, w, cx| {
                edit(e, w, cx, |m| {
                    m.edit_settings("SkeletalEditor.PoseSearch.EndMargin", |a| {
                        a.sampling.end_margin = v
                    })
                });
            },
            cx,
        );
        let again = Button::new("index-again")
            .icon(IconName::Refresh)
            .label(t!("SkeletalEditor.PoseSearch.ReadClipsAgain").to_string())
            .outline()
            .xsmall()
            .on_click(cx.listener(|e, _, _, cx| {
                e.indexed = None;
                e.index(cx);
                cx.notify();
            }))
            .into_any_element();
        ui.section(
            t!("SkeletalEditor.PoseSearch.Index").to_string(),
            None,
            vec![
                ui.row(&t!("SkeletalEditor.PoseSearch.PoseEvery"), vec![every], cx),
                ui.row(
                    &t!("SkeletalEditor.PoseSearch.SkipAtTheEnd"),
                    vec![margin],
                    cx,
                ),
                ui.row("", vec![again], cx),
                ui.note(
                    t!("SkeletalEditor.PoseSearch.RebuiltInTheBackgroundWhenA").to_string(),
                    cx,
                ),
            ],
            cx,
        )
    }
}

impl Studio for PoseSearchEditor {
    type Model = PoseDbModel;
    const KIND: Kind = Kind {
        title: "SkeletalEditor.PoseSearch.PoseDatabase2",
        icon: IconName::Database,
        left: "SkeletalEditor.PoseSearch.Question",
        center: "SkeletalEditor.PoseSearch.Viewport",
        bottom: Some(("SkeletalEditor.PoseSearch.CostOverTime", 330.0)),
        assets: true,
    };

    fn model(&self) -> &PoseDbModel {
        &self.model
    }
    fn model_mut(&mut self) -> &mut PoseDbModel {
        &mut self.model
    }
    fn shell(&self) -> &Shell<Self> {
        &self.shell
    }
    fn shell_mut(&mut self) -> &mut Shell<Self> {
        &mut self.shell
    }

    fn left(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let ui = Ui::new(self, cx);
        let clips = assets::sequences(self);
        let now = self.question.as_ref().map(|q| q.id.clone());
        let label = clips.iter().find(|c| Some(&c.0) == now.as_ref());
        let label = label.map_or(t!("SkeletalEditor.PoseSearch.PickAClip").to_string(), |c| {
            c.1.clone()
        });
        let clip = ui.choice(
            "ask-clip",
            label,
            move |_, _| {
                clips
                    .iter()
                    .map(|(id, name)| {
                        let to = id.clone();
                        Item::new(name.clone(), move |e: &mut Self, _, cx| {
                            e.set_question(&to);
                            e.ask();
                            cx.notify();
                        })
                        .checked(Some(id) == now.as_ref())
                    })
                    .collect()
            },
            cx,
        );
        let (length, _) = self.span();
        let at = Num::range(0.0, length).step(0.005).unit("s");
        let time = ui.slider(
            "ask-time",
            self.shell.clock.t,
            at,
            |e, v, _, cx| {
                e.shell.clock.playing = false;
                e.shell.clock.t = v;
                cx.notify();
            },
            cx,
        );
        let speed = ui.slider(
            "ask-speed",
            self.speed,
            Num::range(0.0, 6.0).step(0.02).unit("m/s"),
            |e, v, _, cx| {
                e.speed = v;
                e.ask();
                cx.notify();
            },
            cx,
        );
        let (add_clip, add_channel) = (self.add_clip_menu(cx), self.add_channel_menu(cx));
        let (sources, channels) = (self.clip_rows(cx), self.channel_rows(&ui, cx));
        let hint = |empty: bool, text: String| empty.then(|| ui.note(text, cx));
        let no_clips = hint(
            sources.is_empty(),
            t!("SkeletalEditor.PoseSearch.AddTheClipsTheGameMay").to_string(),
        );
        let no_channels = hint(
            channels.is_empty(),
            t!("SkeletalEditor.PoseSearch.AddWhatMakesTwoPosesAlike").to_string(),
        );
        v_flex()
            .id("pose-question")
            .size_full()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .w_full()
                    .px_3()
                    .py_2()
                    .gap_1p5()
                    .child(ui.row(
                        &t!("SkeletalEditor.PoseSearch.CharacterIsIn"),
                        vec![clip],
                        cx,
                    ))
                    .child(ui.row(&t!("SkeletalEditor.PoseSearch.AtTime"), vec![time], cx))
                    .child(ui.row(&t!("SkeletalEditor.PoseSearch.WantsSpeed"), vec![speed], cx)),
            )
            .child(self.title(
                t!("SkeletalEditor.PoseSearch.SourceClips").to_string(),
                Some(add_clip),
                cx,
            ))
            .child(v_flex().w_full().p_1().children(sources).children(no_clips))
            .child(self.title(
                t!("SkeletalEditor.PoseSearch.WhatMatters").to_string(),
                Some(add_channel),
                cx,
            ))
            .child(
                v_flex()
                    .w_full()
                    .p_1()
                    .children(channels)
                    .children(no_channels),
            )
            .into_any_element()
    }

    fn center(&mut self, _: &mut Window, _: &mut Context<Self>) -> AnyElement {
        div()
            .relative()
            .size_full()
            .child(self.stage.clone())
            .child(self.legend.clone())
            .into_any_element()
    }

    fn right(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let ui = Ui::new(self, cx);
        let picked = match self.model.selection.clone() {
            AnimSelection::PoseSource { id } => self.source_properties(&id, &ui, cx),
            AnimSelection::PoseChannel { index } => self.channel_properties(index, &ui, cx),
            _ => None,
        };
        let whole = picked.is_none();
        let mut rows = picked.unwrap_or_else(|| self.database_properties(&ui, cx));
        let matches = self.matches.clone().into_any_element();
        rows.insert(
            1,
            ui.section(
                t!("SkeletalEditor.PoseSearch.BestMatches").to_string(),
                None,
                vec![matches],
                cx,
            ),
        );
        if whole {
            rows.push(self.index_section(&ui, cx));
            rows.push(used_by(self, &ui, cx));
        }
        v_flex()
            .id("pose-properties")
            .size_full()
            .overflow_y_scroll()
            .children(rows)
            .into_any_element()
    }

    fn bottom(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let state = self.state.clone().into_any_element();
        v_flex()
            .size_full()
            .child(transport(self, vec![state], cx))
            .child(div().flex_1().min_h_0().child(self.costs.clone()))
            .into_any_element()
    }

    fn span(&self) -> (f32, f32) {
        self.question
            .as_ref()
            .map_or((1.0, 30.0), |q| (q.clip.duration, 30.0))
    }

    fn run(&mut self, dt: f32) -> f32 {
        let (length, _) = self.span();
        self.shell.clock.advance(dt, length)
    }

    fn moving(&self) -> bool {
        self.job.is_some()
    }

    fn tick(&mut self, _: f32, _: &mut Window, _: &mut Context<Self>) {
        if self.posed_at != self.shell.clock.t {
            self.ask();
        }
    }

    fn menu(&self, menu: PopupMenu, me: WeakEntity<Self>) -> PopupMenu {
        menu.item(entry(
            &me,
            t!("SkeletalEditor.PoseSearch.DatabaseSettings").to_string(),
            |e, _, _| e.model.selection = AnimSelection::None,
        ))
        .separator()
        .item(entry(
            &me,
            t!("SkeletalEditor.PoseSearch.ReadClipsAgain").to_string(),
            |e, _, cx| {
                e.indexed = None;
                e.index(cx);
            },
        ))
    }

    fn hints(&self) -> Vec<(&'static str, &'static str)> {
        vec![
            (
                "SkeletalEditor.PoseSearch.DragInALane",
                "SkeletalEditor.PoseSearch.CompareThatMoment",
            ),
            (
                "SkeletalEditor.PoseSearch.ClickAMatch",
                "SkeletalEditor.PoseSearch.ShowIt",
            ),
            (
                "SkeletalEditor.PoseSearch.RightClickALane",
                "SkeletalEditor.PoseSearch.LeaveAPartOut",
            ),
            (
                "SkeletalEditor.PoseSearch.Space",
                "SkeletalEditor.PoseSearch.PlayTheQuestion",
            ),
        ]
    }

    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        edit(self, window, cx, |m| {
            m.delete_selected();
            Ok(())
        });
    }

    fn select_location(&mut self, at: &str, _: &mut Window, _: &mut Context<Self>) {
        let asset = self.model.asset();
        if asset.sources.iter().any(|s| s.id == at) {
            self.model.selection = AnimSelection::PoseSource { id: at.to_string() };
        } else if let Some(index) = asset.channels.iter().position(|c| c.id == at) {
            self.model.selection = AnimSelection::PoseChannel { index };
        }
    }

    fn after_change(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.follow(cx);
    }

    fn assets_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.indexed = None;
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
