//! The animation state one component owns: its graph instance, parameters,
//! Montage instances, evaluated pose and previous pose.
//!
//! This is another engine's `AnimInstance` equivalent. It holds no asset payloads of
//! its own: the compiled graph and every compiled clip are shared (`Arc`) with
//! every other instance that plays them.

use std::collections::HashMap;
use std::sync::Arc;

use glam::Mat4;

use crate::anim_graph::catalogue::{GraphKind, ParamType};
use crate::anim_graph::Motion;
use crate::diagnostics::Diagnostic;

use super::clip::{wrap_position, CompiledClip};
use super::graph::instance::{GraphInstance, SyncRegistry};
use super::graph::machine::Live;
use super::graph::{
    CNode, CompiledGraph, Env, NodeKind, ParamDef, ParamError, ParamValues, PlaybackSpan, Program,
    SearchRecord, SeqCfg, StateEvent, Value,
};
use super::montage::{CompiledMontage, MontageEvent, MontageHandle, MontageSet, PlayRefused};
use super::name::Name;
use super::pose::{Curves, Pose, RootMotion, RuntimeSkeleton};
use super::rootmotion::RootMotionMode;
use super::trajectory::{Pace, Stand, Track};

/// How a call to [`AnimInstance::advance`] treats time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TimeStep {
    /// One update of exactly the given delta.
    Variable,
    /// Updates of exactly `step` seconds; the remainder carries to the next call
    /// and at most `max_substeps` run per call (excess time is dropped).
    Fixed { step: f32, max_substeps: u32 },
}

/// What an advance is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateMode {
    /// Gameplay: clocks advance and playback spans and montage events are reported.
    Play,
    /// Preview scrubbing: clocks advance (or not) but nothing is reported.
    Scrub,
}

/// A running Montage's own timeline moved from `from` to `to` (its authored notifies
/// and notify states live on this timeline). `from == to` means live but paused.
#[derive(Clone, Debug)]
pub struct TimelineSpan {
    pub handle: MontageHandle,
    pub montage: Arc<CompiledMontage>,
    pub from: f64,
    pub to: f64,
    pub weight: f32,
}

/// Everything the latest advance produced besides the pose.
#[derive(Clone, Debug, Default)]
pub struct UpdateReport {
    /// Sequence clock advances, for notify consumers (empty when scrubbing).
    pub spans: Vec<PlaybackSpan>,
    pub montage_events: Vec<MontageEvent>,
    /// Playhead moves of each running Montage's own timeline (its authored notifies).
    pub montage_timelines: Vec<TimelineSpan>,
    /// Montage instances that ended during the advance (their last spans are still
    /// reported above; their playbacks end now).
    pub finished_montages: Vec<MontageHandle>,
    pub searches: Vec<SearchRecord>,
    /// State machine events in the order they happened (empty when scrubbing).
    pub state_events: Vec<StateEvent>,
    /// What went wrong in the latest update: an IK chain that cannot reach its
    /// target, a pose that was not finite.
    pub problems: Vec<String>,
    /// Accumulated root motion of the advance, in the actor's space.
    pub root_motion: RootMotion,
    /// The part of `root_motion` that came from Montages in `Montage` mode.
    pub montage_root_motion: RootMotion,
    /// Seconds of animation time the advance ran (the sum of its updates).
    pub advanced: f32,
    /// Number of updates the advance ran (fixed stepping can run several or none).
    pub substeps: u32,
}

/// How the character holds itself, for the parameters that follow it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Held {
    pub crouching: bool,
    pub swimming: bool,
    pub falling: bool,
}

pub struct AnimInstance {
    skeleton: Arc<RuntimeSkeleton>,
    graph: Option<Arc<CompiledGraph>>,
    root: Option<GraphInstance>,
    params: ParamValues,
    param_defs: Vec<ParamDef>,
    /// The parameters that follow how the character moves: those of the graph
    /// that do, without the ones that were set.
    following: Vec<(usize, Motion)>,
    pace: Pace,
    pub montages: MontageSet,
    sync: SyncRegistry,
    next_uid: u64,
    pose: Arc<Pose>,
    previous: Arc<Pose>,
    accumulator: f32,
    root_motion_mode: RootMotionMode,
    search_turn: u32,
    /// [`Self::advance`] samples the pose. Without, only clocks move.
    poses: bool,
    /// The clocks moved past the pose held in [`Self::pose`].
    behind: bool,
    /// Where the character has been and is taken, for its Pose Searches.
    pub track: Track,
    pub report: UpdateReport,
}

impl UpdateReport {
    /// Empty, with the room it had.
    fn clear(&mut self) {
        let Self {
            spans,
            montage_events,
            montage_timelines,
            finished_montages,
            searches,
            state_events,
            problems,
            root_motion: _,
            montage_root_motion: _,
            advanced: _,
            substeps: _,
        } = std::mem::take(self);
        fn emptied<T>(mut list: Vec<T>) -> Vec<T> {
            list.clear();
            list
        }
        self.spans = emptied(spans);
        self.montage_events = emptied(montage_events);
        self.montage_timelines = emptied(montage_timelines);
        self.finished_montages = emptied(finished_montages);
        self.searches = emptied(searches);
        self.state_events = emptied(state_events);
        self.problems = emptied(problems);
    }
}

impl std::fmt::Debug for AnimInstance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnimInstance")
            .field("graph", &self.graph.as_ref().map(|g| &g.name))
            .field("bones", &self.skeleton.len())
            .finish()
    }
}

impl AnimInstance {
    /// An instance with no graph: it holds the skeleton's bind pose.
    pub fn new(skeleton: Arc<RuntimeSkeleton>) -> Self {
        let bind = Arc::new(skeleton.bind_pose());
        Self {
            skeleton,
            graph: None,
            root: None,
            params: ParamValues::default(),
            param_defs: Vec::new(),
            following: Vec::new(),
            pace: Pace::default(),
            montages: MontageSet::default(),
            sync: SyncRegistry::default(),
            next_uid: 1,
            pose: bind.clone(),
            previous: bind,
            accumulator: 0.0,
            root_motion_mode: RootMotionMode::default(),
            search_turn: 0,
            poses: true,
            behind: false,
            track: Track::default(),
            report: UpdateReport::default(),
        }
    }

    /// Which of many characters this is. Those with different turns repeat
    /// their Pose Searches in different frames, so a crowd that starts together
    /// does not search together.
    pub fn set_search_turn(&mut self, turn: u32) {
        self.search_turn = turn;
    }

    pub fn skeleton(&self) -> &Arc<RuntimeSkeleton> {
        &self.skeleton
    }

    pub fn graph(&self) -> Option<&Arc<CompiledGraph>> {
        self.graph.as_ref()
    }

    pub fn pose(&self) -> &Arc<Pose> {
        &self.pose
    }

    pub fn previous_pose(&self) -> &Arc<Pose> {
        &self.previous
    }

    /// Replace the graph (first use, ref change or hot reload). State of nodes
    /// that survive the edit (same node id and kind) is kept, and parameters
    /// keep their values when name and type still match. A graph for another
    /// skeleton is refused.
    pub fn set_graph(&mut self, graph: Arc<CompiledGraph>) -> Result<(), String> {
        if graph.skeleton.id != self.skeleton.id {
            return Err(format!(
                "graph `{}` is for another skeleton than this instance poses",
                graph.name
            ));
        }
        let old_params: HashMap<String, (ParamType, Value)> = self
            .param_defs
            .iter()
            .zip(&self.params.values)
            .map(|(d, v)| (d.name.clone(), (d.ty, v.clone())))
            .collect();
        let mut params = ParamValues::from_defs(&graph.params);
        for (def, value) in graph.params.iter().zip(&mut params.values) {
            if let Some((ty, v)) = old_params.get(&def.name) {
                if *ty == def.ty {
                    *value = v.clone();
                }
            }
        }
        // What was set stays set.
        let was_set: Vec<&str> = (self.param_defs.iter().enumerate())
            .filter(|(i, d)| d.follows.is_some() && !self.following.iter().any(|(f, _)| f == i))
            .map(|(_, d)| d.name.as_str())
            .collect();
        self.following = (graph.params.iter().enumerate())
            .filter(|(_, d)| !was_set.contains(&d.name.as_str()))
            .filter_map(|(i, d)| Some((i, d.follows?)))
            .collect();
        let mut root = GraphInstance::new(graph.main.clone(), &mut self.next_uid);
        if let Some(old) = self.root.take() {
            root.adopt(old);
        }
        self.params = params;
        self.param_defs = graph.params.clone();
        self.root = Some(root);
        self.graph = Some(graph);
        Ok(())
    }

    /// Stop using a graph: the instance returns to the bind pose. Montages are cancelled.
    pub fn clear_graph(&mut self) {
        self.graph = None;
        self.root = None;
        self.params = ParamValues::default();
        self.param_defs.clear();
        self.following.clear();
        self.montages.cancel_all();
        self.sync.clear();
        let bind = Arc::new(self.skeleton.bind_pose());
        self.previous = self.pose.clone();
        self.pose = bind;
        self.behind = false;
    }

    /// Cancel everything before the owner goes away. Each montage reports `Cancelled`.
    pub fn shutdown(&mut self) {
        self.montages.cancel_all();
        self.report
            .montage_events
            .extend(self.montages.drain_events());
        self.root = None;
        self.graph = None;
    }

    // ---- parameters ---------------------------------------------------------------

    /// What the graph's state machines are doing now.
    pub fn live(&self) -> Live {
        let mut out = Live::default();
        if let Some(root) = &self.root {
            root.live(&mut out);
        }
        out
    }

    /// What its state machines are doing and what went wrong in the latest
    /// update, a line each.
    pub fn trace(&self) -> Vec<String> {
        let mut lines = self.report.problems.clone();
        if let Some(root) = &self.root {
            root.machine_trace(&mut lines);
        }
        lines
    }

    /// The state of each state machine, by the id of its node
    /// ([`GraphInstance::machine_states`]).
    pub fn machine_states(&self) -> std::collections::BTreeMap<String, String> {
        let mut states = std::collections::BTreeMap::new();
        if let Some(root) = &self.root {
            root.machine_states(&mut |node, state| {
                states.insert(node.to_owned(), state.to_owned());
            });
        }
        states
    }

    /// Put the state machines into the states [`Self::machine_states`] told.
    pub fn start_machines(&mut self, states: &std::collections::BTreeMap<String, String>) {
        if let Some(root) = &mut self.root {
            root.start_machines(&|node| states.get(node).cloned());
        }
    }

    pub fn parameters(&self) -> impl Iterator<Item = (&str, ParamType, &Value)> {
        self.param_defs
            .iter()
            .zip(&self.params.values)
            .map(|(d, v)| (d.name.as_str(), d.ty, v))
    }

    pub fn parameter(&self, name: &str) -> Option<&Value> {
        let i = self.param_defs.iter().position(|d| d.name == name)?;
        self.params.values.get(i)
    }

    /// Write a parameter. The type must match the declaration exactly and the
    /// value must be finite. The graph reads it on its next update. One that
    /// followed how the character moves is the caller's from now on.
    pub fn set_parameter(&mut self, name: &str, value: Value) -> Result<(), ParamError> {
        let i = self
            .param_defs
            .iter()
            .position(|d| d.name == name)
            .ok_or_else(|| ParamError::Unknown(name.to_string()))?;
        let ty = self.param_defs[i].ty;
        let ok = match (&value, ty) {
            (Value::Float(v), ParamType::Float) => v.is_finite(),
            (Value::Int(_), ParamType::Int) | (Value::Bool(_), ParamType::Bool) => true,
            (Value::Vector(v), ParamType::Vector) => v.is_finite(),
            _ => {
                return Err(ParamError::WrongType {
                    name: name.to_string(),
                    expected: ty,
                })
            }
        };
        if !ok {
            return Err(ParamError::NotFinite(name.to_string()));
        }
        self.params.values[i] = value;
        self.following.retain(|&(followed, _)| followed != i);
        Ok(())
    }

    /// Whether any parameter follows how the character moves.
    pub fn follows_motion(&self) -> bool {
        !self.following.is_empty()
    }

    /// The character stands here and holds itself so, `seconds` after it was
    /// last said: fill the parameters that follow how it moves.
    pub fn follow_motion(&mut self, stand: Stand, held: Held, seconds: f32) {
        self.pace.note(stand.at, seconds);
        for &(i, motion) in &self.following {
            let value = match motion {
                Motion::Speed => Some(Value::Float(self.pace.speed() * 100.0)),
                Motion::Direction => self.pace.direction(stand.rotation).map(Value::Float),
                Motion::Crouching => Some(Value::Bool(held.crouching)),
                Motion::Swimming => Some(Value::Bool(held.swimming)),
                Motion::Falling => Some(Value::Bool(held.falling)),
            };
            if let Some(value) = value {
                self.params.values[i] = value;
            }
        }
    }

    pub fn set_float(&mut self, name: &str, v: f32) -> Result<(), ParamError> {
        self.set_parameter(name, Value::Float(v))
    }
    pub fn set_bool(&mut self, name: &str, v: bool) -> Result<(), ParamError> {
        self.set_parameter(name, Value::Bool(v))
    }
    pub fn set_int(&mut self, name: &str, v: i32) -> Result<(), ParamError> {
        self.set_parameter(name, Value::Int(v))
    }
    pub fn set_vector(&mut self, name: &str, v: [f32; 3]) -> Result<(), ParamError> {
        self.set_parameter(name, Value::Vector(glam::Vec3::from_array(v)))
    }

    // ---- montages -----------------------------------------------------------------

    pub fn play_montage(
        &mut self,
        montage: Arc<CompiledMontage>,
        rate: f32,
        section: Option<&str>,
    ) -> Result<MontageHandle, PlayRefused> {
        self.montages.play(montage, rate, section)
    }

    /// What becomes of the root bone's motion. With `NoRootMotionExtraction` it
    /// stays in the pose and the report carries none.
    pub fn set_root_motion_mode(&mut self, mode: RootMotionMode) {
        self.root_motion_mode = mode;
    }

    // ---- time ---------------------------------------------------------------------

    /// Advance by `dt` seconds of animation time (the caller applies pause and
    /// rate scaling: a paused component passes 0). Returns the new pose.
    pub fn advance(&mut self, dt: f32, step: TimeStep, mode: UpdateMode) -> Arc<Pose> {
        let dt = if dt.is_finite() { dt.max(0.0) } else { 0.0 };
        self.report.clear();
        let (dt, updates) = match step {
            TimeStep::Variable => (dt, 1),
            TimeStep::Fixed { step, max_substeps } => {
                let step = step.max(1e-4);
                let mut whole = 0;
                self.accumulator += dt;
                while self.accumulator + 1e-5 >= step && whole < max_substeps.max(1) {
                    self.accumulator = (self.accumulator - step).max(0.0);
                    whole += 1;
                }
                if self.accumulator >= step {
                    // spiral guard: drop what could not be simulated this call
                    self.accumulator %= step;
                }
                (step, whole)
            }
        };
        let mut root_motion = RootMotion::IDENTITY;
        let mut montage_root_motion = RootMotion::IDENTITY;
        let mut advanced = 0.0;
        // one advance can run several updates (fixed stepping): the report keeps them
        // all, in order. None, before a whole step has gone by, keeps the pose
        for _ in 0..updates {
            self.report.substeps += 1;
            advanced += dt;
            self.update_once(dt, mode);
            if self.poses {
                root_motion = root_motion.then(&self.pose.root_motion);
                montage_root_motion = montage_root_motion.then(&self.pose.montage_root_motion);
            }
        }
        self.report.advanced = advanced;
        self.report.root_motion = root_motion;
        self.report.montage_root_motion = montage_root_motion;
        self.pose.clone()
    }

    fn update_once(&mut self, dt: f32, mode: UpdateMode) {
        let quiet = mode == UpdateMode::Scrub;
        self.montages.root_motion_in_pose = !self.root_motion_mode.extracts();
        self.montages.update(dt);
        if !quiet {
            self.report
                .montage_events
                .extend(self.montages.drain_events());
        } else {
            self.montages.drain_events();
        }
        self.behind = true;
        self.run_graph(dt, quiet, true, self.poses);
        if !quiet {
            for inst in self
                .montages
                .instances()
                .iter()
                .chain(self.montages.finished())
            {
                montage_playback(
                    inst,
                    &mut self.report.spans,
                    &mut self.report.montage_timelines,
                );
            }
            self.report
                .finished_montages
                .extend(self.montages.finished().iter().map(|i| i.handle));
        }
    }

    /// The graph's passes: `update` moves its clocks by `dt`, `evaluate`
    /// samples the pose at where they are.
    fn run_graph(&mut self, dt: f32, quiet: bool, update: bool, evaluate: bool) {
        let mut pose = None;
        if let (Some(root), Some(_graph)) = (self.root.as_mut(), self.graph.as_ref()) {
            self.sync.clear();
            let report = &mut self.report;
            report.problems.clear();
            let before = (report.searches.len(), report.state_events.len());
            let mut env = Env {
                dt,
                params: &self.params,
                montages: &self.montages,
                sync: &mut self.sync,
                rule: None,
                spans: &mut report.spans,
                searches: &mut report.searches,
                state_events: &mut report.state_events,
                problems: &mut report.problems,
                next_uid: &mut self.next_uid,
                quiet,
                root_motion: self.root_motion_mode,
                search_turn: self.search_turn,
                track: &self.track,
            };
            if update {
                root.update(&mut env, 1.0);
                if !env.sync.is_empty() {
                    let groups = env.sync.resolve(dt);
                    root.apply_sync(&groups, dt, env.spans, quiet);
                }
            }
            if evaluate {
                pose = Some(root.evaluate(&mut env));
            }
            if quiet {
                report.searches.truncate(before.0);
                report.state_events.truncate(before.1);
            }
        }
        if !evaluate {
            return;
        }
        // a pose with a non-finite bone (a degenerate clip or solver input) never
        // reaches the palette: the previous pose is kept and the problem is reported
        let new = match pose {
            Some(p) if !p.is_finite() => {
                self.report
                    .problems
                    .push("non-finite pose rejected; holding the previous pose".into());
                self.pose.clone()
            }
            Some(p) => p,
            None => Arc::new(self.skeleton.bind_pose()),
        };
        self.behind = false;
        self.previous = std::mem::replace(&mut self.pose, new);
    }

    /// Whether [`Self::advance`] also samples the pose (it does by default). A
    /// character that shows a pose someone else made only needs its clocks
    /// moved: its state machines, Montages and notifies run all the same, and
    /// [`Self::catch_up`] samples the pose when it is asked for. Root motion
    /// is part of the pose, so one its animation moves has to sample.
    pub fn set_poses(&mut self, poses: bool) {
        self.poses = poses;
    }

    /// The pose at where the clocks are now, sampled if an advance skipped it.
    pub fn catch_up(&mut self) -> &Arc<Pose> {
        if self.behind {
            self.run_graph(0.0, true, false, true);
        }
        &self.pose
    }

    /// What the pose at the clocks is made of: which clips, where in them and
    /// how much of each, with `step` seconds of a clip counted as one place.
    /// Two characters on one graph with the same number look alike. What
    /// comes on top of the clips (IK, a bone the graph turns) does not count:
    /// it does not show where poses are shared. `None` before the first
    /// advance and for one with no graph.
    pub fn look(&self, step: f32) -> Option<u64> {
        /// Parts of a pose told apart, by weight.
        const SHARES: f32 = 4.0;
        /// Clips under the heaviest count in longer steps, so a blend of two
        /// that run on their own does not make every pairing another pose.
        const UNDER: f32 = 4.0;
        use std::hash::{Hash, Hasher};
        let spans = &self.report.spans;
        let total: f32 = spans.iter().map(|s| s.weight).sum();
        let heaviest = spans
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.weight.total_cmp(&b.1.weight).then(b.0.cmp(&a.0)))?
            .0;
        if self.graph.is_none() || total <= 0.0 {
            return None;
        }
        let mut hash = rustc_hash::FxHasher::default();
        step.to_bits().hash(&mut hash);
        for (i, span) in spans.iter().enumerate() {
            let share = (span.weight / total * SHARES).round() as u32;
            if share == 0 {
                continue;
            }
            let (at, _) = wrap_position(span.to, span.clip.duration, span.looping);
            let step = if i == heaviest { step } else { step * UNDER };
            // The asset where it is known: what plays one sequence with no
            // graph compiles a clip of its own.
            let clip = match &span.clip.source {
                Some(source) => Arc::as_ptr(source) as usize,
                None => Arc::as_ptr(&span.clip) as usize,
            };
            clip.hash(&mut hash);
            ((at / step) as u32, share, span.mirrored).hash(&mut hash);
            span.origin.hash(&mut hash);
        }
        Some(hash.finish())
    }

    /// Whether the pose held is older than the clocks.
    pub fn is_behind(&self) -> bool {
        self.behind
    }

    /// Re-evaluate the current state without advancing time or reporting anything
    /// (after a seek, a parameter write or a graph change).
    pub fn refresh(&mut self) -> Arc<Pose> {
        let keep = self.previous.clone();
        let report = std::mem::take(&mut self.report);
        let poses = std::mem::replace(&mut self.poses, true);
        self.update_once(0.0, UpdateMode::Scrub);
        self.poses = poses;
        self.previous = keep;
        self.report = report;
        self.pose.clone()
    }

    /// Skinning palette: mesh-space bone matrices times the skeleton's inverse
    /// bind pose, in skeleton bone order.
    pub fn skin_matrices(&self, pose: &Pose) -> Vec<Mat4> {
        let mesh = self.skeleton.to_mesh_space(&pose.bones);
        let inv = self.skeleton.inverse_bind();
        mesh.iter().zip(&inv).map(|(m, i)| *m * *i).collect()
    }

    pub fn curves(&self) -> &Curves {
        &self.pose.curves
    }

    // ---- the internal single-sequence player -----------------------------------------

    /// Position of the single-sequence player's clock, in unbounded seconds.
    pub fn single_sequence_position(&self) -> Option<f64> {
        let root = self.root.as_ref()?;
        self.graph
            .as_ref()
            .filter(|g| g.name == SINGLE_SEQUENCE_NAME)?;
        root.sequence_position(0)
    }

    /// Move the single-sequence player's clock without raising anything.
    pub fn seek_single_sequence(&mut self, seconds: f64) -> bool {
        match (
            self.root.as_mut(),
            self.graph
                .as_ref()
                .filter(|g| g.name == SINGLE_SEQUENCE_NAME),
        ) {
            (Some(root), Some(_)) => {
                root.seek_sequence(0, seconds);
                true
            }
            _ => false,
        }
    }
}

/// Most loop cycles of one segment reported for a single run. A run that crosses
/// more keeps the latest ones; nothing is lost in the pose, only old cycles' notifies.
const MAX_SEGMENT_CYCLES: i64 = 4096;

/// What a Montage instance played through in its last update: one span per
/// segment clip per loop cycle (the Montage may have crossed several runs), and
/// the instance's own timeline for the notifies the Montage owns.
///
/// Clip positions are in clip seconds. A looping segment restarts every cycle
/// from the segment's `clip_start`; each cycle is reported as its own span (the
/// restart is a discontinuity the notify tracker ends states on), so trimmed and
/// looping segments follow their authored range exactly.
fn montage_playback(
    inst: &super::montage::MontageInstance,
    spans: &mut Vec<PlaybackSpan>,
    timelines: &mut Vec<TimelineSpan>,
) {
    use super::graph::SpanOrigin;
    for &(a, b) in &inst.runs {
        timelines.push(TimelineSpan {
            handle: inst.handle,
            montage: inst.montage.clone(),
            from: a,
            to: b,
            weight: inst.weight,
        });
        let (lo, hi) = (a.min(b), a.max(b));
        for track in &inst.montage.tracks {
            let last = track.segments.len().saturating_sub(1);
            for (si, seg) in track.segments.iter().enumerate() {
                let (seg_start, seg_end) = (seg.start as f64, (seg.start + seg.length) as f64);
                let origin = || SpanOrigin::Montage {
                    montage: inst.montage.id.clone(),
                    segment: seg.id.clone(),
                };
                let clip_len = (seg.clip_end - seg.clip_start).max(1e-6) as f64;
                let total = clip_len * seg.loop_count as f64;
                let rate = seg.rate as f64;
                let push = |spans: &mut Vec<PlaybackSpan>, from: f64, to: f64| {
                    spans.push(PlaybackSpan {
                        scope: inst.handle.0,
                        clip: seg.clip.clone(),
                        from,
                        to,
                        looping: false,
                        weight: inst.weight,
                        origin: origin(),
                        mirrored: false,
                        seam: (seg.loop_count > 1 && !seg.restart_states_on_loop)
                            .then_some((seg.clip_start as f64, seg.clip_end as f64)),
                    });
                };
                if a == b {
                    // paused (or just jumped to): live at one point of this segment
                    let inside = a >= seg_start && (a < seg_end || (a == seg_end && si == last));
                    if inside {
                        let local = ((a - seg_start) * rate).max(0.0);
                        let t = if local >= total {
                            seg.clip_end as f64
                        } else {
                            seg.clip_start as f64 + local % clip_len
                        };
                        push(spans, t, t);
                    }
                    continue;
                }
                let (s, e) = (lo.max(seg_start), hi.min(seg_end));
                if e <= s {
                    continue;
                }
                let (ls, le) = (
                    ((s - seg_start) * rate).min(total),
                    ((e - seg_start) * rate).min(total),
                );
                if le <= ls {
                    continue;
                }
                let first = (ls / clip_len).floor() as i64;
                let last_cycle = (((le / clip_len).ceil() as i64) - 1).max(first);
                let first = first.max(last_cycle - MAX_SEGMENT_CYCLES + 1);
                let mut cycles: Vec<(f64, f64)> = (first..=last_cycle)
                    .map(|c| {
                        let base = c as f64 * clip_len;
                        let (x0, x1) = (ls.max(base), le.min(base + clip_len));
                        (
                            seg.clip_start as f64 + (x0 - base),
                            seg.clip_start as f64 + (x1 - base),
                        )
                    })
                    .collect();
                if b < a {
                    cycles.reverse();
                    for c in &mut cycles {
                        *c = (c.1, c.0);
                    }
                }
                for (from, to) in cycles {
                    push(spans, from, to);
                }
            }
        }
    }
}

pub const SINGLE_SEQUENCE_NAME: &str = "single sequence";

/// The compiled form of "just play this sequence": a Sequence Player feeding an
/// Output Pose. Components migrate a plain animation reference to this so there
/// is one runtime, not a second player.
pub fn single_sequence_graph(
    skeleton: Arc<RuntimeSkeleton>,
    clip: Arc<CompiledClip>,
    looping: bool,
    reverse: bool,
) -> Arc<CompiledGraph> {
    let nodes = vec![
        CNode {
            id: Name::new("player"),
            kind: NodeKind::SequencePlayer(SeqCfg {
                clip: clip.clone(),
                rate: if reverse { -1.0 } else { 1.0 },
                start: 0.0,
                looping,
                sync: None,
            }),
            inputs: vec![None, None],
            skeleton: skeleton.clone(),
        },
        CNode {
            id: Name::new("output"),
            kind: NodeKind::OutputPose,
            inputs: vec![Some(0)],
            skeleton: skeleton.clone(),
        },
    ];
    let main = Arc::new(Program {
        kind: GraphKind::Main,
        label: "main".into(),
        nodes,
        terminal: 1,
        primary_player: Some(0),
    });
    Arc::new(CompiledGraph {
        id: format!("single:{}", clip.id),
        name: SINGLE_SEQUENCE_NAME.into(),
        skeleton,
        main,
        params: Vec::new(),
        diagnostics: Vec::<Diagnostic>::new(),
        dependencies: vec![("animseq".into(), clip.id.clone())],
    })
}
