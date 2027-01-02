//! The animator: a skeletal pose evaluated from an animation graph (or an
//! old scene's single sequence), Montages, notifies and root motion, shown on
//! the skinned mesh it drives.
//!
//! The component is the player. It owns one [`AnimInstance`] (graph state,
//! parameters, Montage instances, evaluated and previous pose); the compiled
//! graph and every compiled clip are shared with other components. A component
//! that only names a single sequence (scenes from before the graph runtime)
//! plays it through a compiled one-node graph in that same instance, never a
//! second player.
//!
//! The owner's `n`-th animator leads with the owner's `n`-th skinned mesh
//! (`helio_component::skinning::SkinnedMeshAccess`): it plays on that mesh's
//! skeleton (the mesh is the skeleton's only authority) and shows its drawn
//! pose on every skinned mesh of the owner bound to that skeleton (a modular
//! character: body, head and gear share one pose); each mesh turns the pose
//! into its joint palette. As Unity's
//! Animator drives a SkinnedMeshRenderer: the pose is the animator's, the
//! bind poses and the palette are the mesh's.
//!
//! Per frame the engine runs the **animation phase** ([`run_animation_phase`])
//! before the ECS schedule, so the articulated-physics rig reads this frame's
//! pose. Parameters and Montage commands written by gameplay or scripts later in
//! the frame take effect in the next frame's animation phase. While the physics
//! rig owns the pose ([`AnimationComponent::apply_physics_pose`]) the
//! animation keeps running (clock, notifies, Montages, root motion) and the drawn
//! pose blends toward the physics pose by the physics blend weight; clearing
//! physics ownership shows the animation again, which never stopped.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use engine_class_derive::{engine_class, register_scene_props_applier, world_component};
use helio_component::skinning::PoseCurves;
use pulsar_reflection::{
    AnimationGraphAssetKind, AnimationMontageAssetKind, AnimationSequenceAssetKind, AssetKind,
    AssetRef, Reflectable, ScenePropsProjector, SkeletonAssetKind,
};
use pulsar_scenedb::{AssetId, AssetPayload, AssetView, Entity, World};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use skeletal_assets::diagnostics::Diagnostic;
use skeletal_assets::runtime::anim_instance::{AnimInstance, single_sequence_graph};
use skeletal_assets::runtime::clip::CompiledClip;
use skeletal_assets::runtime::graph::compile::{compile_graph, compile_montage};
use skeletal_assets::runtime::graph::{CompiledGraph, ParamError, Value as AnimValue};
use skeletal_assets::runtime::montage::{
    CompiledMontage, MontageEvent, MontageHandle, PlayRefused,
};
use skeletal_assets::runtime::playback::EndReason;
use skeletal_assets::runtime::pose::{Curves, RootMotion, RuntimeSkeleton, keep_scale};
use skeletal_assets::runtime::rootmotion::{RootMotionMode, RootMotionPolicy, RootRotation};
use std::collections::HashMap;

use crate::anim_source::ProjectAnimSource;

#[path = "rig.rs"]
mod rig;
#[path = "saved.rs"]
mod saved;
pub use saved::keep_playback;
#[path = "share.rs"]
mod share;
#[path = "timeline.rs"]
mod timeline;
pub(crate) use share::SharedPoses;

#[path = "montage_net.rs"]
mod montage_net;
#[path = "notifies.rs"]
mod notifies;
use montage_net::Change;
pub use notifies::{
    AnimStateEvent, AnimationNotifyCatalog, AnimationNotifyDiagnostic, AnimationNotifyEvent,
    AnimationPhase, MONTAGE_LIFECYCLE_KINDS, MontageLifecycleEvent, SkeletalAnimationEvents,
    SkeletalAnimationEventsEventWriterExt, anim_state_descriptor, animation_notify_descriptor,
    animation_notify_state_descriptor, animation_source_for_file,
    component_animation_notify_events, flush_animation_notifies, montage_lifecycle_descriptor,
    montage_notify_descriptor, montage_notify_state_descriptor, project_animation_notify_events,
    register_animation_notifies, register_montage_events, register_notify_events,
    run_animation_phase, show_pose,
};
pub(crate) use notifies::{follow_driven_mesh, load_sequence_for_events};

/// The animator's class name: its records, events and script references.
pub const ANIMATION_COMPONENT: &str = "AnimationComponent";
pub const ANIMATION_SEQUENCE_ASSET_KIND: &str = AnimationSequenceAssetKind::KIND;
pub const ANIMATION_GRAPH_ASSET_KIND: &str = AnimationGraphAssetKind::KIND;

#[derive(Clone)]
pub struct LoadedSkeleton(pub Arc<skeletal_assets::assets::SkeletonAsset>);
#[derive(Clone)]
pub struct LoadedAnimationSequence(pub Arc<skeletal_assets::assets::AnimSeqAsset>);
/// A compiled animation graph, or the reasons it could not be compiled.
#[derive(Clone)]
pub struct LoadedAnimationGraph {
    pub graph: Option<Arc<CompiledGraph>>,
    pub diagnostics: Vec<Diagnostic>,
    /// Assets the graph names that the file index did not know when it
    /// compiled.
    pub unresolved: Vec<(&'static str, String)>,
    /// Canonical paths of the assets it is made of.
    pub dependency_paths: Arc<[String]>,
}

/// Which loaded assets the current animation instance was built from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RuntimeKey {
    skeleton: usize,
    graph: usize,
    animation: usize,
    looping: bool,
    /// The internal single-sequence player plays backwards (negative `playback_rate`).
    reverse: bool,
}

fn ptr_of<T>(value: &Option<Arc<T>>) -> usize {
    value.as_ref().map_or(0, |a| Arc::as_ptr(a) as usize)
}

/// Mutable animation state of one component. Never serialized or cloned: a
/// duplicated component starts its own playback.
#[derive(Debug, Default)]
pub(crate) struct AnimRuntime {
    instance: Option<AnimInstance>,
    skeleton: Option<Arc<RuntimeSkeleton>>,
    /// The ids of its bones.
    bones: Arc<[String]>,
    skeleton_source: usize,
    key: Option<RuntimeKey>,
    /// Its place among the world's animators, see `AnimInstance::set_search_turn`.
    pub(crate) turn: u32,
    /// The first animation phase of this live period has run.
    started: bool,
    /// It takes part in this animation phase.
    pub(crate) steps: bool,
    montages: HashMap<String, Arc<CompiledMontage>>,
    montage_events: Vec<MontageEvent>,
    /// The compiled clip of the internal single-sequence player, kept across a
    /// direction change so its notify playbacks keep their asset.
    single_clip: Option<(usize, Arc<CompiledClip>)>,
    /// The meshes it drove in the last phase.
    pub(crate) driven: Option<Arc<notifies::Driven>>,
    /// How it shows one pose with others.
    share: share::Share,
    /// Seconds its clocks moved by since how its character moves was measured.
    unmeasured: f32,
}

impl Clone for AnimRuntime {
    fn clone(&self) -> Self {
        Self::default()
    }
}

/// Which root motion the component applies to its owner each frame.
/// See `skeletal_assets::runtime::rootmotion` for the exact behavior.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Reflectable)]
pub enum RootMotionModeSetting {
    /// Nothing is extracted: the root bone moves inside the pose.
    NoRootMotionExtraction,
    /// Extracted and discarded: the mesh stays on the owner (the default).
    #[default]
    IgnoreRootMotion,
    /// Graph players and Montages move the owner.
    RootMotionFromEverything,
    /// Only Montages in `Montage` root-motion mode move the owner.
    RootMotionFromMontagesOnly,
}

/// Who owns root motion when the component is networked.
///
/// Root motion is movement, and movement has one authority. The contract:
/// - `Standalone` (the default): this process runs the animation and moves the owner.
/// - `Authority` (the server): runs the animation, moves the owner, and logs every move so a
///   correction for an owning client can be derived from the same data.
/// - `AutonomousProxy` (the owning client): runs the animation and moves the owner at once
///   (prediction) and logs every move with its sequence number for the server to verify.
/// - `SimulatedProxy` (every other client): the animation advances so the pose looks right,
///   but the owner is never moved by it; its transform comes from replication.
///
/// Montage-owned root motion follows the same role; each logged move carries the Montage part
/// and the Montage playback it came from, so the server can start the same Montage at the
/// same position. Delivery of the moves between processes is a networking-layer concern (see
/// `.agents/ANIMATION.md`, Networked root motion).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Reflectable)]
pub enum RootMotionAuthoritySetting {
    #[default]
    Standalone,
    Authority,
    AutonomousProxy,
    SimulatedProxy,
}

impl RootMotionAuthoritySetting {
    /// Whether the animation moves the owner in this process.
    pub fn moves_owner(self) -> bool {
        !matches!(self, Self::SimulatedProxy)
    }

    /// Whether moves are logged for exchange with the other side.
    pub fn logs_moves(self) -> bool {
        matches!(self, Self::Authority | Self::AutonomousProxy)
    }
}

/// One advance's root motion as the authority and the owning client exchange it.
#[derive(Clone, Debug, PartialEq)]
pub struct RootMotionMove {
    /// Counts up from 1 per component; a correction names the last move it accepts.
    pub sequence: u64,
    /// Animation time the advance ran, after the playback rate.
    pub delta_seconds: f32,
    /// The owner move after the component's root-motion policy (what was applied or would be).
    pub delta: RootMotion,
    /// The part of it that came from Montages.
    pub montage_delta: RootMotion,
    /// The Montage playing with root motion at the end of the advance, with its position.
    pub montage: Option<(String, f32)>,
}

/// How much of the extracted rotation turns the owner.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Reflectable)]
pub enum RootMotionRotationSetting {
    /// The owner never turns.
    NoRotation,
    /// Only the turn about the up axis (the default).
    #[default]
    YawOnly,
    /// The complete rotation.
    FullRotation,
}

impl From<RootMotionModeSetting> for RootMotionMode {
    fn from(mode: RootMotionModeSetting) -> Self {
        match mode {
            RootMotionModeSetting::NoRootMotionExtraction => Self::NoRootMotionExtraction,
            RootMotionModeSetting::IgnoreRootMotion => Self::IgnoreRootMotion,
            RootMotionModeSetting::RootMotionFromEverything => Self::RootMotionFromEverything,
            RootMotionModeSetting::RootMotionFromMontagesOnly => Self::RootMotionFromMontagesOnly,
        }
    }
}

impl From<RootMotionRotationSetting> for RootRotation {
    fn from(rotation: RootMotionRotationSetting) -> Self {
        match rotation {
            RootMotionRotationSetting::NoRotation => Self::None,
            RootMotionRotationSetting::YawOnly => Self::Yaw,
            RootMotionRotationSetting::FullRotation => Self::Full,
        }
    }
}

/// A skeletal pose played on a skinned mesh. The authored links are typed
/// UUIDs; loaded data and the evaluated pose are derived and never
/// serialized.
#[engine_class(
    version = 2,
    category = "Animation",
    default,
    clone,
    debug,
    serialize,
    deserialize
)]
pub struct AnimationComponent {
    /// The Animation Graph this component runs. The one authored animation source.
    #[serde(default)]
    #[property]
    pub animation_graph: Option<AssetRef<AnimationGraphAssetKind>>,
    /// Compatibility, one release: scenes saved before the graph runtime named a
    /// single sequence here. It decodes into the component's internal
    /// single-sequence player (runtime state, not a second authored system) and is
    /// still written back under the same key so no scene loses its animation. It
    /// is removed when the one-release window closes.
    #[serde(default, rename = "animation", skip_serializing_if = "Option::is_none")]
    legacy_animation: Option<AssetRef<AnimationSequenceAssetKind>>,
    #[serde(default, rename = "looping", skip_serializing_if = "is_false")]
    legacy_looping: bool,
    /// Play or pause the whole animation instance (graph, Montages, internal player).
    #[serde(default)]
    #[property]
    pub playing: bool,
    #[serde(default = "default_playback_rate")]
    #[property]
    pub playback_rate: f32,
    /// Which root motion moves the owner: none (stay put), everything, or Montages only.
    #[serde(default)]
    #[property]
    pub root_motion_mode: RootMotionModeSetting,
    /// How much of the root motion's rotation turns the owner.
    #[serde(default)]
    #[property]
    pub root_motion_rotation: RootMotionRotationSetting,
    /// Also apply the vertical (up) part of root motion. Off by default: height
    /// belongs to gravity and ground contact, not to the clip.
    #[serde(default)]
    #[property]
    pub root_motion_vertical: bool,
    /// Who owns root motion when networked; see [`RootMotionAuthoritySetting`].
    #[serde(default)]
    #[property]
    pub root_motion_authority: RootMotionAuthoritySetting,
    /// What a multiplayer server has playing, for the players' machines
    /// (`montage_net`). Nothing to set by hand.
    #[serde(skip)]
    #[property(replicated)]
    pub net_montages: String,
    #[serde(skip)]
    pub(crate) montage_net: montage_net::MontageNet,

    /// What a saved game keeps of the running animation (see [`saved`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[added(in = 2)]
    saved_playback: Option<saved::SavedPlayback>,
    /// `saved_playback` came with the decoded data and is not applied yet.
    #[serde(skip)]
    restore_playback: bool,

    /// The skinned mesh this animator drives (its asset id), as the mesh
    /// reported it in the last animation phase.
    #[serde(skip)]
    pub mesh: Option<String>,
    /// The skeleton the driven mesh is bound to. The mesh is the only
    /// authority; the animator never stores a skeleton ref.
    #[serde(skip)]
    pub skeleton: Option<AssetRef<SkeletonAssetKind>>,
    #[serde(skip)]
    pub skeleton_asset_id: AssetId,
    /// Repairable problems with the animator's asset links, recomputed whenever
    /// they change. Never serialized.
    #[serde(skip)]
    pub diagnostics: Vec<Diagnostic>,
    #[serde(skip)]
    pub animation_asset_id: AssetId,
    #[serde(skip)]
    pub animation_graph_id: AssetId,
    #[serde(skip)]
    pub loaded_skeleton: Option<Arc<skeletal_assets::assets::SkeletonAsset>>,
    /// The sequence of the internal single-sequence player.
    #[serde(skip)]
    pub loaded_animation: Option<Arc<skeletal_assets::assets::AnimSeqAsset>>,
    /// The compiled graph for `animation_graph`, shared with every component running it.
    #[serde(skip)]
    pub loaded_graph: Option<Arc<CompiledGraph>>,
    /// Compile problems of the graph, recomputed whenever it is (re)bound.
    #[serde(skip)]
    pub graph_diagnostics: Vec<Diagnostic>,
    /// Phase of the internal single-sequence player within its clip, for
    /// inspection and the physics handoff. Read-only: seek with `seek_animation`.
    #[serde(skip)]
    pub elapsed_seconds: f32,
    /// The sequence `loaded_animation` was loaded for; another one than
    /// `animation_asset_id` while a newly named sequence is still loading.
    #[serde(skip)]
    bound_animation_id: AssetId,
    /// A time set while the sequence was loading, applied when it is there.
    #[serde(skip)]
    pending_seek: Option<f64>,
    #[serde(skip)]
    notify_playback: notifies::NotifyPlayback,
    /// Root motion of the latest advance the owner has not been moved by yet.
    #[serde(skip)]
    pending_root_motion: Option<RootMotion>,
    /// Moves logged for exchange, oldest first (only for roles that log).
    #[serde(skip)]
    root_motion_moves: Vec<RootMotionMove>,
    #[serde(skip)]
    root_motion_sequence: u64,
    /// Bones the physics rig owns right now: mesh-space matrices that replace the
    /// animated bone in the drawn pose (the animation keeps running).
    #[serde(skip)]
    physics_bone_overrides: Vec<(usize, [[f32; 4]; 4])>,
    /// Canonical paths of the assets the running graph depends on, so an edit to
    /// one of them recompiles the graph.
    #[serde(skip)]
    graph_dependency_paths: Arc<[String]>,
    #[serde(skip)]
    graph_source_path: Option<String>,
    /// The graph's [`LoadedAnimationGraph::unresolved`]: once one is indexed,
    /// [`relink_animators`] has the graph compiled again.
    #[serde(skip)]
    graph_unresolved: Vec<(&'static str, String)>,
    /// Per-component animation state: the instance, parameters and Montages.
    #[serde(skip)]
    anim: AnimRuntime,
    /// Clips a sequence has on it, over everything above.
    #[serde(skip)]
    anim_timeline: timeline::TimelineLayer,
    /// Evaluated parent-composed transforms in skeleton-local space, ordered
    /// exactly like `loaded_skeleton.bones`. These are pre-inverse-bind and
    /// intended for runtime consumers such as articulated physics bodies.
    /// Its own pose, which stays behind while it shows one with others:
    /// [`Self::animated_pose`] is the one shown.
    #[serde(skip)]
    pub bone_world_pose: Arc<[[[f32; 4]; 4]]>,
    /// The pose shown on the mesh: the animation's, with the bones physics
    /// owns and the physics blend applied. Ordered like [`Self::bone_ids`].
    #[serde(skip)]
    pub drawn_pose: Arc<[[[f32; 4]; 4]]>,
    /// The named curves of the drawn pose: what a mesh weighs its morph targets
    /// by. Physics leaves them as the animation has them.
    #[serde(skip)]
    pub drawn_curves: PoseCurves,
    /// The skeleton's bone ids, in pose order (shared with the mesh).
    #[serde(skip)]
    pub bone_ids: Arc<[String]>,
    /// Bumped when the drawn pose changes; the animation phase shows a pose
    /// on the mesh once per change.
    #[serde(skip)]
    pose_generation: u64,
    #[serde(skip)]
    shown_generation: u64,
    /// The meshes the pose was last shown on; a change in the set shows the
    /// current pose again so a mesh added later is not left in its bind pose.
    #[serde(skip)]
    shown_meshes: Vec<Entity>,
    /// Whole-skeleton physics ownership: the rig's mesh-space pose and how much of the drawn
    /// pose it replaces (another engine's physics blend weight). The animation keeps running either way.
    #[serde(skip)]
    physics_pose: Option<Vec<glam::Mat4>>,
    #[serde(skip)]
    physics_blend_weight: Option<f32>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn default_playback_rate() -> f32 {
    1.0
}

#[register_scene_props_applier]
impl ScenePropsProjector for AnimationComponent {
    const CLASS_NAME: &'static str = ANIMATION_COMPONENT;
    fn apply_scene_props(props: &mut HashMap<String, Value>, _component_data: Option<&Value>) {
        props.remove("animation");
        props.remove("looping");
    }
}

/// A pose for the meshes an animator drives.
#[derive(Clone, Debug)]
pub struct ShownPose {
    pub bones: Arc<[String]>,
    /// One model-space matrix per bone.
    pub pose: Vec<[[f32; 4]; 4]>,
    pub curves: PoseCurves,
}

impl AnimationComponent {
    /// The pose on the mesh now, ordered like [`Self::bone_ids`]: the one
    /// shown with others, or else its own with what physics drives.
    pub(crate) fn shown_pose(&self) -> &[[[f32; 4]; 4]] {
        match &self.anim.share.shown {
            Some(shared) => &shared.pose,
            None => &self.drawn_pose,
        }
    }
}

/// A `World` class; the plugin's root crate registers it.
#[world_component(
    decode = decode_animation_component,
    property_written = animation_property_written
)]
impl AnimationComponent {}

impl AnimationComponent {
    /// Rebuild all resolved SceneDB references after a decode, an authored
    /// edit or a change of the driven mesh's skeleton.
    pub fn attach_assets(&mut self) {
        register_animation_assets();
        self.skeleton_asset_id = asset_id_for_ref(self.skeleton.as_ref());
        self.animation_asset_id = asset_id_for_ref(self.legacy_animation.as_ref());
        self.animation_graph_id = asset_id_for_ref(self.animation_graph.as_ref());
        if self.skeleton_asset_id.is_zero() {
            self.loaded_skeleton = None;
        }
        if self.animation_graph_id.is_zero() {
            self.loaded_graph = None;
            self.graph_diagnostics.clear();
            self.graph_unresolved.clear();
        }
        if self.animation_asset_id.is_zero() {
            self.loaded_animation = None;
            self.bound_animation_id = AssetId::ZERO;
        }
        self.refresh_pose();
        self.refresh_diagnostics();
    }

    /// Follow the driven mesh: `binding` is what it reports (its asset and
    /// skeleton ids). Returns whether the skeleton changed (the assets
    /// re-attach).
    pub fn follow_mesh(&mut self, binding: Option<helio_component::skinning::SkinBinding>) -> bool {
        let binding = binding.unwrap_or_default();
        self.mesh = binding.mesh;
        let skeleton = binding.skeleton.as_deref().and_then(AssetRef::parse);
        if skeleton == self.skeleton {
            return false;
        }
        self.skeleton = skeleton;
        self.attach_assets();
        true
    }

    /// Record the meshes this animator drives; a different set needs the
    /// current pose shown again.
    pub(crate) fn note_driven_meshes(&mut self, meshes: &[Entity]) {
        if self.shown_meshes != meshes {
            self.shown_meshes = meshes.to_vec();
            self.shown_generation = self.pose_generation.wrapping_sub(1);
            self.tell_again();
        }
    }

    /// The drawn pose to show on the mesh, once per change: `None` when the
    /// mesh shows the latest one already, or one shared with others.
    pub fn take_shown_pose(&mut self) -> Option<ShownPose> {
        if self.shares_pose() || self.shown_generation == self.pose_generation {
            return None;
        }
        self.shown_generation = self.pose_generation;
        Some(ShownPose {
            bones: self.bone_ids.clone(),
            pose: self.drawn_pose.to_vec(),
            curves: self.drawn_curves.clone(),
        })
    }

    /// The curves of the pose drawn next.
    fn set_drawn_curves(&mut self, curves: &Curves) {
        if *curves != *self.drawn_curves {
            self.drawn_curves = Arc::new(curves.clone());
            self.pose_generation += 1;
        }
    }

    fn set_drawn_pose(&mut self, pose: Arc<[[[f32; 4]; 4]]>) {
        if pose != self.drawn_pose || self.pose_generation == 0 {
            self.drawn_pose = pose;
            self.pose_generation += 1;
        }
    }

    fn clear_pose(&mut self) {
        self.bone_world_pose = Arc::default();
        self.set_drawn_curves(&Curves::new());
        self.set_drawn_pose(Arc::default());
    }

    /// Advance the animation by `delta_seconds` and refresh the pose and palette.
    /// The engine calls this from [`run_animation_phase`] once per frame.
    pub fn advance(&mut self, delta_seconds: f32) {
        if let Err(error) = self.advance_notifies(delta_seconds) {
            self.playing = false;
            tracing::warn!(%error, "could not advance skeletal animation");
        }
    }

    /// One animation-phase step: begin playback on the first live frame, hold while
    /// notify events wait for delivery, otherwise advance.
    pub(crate) fn animation_phase_step(&mut self, delta_seconds: f32) {
        profiling::profile_scope!("Animation::step");
        if !self.anim.started {
            self.begin_notify_playback();
            self.anim.started = true;
        }
        self.restore_playback();
        if self.notify_playback.has_pending() {
            return;
        }
        self.advance(delta_seconds);
    }

    /// Whether its graph has parameters that follow how its character moves.
    pub(crate) fn follows_motion(&self) -> bool {
        let instance = self.anim.instance.as_ref();
        instance.is_some_and(|instance| instance.follows_motion())
    }

    /// Whether a phase of `seconds` is to say where its character stands: its
    /// graph follows how that moves, and its clocks may be due.
    pub(crate) fn asks_where_it_is(&self, seconds: f32) -> bool {
        let rate = self.playback_rate.abs();
        self.follows_motion() && !self.anim.share.waits_through(seconds, rate)
    }

    /// Its clocks move by `seconds`, and its character stands here. `None`:
    /// nobody looked, and the next one who does measures over these too.
    pub(crate) fn follow_motion(
        &mut self,
        stand: Option<skeletal_assets::runtime::trajectory::Stand>,
        held: skeletal_assets::runtime::anim_instance::Held,
        seconds: f32,
    ) {
        self.anim.unmeasured += seconds;
        if let (Some(instance), Some(stand)) = (self.anim.instance.as_mut(), stand) {
            instance.follow_motion(stand, held, std::mem::take(&mut self.anim.unmeasured));
        }
    }

    /// The track its pose searches follow, when it takes part in this animation
    /// phase and has any.
    pub(crate) fn track_mut(&mut self) -> Option<&mut skeletal_assets::runtime::trajectory::Track> {
        let searches = self.loaded_graph.as_ref()?.searches_poses();
        let instance = self.anim.instance.as_mut();
        let follows = searches && self.anim.steps;
        instance.filter(|_| follows).map(|i| &mut i.track)
    }

    /// The component left the live set (disabled or its owner is gone).
    pub(crate) fn animation_phase_stopped(&mut self) {
        self.anim.started = false;
        self.notify_playback.clear_pending();
        let cancelled = self
            .anim
            .instance
            .as_mut()
            .map(|i| {
                i.shutdown();
                std::mem::take(&mut i.report.montage_events)
            })
            .unwrap_or_default();
        self.anim.montage_events.extend(cancelled.iter().cloned());
        // teardown ends every active notify state once, and each Montage reports Cancelled
        self.notify_playback.end_all(EndReason::Teardown);
        self.notify_playback.push_lifecycle_events(&cancelled);
        self.clear_timeline();
        self.pending_root_motion = None;
        self.root_motion_moves.clear();
        self.physics_bone_overrides.clear();
        self.physics_pose = None;
        self.physics_blend_weight = None;
        // a re-enabled component rebuilds its instance
        self.anim.instance = None;
        self.anim.key = None;
    }

    fn internal_looping(&self) -> bool {
        self.legacy_looping
    }

    /// Start (or replace) the internal single-sequence player. The reference is
    /// kept under the compatibility key so it survives a save.
    pub fn play_sequence(
        &mut self,
        sequence: Option<AssetRef<AnimationSequenceAssetKind>>,
        looping: bool,
    ) {
        if self.legacy_animation != sequence {
            self.pending_seek = None;
            self.forget_sequence_time();
        }
        self.legacy_animation = sequence;
        self.legacy_looping = looping;
        self.attach_assets();
        self.playing = self.legacy_animation.is_some();
    }

    /// Show `sequence` at `seconds` and hold it there: the pose follows the
    /// given time instead of a clock, so gameplay can drive a hinge, a door or
    /// a landing gear from its own state. Calling it every frame is cheap; a
    /// time set while the sequence loads is applied when it has loaded.
    pub fn scrub_sequence(
        &mut self,
        sequence: AssetRef<AnimationSequenceAssetKind>,
        seconds: f64,
    ) -> Result<(), String> {
        let sequence = Some(sequence);
        if self.legacy_animation != sequence || self.legacy_looping {
            self.play_sequence(sequence, false);
        }
        self.playing = false;
        self.seek_animation(seconds)
    }

    /// Whether the named sequence is still loading (what is loaded, if
    /// anything, is the one played before it).
    pub(crate) fn sequence_loading(&self) -> bool {
        !self.animation_asset_id.is_zero() && self.bound_animation_id != self.animation_asset_id
    }

    /// Bring the animation instance in line with the loaded assets. Returns
    /// whether a new playback started (the assets changed): unaccepted notify
    /// events of the old playback are discarded then.
    pub(crate) fn ensure_runtime(&mut self) -> bool {
        let key = RuntimeKey {
            skeleton: ptr_of(&self.loaded_skeleton),
            graph: ptr_of(&self.loaded_graph),
            animation: ptr_of(&self.loaded_animation),
            looping: self.legacy_looping,
            reverse: self.playback_rate < 0.0,
        };
        if self.anim.key == Some(key) && self.anim.instance.is_some() {
            return false;
        }
        profiling::profile_scope!("Animation::ensure_runtime");
        let previous = self.anim.key;
        // the runtime skeleton: the mesh's, or an empty one so an animation can
        // still run its clock (and notifies) before a mesh has loaded
        if self.anim.skeleton.is_none() || self.anim.skeleton_source != key.skeleton {
            let (skeleton, bones) = rig::of(self.loaded_skeleton.as_ref());
            self.anim.skeleton = Some(skeleton);
            self.anim.bones = bones;
            self.anim.skeleton_source = key.skeleton;
            self.anim.montages.clear();
        }
        let skeleton = self.anim.skeleton.clone().expect("set above");
        let same_skeleton_now = previous.is_some_and(|p| p.skeleton == key.skeleton);

        let mut chosen: Option<Arc<CompiledGraph>> = None;
        let mut single = false;
        if let Some(graph) = &self.loaded_graph
            && graph.skeleton.id == skeleton.id
        {
            chosen = Some(graph.clone());
        }
        if chosen.is_none()
            && let Some(sequence) = &self.loaded_animation
        {
            let fits = skeleton.is_empty()
                || sequence
                    .skeleton
                    .as_ref()
                    .is_none_or(|id| id.as_str() == skeleton.id);
            if fits {
                let clip = match &self.anim.single_clip {
                    Some((ptr, clip)) if *ptr == key.animation && same_skeleton_now => clip.clone(),
                    _ => Arc::new(CompiledClip::compile_shared(sequence, &skeleton)),
                };
                self.anim.single_clip = Some((key.animation, clip.clone()));
                chosen = Some(single_sequence_graph(
                    skeleton.clone(),
                    clip,
                    self.legacy_looping,
                    key.reverse,
                ));
                single = true;
            }
        }
        let same_skeleton = previous.is_some_and(|p| p.skeleton == key.skeleton);
        let sequence_replaced = single && previous.is_none_or(|p| p.animation != key.animation);
        let mut cancelled: Vec<MontageEvent> = Vec::new();
        let mut instance = match self.anim.instance.take() {
            Some(existing) if same_skeleton && !sequence_replaced => existing,
            old => {
                // the Montages of a discarded instance are cancelled, and say so
                if let Some(mut old) = old {
                    old.shutdown();
                    let events = std::mem::take(&mut old.report.montage_events);
                    self.anim.montage_events.extend(events.iter().cloned());
                    cancelled.extend(events);
                }
                AnimInstance::new(skeleton.clone())
            }
        };
        instance.set_root_motion_mode(self.root_motion_mode.into());
        match chosen {
            Some(graph) => {
                if let Err(error) = instance.set_graph(graph) {
                    tracing::warn!(%error, "animation graph refused");
                    instance = AnimInstance::new(skeleton);
                }
            }
            None => instance.clear_graph(),
        }
        instance.refresh();
        if single {
            if sequence_replaced || same_skeleton {
                self.elapsed_seconds = 0.0;
            } else {
                // only the skeleton arrived: the clip stays where it was put
                instance.seek_single_sequence(f64::from(self.elapsed_seconds));
                instance.refresh();
            }
        }
        self.anim.instance = Some(instance);
        self.anim.key = Some(key);
        self.notify_playback.clear_pending();
        self.notify_playback.next_generation();
        self.notify_playback.push_lifecycle_events(&cancelled);
        true
    }

    /// Evaluate the animation instance's current pose: the physics-facing
    /// mesh-space transforms and the drawn pose the mesh shows.
    fn refresh_pose(&mut self) {
        self.reconcile_notify_playback();
        if self.loaded_skeleton.is_none() {
            self.clear_pose();
            return;
        }
        let held = self.physics_pose.is_some() || !self.physics_bone_overrides.is_empty();
        if self.anim.share.step.is_some() && !held {
            // It shows a pose with others ([`Self::find_shared`]).
            return;
        }
        let Some(instance) = self.anim.instance.as_mut() else {
            return;
        };
        let mut pose = instance.catch_up().clone();
        self.anim.share.shown = None;
        let Some(runtime) = &self.anim.skeleton else {
            return;
        };
        if pose.bones.len() != runtime.len() {
            self.clear_pose();
            return;
        }
        self.name_bones();
        if self.on_timeline() {
            self.with_timeline(Arc::make_mut(&mut pose));
        }
        self.set_drawn_curves(&pose.curves);
        let Some(runtime) = &self.anim.skeleton else {
            return;
        };
        // what physics reads is the animation's own pose; bones physics owns replace
        // theirs only in what is drawn
        self.bone_world_pose = runtime.to_shown_pose(&pose.bones);
        if !held {
            self.set_drawn_pose(self.bone_world_pose.clone());
            return;
        }
        let mesh_space = runtime.to_mesh_space(&pose.bones);
        let drawn = if self.physics_bone_overrides.is_empty() {
            mesh_space
        } else {
            // A bone keeps the animation's scale under its body.
            let owned: Vec<(usize, glam::Mat4)> = self
                .physics_bone_overrides
                .iter()
                .filter_map(|(bone, m)| {
                    let held = *mesh_space.get(*bone)?;
                    Some((*bone, keep_scale(glam::Mat4::from_cols_array_2d(m), held)))
                })
                .collect();
            runtime.to_mesh_space_with_overrides(&pose.bones, &owned)
        };
        let drawn = match (&self.physics_pose, self.physics_blend_weight.unwrap_or(1.0)) {
            (Some(physics), weight) if physics.len() == drawn.len() && weight > 0.0 => drawn
                .iter()
                .zip(physics)
                .map(|(animated, owned)| blend_mesh_space(animated, owned, weight))
                .collect(),
            _ => drawn,
        };
        self.set_drawn_pose(drawn.iter().map(|m| m.to_cols_array_2d()).collect());
    }

    /// Bring [`Self::bone_ids`] in line with the skeleton it plays on.
    fn name_bones(&mut self) {
        if !Arc::ptr_eq(&self.bone_ids, &self.anim.bones) {
            self.bone_ids = self.anim.bones.clone();
        }
    }

    /// Recompute [`Self::diagnostics`] from the resolved links.
    pub fn refresh_diagnostics(&mut self) {
        self.diagnostics = animation_link_diagnostics(
            self.skeleton.as_ref(),
            self.loaded_animation
                .as_deref()
                .and_then(|a| a.skeleton.as_ref())
                .map(|id| id.as_str().to_string()),
            self.legacy_animation.is_some(),
        );
        self.diagnostics
            .extend(self.graph_diagnostics.iter().cloned());
        if self.animation_graph.is_some() && self.loaded_graph.is_some() {
            if self.legacy_animation.is_some() {
                self.diagnostics.push(
                    Diagnostic::warning(
                        "component.sequence_shadowed_by_graph",
                        "The component names an animation graph and an old single sequence; the graph plays and the sequence is ignored",
                    )
                    .at("animation")
                    .repair("Remove the single sequence or use it inside the graph"),
                );
            }
            if let (Some(graph), Some(skeleton)) = (&self.loaded_graph, &self.skeleton)
                && graph.skeleton.id != skeleton.as_str()
            {
                self.diagnostics.push(
                        Diagnostic::error("component.graph_skeleton_mismatch", "The animation graph is for a different skeleton than the mesh, so it is not run")
                            .at("animation_graph")
                            .repair("Pick a graph made for the mesh's skeleton"),
                    );
            }
        }
        for d in &self.diagnostics {
            tracing::warn!(code = d.code, "{}", d.message);
        }
    }

    /// Replace the evaluated pose with articulated-body transforms in
    /// skeleton-local space, ordered like `loaded_skeleton.bones`. This also
    /// refreshes the drawn pose. Returns false if assets are not ready,
    /// the pose has the wrong number of bones, or any matrix is non-finite.
    /// While active, animation playback will not overwrite the physics pose.
    pub fn apply_physics_pose(&mut self, pose: Vec<[[f32; 4]; 4]>) -> bool {
        let Some(skeleton) = &self.loaded_skeleton else {
            return false;
        };
        if pose.len() != skeleton.bones.len()
            || pose
                .iter()
                .flatten()
                .flatten()
                .any(|value| !value.is_finite())
        {
            return false;
        }
        self.physics_pose = Some(pose.iter().map(glam::Mat4::from_cols_array_2d).collect());
        if self.anim.instance.is_some() {
            self.refresh_pose();
        } else {
            self.publish_physics_only();
        }
        true
    }

    /// The physics pose is the whole drawn pose when there is no animation instance to blend with.
    fn publish_physics_only(&mut self) {
        let (Some(skeleton), Some(pose)) = (&self.loaded_skeleton, &self.physics_pose) else {
            return;
        };
        let bones: Vec<String> = skeleton.bones.iter().map(|bone| bone.id.clone()).collect();
        if !self.bone_ids.iter().eq(bones.iter()) {
            self.bone_ids = bones.into();
        }
        self.bone_world_pose = pose.iter().map(|m| m.to_cols_array_2d()).collect();
        let drawn = self.bone_world_pose.clone();
        self.set_drawn_pose(drawn);
    }

    /// How much of the drawn pose the whole-skeleton physics pose replaces, 0 (none) to 1
    /// (all, the default once a pose is applied). The animation advances at every weight, so
    /// handing the pose back is a blend, not a restart. False for a non-finite weight.
    pub fn set_physics_blend_weight(&mut self, weight: f32) -> bool {
        if !weight.is_finite() {
            return false;
        }
        self.physics_blend_weight = Some(weight.clamp(0.0, 1.0));
        if self.physics_pose.is_some() && self.anim.instance.is_some() {
            self.refresh_pose();
        }
        true
    }

    pub fn physics_blend_weight(&self) -> f32 {
        if self.physics_pose.is_some() {
            self.physics_blend_weight.unwrap_or(1.0)
        } else {
            0.0
        }
    }
    /// The policy the component applies to the root motion of each advance.
    pub fn root_motion_policy(&self) -> RootMotionPolicy {
        RootMotionPolicy {
            mode: self.root_motion_mode.into(),
            translation: [true, self.root_motion_vertical, true],
            rotation: self.root_motion_rotation.into(),
        }
    }

    /// The owner move the latest advance asks for, once: the engine applies it in
    /// the animation phase. `None` when there is nothing to apply.
    /// The moves logged since the last call, oldest first. Empty for roles that do not log.
    pub fn drain_root_motion_moves(&mut self) -> Vec<RootMotionMove> {
        std::mem::take(&mut self.root_motion_moves)
    }

    pub(crate) fn take_root_motion(&mut self) -> Option<RootMotion> {
        self.pending_root_motion
            .take()
            .filter(|delta| !delta.is_identity())
    }

    // ---- physics ownership of bones ----------------------------------------------------

    /// Physics owns these bones: each entry is a skeleton bone index and its
    /// mesh-space matrix (column-major, like [`Self::bone_world_pose`]). They
    /// replace the animated bones in the published skin palette, their
    /// descendants follow them, and the animation keeps running for every other
    /// bone. `bone_world_pose` stays the animation's own pose (it is what physics
    /// reads next frame), so there is no feedback loop and no second writer: the
    /// rig calls this once per frame after the simulation, and this component is
    /// the only thing that writes the palette. An empty list returns every bone
    /// to the animation. False when the assets are not ready or an entry is bad.
    pub fn apply_physics_bones(&mut self, bones: Vec<(usize, [[f32; 4]; 4])>) -> bool {
        let Some(runtime) = self.anim.skeleton.as_ref() else {
            return false;
        };
        if bones
            .iter()
            .any(|(bone, m)| *bone >= runtime.len() || m.iter().flatten().any(|v| !v.is_finite()))
        {
            return false;
        }
        self.physics_bone_overrides = bones;
        self.refresh_pose();
        true
    }

    /// Number of bones physics owns through [`Self::apply_physics_bones`].
    pub fn physics_owned_bones(&self) -> usize {
        self.physics_bone_overrides.len()
    }

    /// Return pose ownership to the animation player and refresh its current
    /// frame immediately.
    pub fn clear_physics_pose(&mut self) {
        self.physics_pose = None;
        self.physics_blend_weight = None;
        self.physics_bone_overrides.clear();
        self.refresh_pose();
    }

    // ---- gameplay API: parameters and Montages ---------------------------------------

    /// The component's animation instance (graph state, parameters, Montages, pose).
    pub fn animation(&self) -> Option<&AnimInstance> {
        self.anim.instance.as_ref()
    }

    /// Write a graph parameter. Names and types are validated against the running
    /// graph; the value is read by the next animation phase.
    pub fn set_animation_parameter(
        &mut self,
        name: &str,
        value: AnimValue,
    ) -> Result<(), ParamError> {
        self.ensure_runtime();
        match self.anim.instance.as_mut() {
            Some(instance) => instance.set_parameter(name, value.clone())?,
            None => return Err(ParamError::Unknown(name.to_string())),
        }
        self.note_parameter(name, &value);
        Ok(())
    }

    pub fn set_animation_float(&mut self, name: &str, value: f32) -> Result<(), ParamError> {
        self.set_animation_parameter(name, AnimValue::Float(value))
    }
    pub fn set_animation_bool(&mut self, name: &str, value: bool) -> Result<(), ParamError> {
        self.set_animation_parameter(name, AnimValue::Bool(value))
    }
    pub fn set_animation_int(&mut self, name: &str, value: i32) -> Result<(), ParamError> {
        self.set_animation_parameter(name, AnimValue::Int(value))
    }
    pub fn set_animation_vector(&mut self, name: &str, value: [f32; 3]) -> Result<(), ParamError> {
        self.set_animation_parameter(name, AnimValue::Vector(glam::Vec3::from_array(value)))
    }

    /// Play a Montage asset on this component. The montage is compiled for the
    /// mesh's skeleton on first use and cached. Reads project files on a cache miss.
    pub fn play_montage(
        &mut self,
        montage: &AssetRef<AnimationMontageAssetKind>,
        rate: f32,
        section: Option<&str>,
    ) -> Result<MontageHandle, String> {
        self.ensure_runtime();
        let skeleton = self
            .anim
            .skeleton
            .clone()
            .ok_or("the component has no skeleton to pose")?;
        let compiled = self.compiled_montage(montage.as_str(), &skeleton)?;
        self.play_compiled_montage(compiled, rate, section)
            .map_err(|e| format!("{e:?}"))
    }

    /// Play without saying it to anyone: what a server said is played.
    pub(crate) fn start_montage(
        &mut self,
        montage: &str,
        rate: f32,
    ) -> Result<MontageHandle, String> {
        self.ensure_runtime();
        let skeleton = self
            .anim
            .skeleton
            .clone()
            .ok_or("the component has no skeleton to pose")?;
        let compiled = self.compiled_montage(montage, &skeleton)?;
        let instance = self.anim.instance.as_mut().ok_or("it does not animate")?;
        instance
            .montages
            .play(compiled, rate, None)
            .map_err(|e| format!("{e:?}"))
    }

    fn compiled_montage(
        &mut self,
        montage: &str,
        skeleton: &Arc<RuntimeSkeleton>,
    ) -> Result<Arc<CompiledMontage>, String> {
        Ok(match self.anim.montages.get(montage) {
            Some(m) => m.clone(),
            None => {
                let source = ProjectAnimSource::open().ok_or("no project is open")?;
                let m = compile_montage(montage, skeleton, &source).map_err(|d| {
                    d.into_iter()
                        .map(|d| d.message)
                        .collect::<Vec<_>>()
                        .join("; ")
                })?;
                self.anim.montages.insert(montage.to_string(), m.clone());
                m
            }
        })
    }

    /// Play an already compiled Montage (hosts that load assets themselves).
    pub fn play_compiled_montage(
        &mut self,
        montage: Arc<CompiledMontage>,
        rate: f32,
        section: Option<&str>,
    ) -> Result<MontageHandle, PlayRefused> {
        self.ensure_runtime();
        let instance = self
            .anim
            .instance
            .as_mut()
            .ok_or(PlayRefused::InvalidRate)?;
        let id = montage.id.clone();
        let handle = instance.montages.play(montage, rate, section)?;
        let position = instance.montages.get(handle).map_or(0.0, |m| m.position);
        self.montage_net.played(handle, &id, position as f32, rate);
        Ok(handle)
    }

    pub fn stop_montage(&mut self, handle: MontageHandle, blend_out: Option<f32>) -> bool {
        let stopped = self
            .anim
            .instance
            .as_mut()
            .is_some_and(|i| i.montages.stop(handle, blend_out));
        if stopped {
            self.montage_net.change(handle, Change::Stop(blend_out));
        }
        stopped
    }

    pub fn stop_montage_group(&mut self, group: &str, blend_out: Option<f32>) -> usize {
        let Some(instance) = self.anim.instance.as_mut() else {
            return 0;
        };
        let of_group = instance.montages.instances().iter();
        let handles: Vec<_> = of_group
            .filter(|m| m.montage.group == group)
            .map(|m| m.handle)
            .collect();
        for handle in handles {
            self.montage_net.change(handle, Change::Stop(blend_out));
        }
        instance.montages.stop_group(group, blend_out)
    }

    pub fn pause_montage(&mut self, handle: MontageHandle, paused: bool) -> bool {
        let found = self
            .anim
            .instance
            .as_mut()
            .is_some_and(|i| i.montages.pause(handle, paused));
        if found {
            self.montage_net.change(handle, Change::Pause(paused));
        }
        found
    }

    pub fn set_montage_rate(
        &mut self,
        handle: MontageHandle,
        rate: f32,
    ) -> Result<(), PlayRefused> {
        self.anim
            .instance
            .as_mut()
            .ok_or(PlayRefused::InvalidRate)?
            .montages
            .set_rate(handle, rate)?;
        self.montage_net.change(handle, Change::Rate(rate));
        Ok(())
    }

    pub fn jump_to_montage_section(
        &mut self,
        handle: MontageHandle,
        section: &str,
    ) -> Result<(), PlayRefused> {
        self.anim
            .instance
            .as_mut()
            .ok_or_else(|| PlayRefused::UnknownSection(section.to_string()))?
            .montages
            .jump_to_section(handle, section)?;
        self.montage_net.change(handle, Change::Jump);
        Ok(())
    }

    pub fn set_montage_next_section(
        &mut self,
        handle: MontageHandle,
        section: &str,
        next: &str,
    ) -> Result<(), PlayRefused> {
        self.anim
            .instance
            .as_mut()
            .ok_or_else(|| PlayRefused::UnknownSection(section.to_string()))?
            .montages
            .set_next_section(handle, section, next)?;
        self.montage_net.change(handle, Change::Next(section, next));
        Ok(())
    }

    /// Montage lifecycle events (started, section changes, blend out, result) since
    /// the last call, in order. Delivery as component-scoped Blueprint events is Phase 3.
    pub fn take_montage_events(&mut self) -> Vec<MontageEvent> {
        std::mem::take(&mut self.anim.montage_events)
    }

    /// Root motion produced by the latest animation update, in the owner's space.
    /// The engine applies the part the component's root motion mode selects to the
    /// owner's transform in the animation phase (see `root_motion_policy`).
    pub fn animation_root_motion(&self) -> skeletal_assets::runtime::pose::RootMotion {
        self.anim
            .instance
            .as_ref()
            .map_or(skeletal_assets::runtime::pose::RootMotion::IDENTITY, |i| {
                i.report.root_motion
            })
    }
}

/// Problems with an animator's asset links, as repairable diagnostics.
///
/// `animation_skeleton` is the skeleton id of the loaded animation, if loaded.
pub(crate) fn animation_link_diagnostics(
    mesh_skeleton: Option<&AssetRef<SkeletonAssetKind>>,
    animation_skeleton: Option<String>,
    has_animation: bool,
) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    if has_animation
        && let (Some(animation), Some(mesh)) = (animation_skeleton, mesh_skeleton)
        && animation != mesh.as_str()
    {
        out.push(
            Diagnostic::error(
                "component.animation_skeleton_mismatch",
                "The animation is for a different skeleton than the mesh, so it is not played",
            )
            .at("animation")
            .repair("Pick an animation made for the mesh's skeleton"),
        );
    }
    out
}

/// The project file a typed reference resolves to, through the file index. An
/// animator asks again on every write of it, so the answer is kept until the
/// asset links change.
fn path_for_ref<K: AssetKind>(reference: &AssetRef<K>) -> Option<PathBuf> {
    let root = PathBuf::from(engine_state::get_project_path()?);
    engine_fs::asset_file_for_id(&root, K::KIND, reference.as_str())
}

/// Ask what attaching the animator saved as `data` asks about its files, on a
/// level's loader thread (`AssetReadAheadRegistration`).
pub fn read_assets_ahead(class_name: &str, data: &Value) {
    if class_name != ANIMATION_COMPONENT {
        return;
    }
    let named = |key: &str| data.get(key).and_then(Value::as_str);
    if let Some(graph) =
        named("animation_graph").and_then(AssetRef::<AnimationGraphAssetKind>::parse)
    {
        path_for_ref(&graph);
    }
    if let Some(sequence) =
        named("animation").and_then(AssetRef::<AnimationSequenceAssetKind>::parse)
    {
        path_for_ref(&sequence);
    }
}

fn asset_id_for_ref<K: AssetKind>(reference: Option<&AssetRef<K>>) -> AssetId {
    let Some(path) = reference.and_then(path_for_ref) else {
        return AssetId::ZERO;
    };
    AssetId::declare(K::KIND, &path.to_string_lossy())
}

pub fn register_animation_assets() {
    static REGISTER: std::sync::Once = std::sync::Once::new();
    REGISTER.call_once(|| {
        pulsar_scenedb::register_loader(SkeletonAssetKind::KIND, load_skeleton);
        pulsar_scenedb::register_loader(ANIMATION_SEQUENCE_ASSET_KIND, load_animation_sequence);
        pulsar_scenedb::register_loader(ANIMATION_GRAPH_ASSET_KIND, load_animation_graph);
        pulsar_scenedb::register_binding::<AnimationComponent>(
            SkeletonAssetKind::KIND,
            bind_skeleton,
        );
        pulsar_scenedb::register_binding::<AnimationComponent>(
            ANIMATION_SEQUENCE_ASSET_KIND,
            bind_animation_sequence,
        );
        pulsar_scenedb::register_binding::<AnimationComponent>(
            ANIMATION_GRAPH_ASSET_KIND,
            bind_animation_graph,
        );
    });
}

fn load_skeleton(source: &str) -> Result<AssetPayload, String> {
    let skeleton = skeletal_assets::assets::load_skeleton_asset(Path::new(source))
        .map_err(|e| e.to_string())?;
    Ok(Arc::new(LoadedSkeleton(Arc::new(skeleton))))
}

fn load_animation_sequence(source: &str) -> Result<AssetPayload, String> {
    let animation = notifies::load_sequence_for_events(Path::new(source))?;
    Ok(Arc::new(LoadedAnimationSequence(Arc::new(animation))))
}

/// Compile the graph with everything it names, in the project the engine has open.
/// A graph that does not compile still loads: the payload carries the diagnostics.
fn compile_graph_file(
    source: &str,
    project: &ProjectAnimSource,
) -> Result<LoadedAnimationGraph, String> {
    let text = skeletal_assets::assets::read_text(Path::new(source))
        .map_err(|e| format!("could not read animation graph '{source}': {e}"))?;
    let asset = skeletal_assets::anim_graph::AnimationGraphAsset::parse(&text)
        .map_err(|e| format!("could not decode animation graph '{source}': {e}"))?;
    let out = compile_graph(&asset, project);
    let graph = out.graph.as_deref();
    Ok(LoadedAnimationGraph {
        dependency_paths: graph
            .map(|graph| dependency_paths_in(project.root(), graph).into())
            .unwrap_or_default(),
        graph: out.graph,
        diagnostics: out.diagnostics,
        unresolved: project.unresolved(),
    })
}

fn load_animation_graph(source: &str) -> Result<AssetPayload, String> {
    let project =
        ProjectAnimSource::open().ok_or("no project is open to resolve the graph's assets")?;
    compile_graph_file(source, &project).map(|loaded| Arc::new(loaded) as AssetPayload)
}

/// Canonical source paths of the assets a compiled graph depends on.
fn dependency_paths_in(root: &Path, graph: &CompiledGraph) -> Vec<String> {
    let Some(index) = engine_fs::open_project_file_index(root).ok().flatten() else {
        return Vec::new();
    };
    let mut paths: Vec<String> = graph
        .dependencies
        .iter()
        .filter_map(|(kind, id)| index.path_for_asset_id_kind(kind, id).ok().flatten())
        .map(|path| animation_source_for_file(&root.join(path)))
        .collect();
    paths.sort();
    paths.dedup();
    paths
}

/// An animation asset file changed on disk (the engine's asset-update path calls
/// this with its path). Every component whose running graph depends on the file
/// recompiles that graph in place: node state (clocks, state machine states,
/// parameters) survives for nodes that still exist, notify states that were
/// active end with the reason `reload`, and Montages compile afresh the next
/// time they are played (an instance already playing finishes with the version it
/// started with). Returns how many components recompiled. The graph file itself
/// and sequences held directly by a component reload through SceneDB
/// (`World::asset_source_changed`).
///
/// Each graph compiles once, however many animators run it, and they go on
/// sharing it.
pub fn reload_animation_dependencies(world: &mut World, changed: &Path) -> usize {
    let mut project = None;
    let mut compiled = HashMap::new();
    reload_dependants(world, changed, |player| {
        let Some(source) = player.graph_source_path.clone() else {
            return false;
        };
        let loaded = compiled.entry(source).or_insert_with_key(|source| {
            let project = project.get_or_insert_with(ProjectAnimSource::open);
            recompile_graph_file(source, project.as_ref()?)
        });
        loaded
            .clone()
            .is_some_and(|loaded| player.run_graph(loaded))
    })
}

fn recompile_graph_file(source: &str, project: &ProjectAnimSource) -> Option<LoadedAnimationGraph> {
    compile_graph_file(source, project)
        .inspect_err(|error| {
            tracing::warn!(%error, "could not recompile the animation graph after an asset changed");
        })
        .ok()
}

/// Whether `path` is a file animation graphs, Montages or poses are built from.
pub fn is_animation_asset_file(path: &Path) -> bool {
    use pulsar_reflection::{
        BlendSpaceAssetKind, IkRetargeterAssetKind, IkRigAssetKind, PoseDatabaseAssetKind,
        RetargetProfileAssetKind,
    };
    let Some(extension) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let known = |extensions: &[&str]| extensions.iter().any(|e| e.eq_ignore_ascii_case(extension));
    known(SkeletonAssetKind::EXTENSIONS)
        || known(AnimationSequenceAssetKind::EXTENSIONS)
        || known(AnimationMontageAssetKind::EXTENSIONS)
        || known(AnimationGraphAssetKind::EXTENSIONS)
        || known(BlendSpaceAssetKind::EXTENSIONS)
        || known(RetargetProfileAssetKind::EXTENSIONS)
        || known(IkRigAssetKind::EXTENSIONS)
        || known(IkRetargeterAssetKind::EXTENSIONS)
        || known(PoseDatabaseAssetKind::EXTENSIONS)
}

/// The engine's asset-change hook: an animation asset file changed, so every
/// running graph that depends on it recompiles ([`reload_animation_dependencies`]).
/// Other files (textures, meshes) are none of the animator's business.
pub fn animation_asset_changed(world: &mut World, changed: &Path) -> usize {
    if !is_animation_asset_file(changed) {
        return 0;
    }
    crate::timeline_driver::forget(changed);
    reload_animation_dependencies(world, changed)
}

fn reload_dependants(
    world: &mut World,
    changed: &Path,
    mut recompile: impl FnMut(&mut AnimationComponent) -> bool,
) -> usize {
    let changed = animation_source_for_file(changed);
    let mut recompiled = 0;
    for (_, player) in world.query_mut::<&mut AnimationComponent>() {
        player.anim.montages.clear();
        if player.graph_dependency_paths.contains(&changed) && recompile(player) {
            recompiled += 1;
        }
    }
    recompiled
}

fn path_for_ref_opt<K: AssetKind>(reference: Option<&AssetRef<K>>) -> Option<String> {
    path_for_ref(reference?).map(|path| animation_source_for_file(&path))
}

impl AnimationComponent {
    /// Compile its graph's file in `project` and run that.
    #[cfg(test)]
    pub(crate) fn recompile_graph_in(&mut self, project: &ProjectAnimSource) -> bool {
        let source = self.graph_source_path.clone();
        source
            .and_then(|source| recompile_graph_file(&source, project))
            .is_some_and(|loaded| self.run_graph(loaded))
    }

    /// Swap a newly compiled graph in place of the running one. False when it
    /// did not compile: the running graph then stays as it was, and the
    /// diagnostics say why.
    pub(crate) fn run_graph(&mut self, loaded: LoadedAnimationGraph) -> bool {
        let compiled = loaded.graph.is_some();
        self.graph_diagnostics = loaded.diagnostics;
        self.graph_unresolved = loaded.unresolved;
        if compiled {
            self.graph_dependency_paths = loaded.dependency_paths;
            self.loaded_graph = loaded.graph;
            // swaps the graph into the running instance and ends notify states as `reload`
            self.refresh_pose();
        }
        self.refresh_diagnostics();
        compiled
    }

    /// Resolve an animation asset the way Blueprint nodes name it: a stable
    /// asset id, or the file name of a `what` in the project when it is unique.
    fn asset_named<K: AssetKind>(name: &str, what: &str) -> Result<AssetRef<K>, String> {
        if let Some(reference) = AssetRef::parse(name) {
            return Ok(reference);
        }
        let root = engine_state::get_project_path()
            .map(PathBuf::from)
            .ok_or("no project is open")?;
        let index = engine_fs::open_project_file_index(&root)
            .ok()
            .flatten()
            .ok_or("the project has no asset index")?;
        let mut found = index
            .assets_of_kind(K::KIND)
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, path)| {
                Path::new(path)
                    .file_stem()
                    .is_some_and(|stem| stem.to_string_lossy().eq_ignore_ascii_case(name))
            });
        match (found.next(), found.next()) {
            (Some((id, _)), None) => {
                AssetRef::parse(&id).ok_or_else(|| format!("`{id}` is not a valid asset id"))
            }
            (None, _) => Err(format!("no {what} named `{name}` in this project")),
            _ => Err(format!(
                "more than one {what} is named `{name}`; use its asset id"
            )),
        }
    }

    /// The named sequence resolves to a file of the project.
    fn sequence_in_project(&self) -> Result<(), String> {
        match &self.legacy_animation {
            Some(sequence) if self.animation_asset_id.is_zero() => Err(format!(
                "sequence `{}` is not in this project",
                sequence.as_str()
            )),
            _ => Ok(()),
        }
    }

    /// The single-sequence player can be driven: no graph takes its place.
    fn plays_single_sequences(&self) -> Result<(), String> {
        match self.animation_graph {
            None => Ok(()),
            Some(_) => Err(
                "the component runs an animation graph, which owns its clips' time; \
                 clear the graph to play a sequence directly"
                    .into(),
            ),
        }
    }
}

/// The skeletal mesh component a script or Blueprint reference names: the
/// instance itself, or the first one on its owner object.
pub(crate) fn player_instance(world: &World, entity: Entity) -> Result<Entity, String> {
    if world.get::<AnimationComponent>(entity).is_some() {
        return Ok(entity);
    }
    let owner = pulsar_scene_model::attachments::owner_of(world, entity).unwrap_or(entity);
    pulsar_world_registry::instances::resolve_instance(world, owner, ANIMATION_COMPONENT, 0)
        .ok_or_else(|| "the object has no animation component".into())
}

fn player_mut(
    world: &mut World,
    entity: Entity,
) -> Result<pulsar_scenedb::Mut<'_, AnimationComponent>, String> {
    let instance = player_instance(world, entity)?;
    world
        .get_mut::<AnimationComponent>(instance)
        .ok_or_else(|| "the object has no animation component".into())
}

fn montage_handle(instance: i64) -> Result<MontageHandle, String> {
    u64::try_from(instance)
        .map(MontageHandle)
        .map_err(|_| "a Montage instance is a non-negative handle".to_string())
}

fn param_error(error: ParamError) -> String {
    match error {
        ParamError::Unknown(name) => format!("the animation graph has no parameter `{name}`"),
        ParamError::WrongType { name, expected } => {
            format!("graph parameter `{name}` is a {expected:?}, not the value type of this node")
        }
        ParamError::NotFinite(name) => format!("graph parameter `{name}` needs a finite value"),
    }
}

fn refused(error: PlayRefused) -> String {
    match error {
        PlayRefused::GroupBusy { by } => format!("the Montage group is busy (instance {})", by.0),
        PlayRefused::LowerPriority { by } => {
            format!("Montage instance {} has equal or higher priority", by.0)
        }
        PlayRefused::UnknownSection(name) => format!("the Montage has no section `{name}`"),
        PlayRefused::InvalidRate => "a Montage rate must be finite and non-zero".to_string(),
    }
}

/// Blueprint and script surface of the animation instance. Every node validates
/// its input and reports a precise error; commands apply in the next animation
/// phase, in call order.
#[pulsar_scenedb::component_methods]
impl AnimationComponent {
    /// Hold the object named `object` (by name or id) at a socket or bone of
    /// this character's skeleton. It follows the pose until detached.
    #[world_method(category = "Animation|Sockets")]
    fn anim_attach_to_socket(
        world: &mut World,
        entity: Entity,
        object: String,
        socket: String,
    ) -> Result<(), String> {
        let holder = crate::sockets::holder_of(world, entity)?;
        crate::sockets::attach(world, holder, &object, &socket)
    }

    /// Let go of the object named `object`, where it is. False if this
    /// character was not holding it.
    #[world_method(category = "Animation|Sockets")]
    fn anim_detach_from_socket(
        world: &mut World,
        entity: Entity,
        object: String,
    ) -> Result<bool, String> {
        let holder = crate::sockets::holder_of(world, entity)?;
        crate::sockets::detach(world, holder, &object)
    }

    /// Set a float parameter of the running animation graph.
    #[world_method(category = "Animation|Graph")]
    fn anim_set_float(
        world: &mut World,
        entity: Entity,
        name: String,
        value: f32,
    ) -> Result<(), String> {
        player_mut(world, entity)?
            .set_animation_float(&name, value)
            .map_err(param_error)
    }

    /// Set a bool parameter of the running animation graph.
    #[world_method(category = "Animation|Graph")]
    fn anim_set_bool(
        world: &mut World,
        entity: Entity,
        name: String,
        value: bool,
    ) -> Result<(), String> {
        player_mut(world, entity)?
            .set_animation_bool(&name, value)
            .map_err(param_error)
    }

    /// Set an int parameter of the running animation graph.
    #[world_method(category = "Animation|Graph")]
    fn anim_set_int(
        world: &mut World,
        entity: Entity,
        name: String,
        value: i32,
    ) -> Result<(), String> {
        player_mut(world, entity)?
            .set_animation_int(&name, value)
            .map_err(param_error)
    }

    /// Set a vector parameter of the running animation graph.
    #[world_method(category = "Animation|Graph")]
    fn anim_set_vector(
        world: &mut World,
        entity: Entity,
        name: String,
        value: glam::Vec3,
    ) -> Result<(), String> {
        player_mut(world, entity)?
            .set_animation_vector(&name, value.to_array())
            .map_err(param_error)
    }

    /// Play one animation sequence (an asset id, or the file name of a unique
    /// sequence) from its start. For components without an animation graph.
    #[world_method(category = "Animation|Sequence")]
    fn anim_play_sequence(
        world: &mut World,
        entity: Entity,
        sequence: String,
        looping: bool,
    ) -> Result<(), String> {
        let reference = AnimationComponent::asset_named(&sequence, "sequence")?;
        let mut player = player_mut(world, entity)?;
        player.plays_single_sequences()?;
        player.play_sequence(Some(reference), looping);
        player.sequence_in_project()?;
        player.note_sequence_time(0.0);
        player.seek_animation(0.0)
    }

    /// Show one animation sequence at `seconds` and hold it there: set the time
    /// every frame to scrub it. A time past the end shows the end.
    #[world_method(category = "Animation|Sequence")]
    fn anim_scrub_sequence(
        world: &mut World,
        entity: Entity,
        sequence: String,
        seconds: f32,
    ) -> Result<(), String> {
        let reference = AnimationComponent::asset_named(&sequence, "sequence")?;
        let mut player = player_mut(world, entity)?;
        player.plays_single_sequences()?;
        player.scrub_sequence(reference, f64::from(seconds))?;
        player.note_sequence_time(seconds);
        player.sequence_in_project()
    }

    /// Move the sequence the component plays to `seconds`; it goes on from
    /// there if it is playing. A looping sequence wraps around its length.
    #[world_method(category = "Animation|Sequence")]
    fn anim_set_sequence_time(
        world: &mut World,
        entity: Entity,
        seconds: f32,
    ) -> Result<(), String> {
        let mut player = player_mut(world, entity)?;
        player.plays_single_sequences()?;
        if player.legacy_animation.is_none() {
            return Err("the component plays no sequence".into());
        }
        player.seek_animation(f64::from(seconds))?;
        player.note_sequence_time(seconds);
        Ok(())
    }

    /// Play a Montage (an asset id, or the file name of a unique Montage) from its
    /// first section or from `section`. Returns the instance handle the other
    /// Montage nodes take. Fails when the group's interruption policy refuses it.
    #[world_method(category = "Animation|Montage")]
    fn anim_play_montage(
        world: &mut World,
        entity: Entity,
        montage: String,
        rate: f32,
        section: String,
    ) -> Result<i64, String> {
        let reference = AnimationComponent::asset_named(&montage, "Montage")?;
        let mut player = player_mut(world, entity)?;
        let section = (!section.is_empty()).then_some(section.as_str());
        player
            .play_montage(&reference, rate, section)
            .map(|handle| handle.0 as i64)
    }

    /// Stop one Montage instance, blending out over `blend_out` seconds (negative
    /// uses the Montage's own blend-out).
    #[world_method(category = "Animation|Montage")]
    fn anim_stop_montage(
        world: &mut World,
        entity: Entity,
        instance: i64,
        blend_out: f32,
    ) -> Result<bool, String> {
        let handle = montage_handle(instance)?;
        Ok(player_mut(world, entity)?.stop_montage(
            handle,
            (blend_out >= 0.0 && blend_out.is_finite()).then_some(blend_out),
        ))
    }

    /// Stop every Montage of a group. Returns how many were stopped.
    #[world_method(category = "Animation|Montage")]
    fn anim_stop_montage_group(
        world: &mut World,
        entity: Entity,
        group: String,
        blend_out: f32,
    ) -> Result<i64, String> {
        let blend = (blend_out >= 0.0 && blend_out.is_finite()).then_some(blend_out);
        Ok(player_mut(world, entity)?.stop_montage_group(&group, blend) as i64)
    }

    /// Pause or resume one Montage instance (its clock and notifies hold).
    #[world_method(category = "Animation|Montage")]
    fn anim_pause_montage(
        world: &mut World,
        entity: Entity,
        instance: i64,
        paused: bool,
    ) -> Result<bool, String> {
        let handle = montage_handle(instance)?;
        Ok(player_mut(world, entity)?.pause_montage(handle, paused))
    }

    /// Jump a Montage instance to the start of a section.
    #[world_method(category = "Animation|Montage")]
    fn anim_jump_to_section(
        world: &mut World,
        entity: Entity,
        instance: i64,
        section: String,
    ) -> Result<(), String> {
        let handle = montage_handle(instance)?;
        player_mut(world, entity)?
            .jump_to_montage_section(handle, &section)
            .map_err(refused)
    }

    /// Change which section follows `section` for this Montage instance only.
    #[world_method(category = "Animation|Montage")]
    fn anim_set_next_section(
        world: &mut World,
        entity: Entity,
        instance: i64,
        section: String,
        next: String,
    ) -> Result<(), String> {
        let handle = montage_handle(instance)?;
        player_mut(world, entity)?
            .set_montage_next_section(handle, &section, &next)
            .map_err(refused)
    }

    /// Set the play rate of a Montage instance; negative plays it backwards.
    #[world_method(category = "Animation|Montage")]
    fn anim_set_montage_rate(
        world: &mut World,
        entity: Entity,
        instance: i64,
        rate: f32,
    ) -> Result<(), String> {
        let handle = montage_handle(instance)?;
        player_mut(world, entity)?
            .set_montage_rate(handle, rate)
            .map_err(refused)
    }

    /// Whether an instance is still playing (blending in, playing or blending out).
    #[world_method(pure, category = "Animation|Montage")]
    fn anim_is_montage_playing(
        world: &World,
        entity: Entity,
        instance: i64,
    ) -> Result<bool, String> {
        let handle = montage_handle(instance)?;
        let instance = player_instance(world, entity)?;
        let player = world
            .get::<AnimationComponent>(instance)
            .ok_or("the object has no animation component")?;
        Ok(player
            .animation()
            .is_some_and(|a| a.montages.get(handle).is_some()))
    }
}
fn bind_skeleton(component: &mut AnimationComponent, view: &AssetView) {
    if view.id != component.skeleton_asset_id {
        return;
    }
    component.loaded_skeleton = view
        .payload::<LoadedSkeleton>()
        .map(|loaded| loaded.0.clone());
    component.refresh_pose();
}

fn bind_animation_sequence(component: &mut AnimationComponent, view: &AssetView) {
    if view.id != component.animation_asset_id {
        return;
    }
    component.loaded_animation = view
        .payload::<LoadedAnimationSequence>()
        .map(|loaded| loaded.0.clone());
    component.bound_animation_id = view.id;
    if component.loaded_animation.is_some() {
        let at = component.pending_seek.take().unwrap_or(0.0);
        let _ = component.seek_animation(at);
    } else {
        // not there (yet): a time set meanwhile still waits for it
        let _ = component.seek_animation(0.0);
        component.bound_animation_id = AssetId::ZERO;
    }
}

fn bind_animation_graph(component: &mut AnimationComponent, view: &AssetView) {
    if view.id != component.animation_graph_id {
        return;
    }
    match view.payload::<LoadedAnimationGraph>() {
        Some(loaded) => {
            component.loaded_graph = loaded.graph.clone();
            component.graph_diagnostics = loaded.diagnostics.clone();
            component.graph_unresolved = loaded.unresolved.clone();
            component.graph_dependency_paths = loaded.dependency_paths.clone();
            component.graph_source_path = path_for_ref_opt(component.animation_graph.as_ref());
        }
        None => {
            component.loaded_graph = None;
            component.graph_diagnostics.clear();
            component.graph_dependency_paths = Arc::default();
            component.graph_unresolved.clear();
        }
    }
    component.refresh_pose();
    component.refresh_diagnostics();
}

/// The world counts the assets an animator resolved (its skeleton, graph and
/// old single sequence) as its references and binds them when they load.
///
/// The ids are the ones [`AnimationComponent::attach_assets`] stored: SceneDB
/// calls this on both sides of every write, so it resolves nothing. Whoever
/// writes a link attaches; [`relink_animators`] follows the file index.
fn collect_animation_assets(
    value: *const (),
    out: &mut Vec<pulsar_scenedb::handle_ledger::HandleId>,
) {
    // SAFETY: SceneDB reaches this only through `AnimationComponent`'s own
    // `ComponentId`, with a pointer to a live value.
    let component = unsafe { &*(value as *const AnimationComponent) };
    register_animation_assets();
    for id in [
        component.skeleton_asset_id,
        component.animation_asset_id,
        component.animation_graph_id,
    ] {
        out.push(id.handle());
    }
}

pulsar_scenedb::pulsar_reflection::inventory::submit! {
    pulsar_scenedb::handle_ledger::HandleLedgerRegistration {
        component_id: pulsar_scenedb::component_id::<AnimationComponent>,
        collect_from_value: collect_animation_assets,
    }
}

fn decode_animation_component(data: &Value) -> Result<AnimationComponent, String> {
    let mut component: AnimationComponent = pulsar_world_registry::decode_json(data)?;
    component.attach_assets();
    component.restore_playback = component.saved_playback.is_some();
    Ok(component)
}

fn animation_property_written(component: &mut AnimationComponent, property: Option<&str>) {
    if matches!(property, None | Some("animation") | Some("animation_graph")) {
        component.attach_assets();
    }
    component.refresh_diagnostics();
}

/// A mesh-space matrix between `animated` and `owned`: translation and scale lerp, rotation slerp.
fn blend_mesh_space(animated: &glam::Mat4, owned: &glam::Mat4, weight: f32) -> glam::Mat4 {
    if weight >= 1.0 - 1e-6 {
        return *owned;
    }
    let (sa, ra, ta) = animated.to_scale_rotation_translation();
    let (so, ro, to) = owned.to_scale_rotation_translation();
    glam::Mat4::from_scale_rotation_translation(
        sa.lerp(so, weight),
        ra.slerp(ro, weight),
        ta.lerp(to, weight),
    )
}

#[cfg(test)]
mod animation_runtime_tests {
    use super::*;
    use pulsar_events::{
        EventHub, FlushPoint,
        gamma::{Channel, DynValue, SubscribeOptions},
    };
    use pulsar_scenedb::World;
    use pulsar_world_registry::ComponentRuntimeState;
    use serde_json::json;
    use skeletal_assets::anim_graph::builder::GraphBuilder;
    use skeletal_assets::anim_graph::catalogue::ParamType;
    use skeletal_assets::anim_graph::{AnimationGraphAsset, GraphParameter};
    use skeletal_assets::assets::{AnimSeqAsset, SkeletonAsset};
    use skeletal_assets::runtime::graph::compile::compile_graph;
    use skeletal_assets::runtime::memory::MemorySource;
    use std::sync::Mutex;

    struct Rig {
        skeleton: Arc<SkeletonAsset>,
        source: MemorySource,
    }

    /// Three-bone skeleton, one sequence "Walk" (1 s, notify "Step" at 0.5) that
    /// slides bone b1 along x, and a graph playing it at a `speed`-controlled rate.
    fn rig() -> (Rig, Arc<CompiledGraph>, String) {
        let bones: Vec<_> = (0..3)
            .map(|i| skeletal_assets::skeleton::Bone {
                id: format!("b{i}"),
                name: format!("b{i}"),
                parent: (i > 0).then(|| format!("b{}", i - 1)),
                bind_transform: skeletal_assets::math::Transform::IDENTITY,
            })
            .collect();
        let skeleton = Arc::new(SkeletonAsset::new(skeletal_assets::skeleton::Skeleton {
            bones,
        }));
        let skeleton_id = skeleton.id.as_str().to_string();
        let walk: AnimSeqAsset = serde_json::from_value(json!({
            "version": 2, "skeleton": skeleton_id, "name": "Walk", "duration": 1.0, "fps": 30.0,
            "tracks": [{"bone_id": "b1", "keyframes": [
                {"time": 0.0, "transform": {"translation": {"x": 0.0, "y": 0.0, "z": 0.0}, "rotation": {"x": 0.0, "y": 0.0, "z": 0.0}, "scale": {"x": 1.0, "y": 1.0, "z": 1.0}}},
                {"time": 1.0, "transform": {"translation": {"x": 4.0, "y": 0.0, "z": 0.0}, "rotation": {"x": 0.0, "y": 0.0, "z": 0.0}, "scale": {"x": 1.0, "y": 1.0, "z": 1.0}}}
            ]}],
            "notifies": [{"id": "step", "name": "Step", "time": 0.5}]
        }))
        .unwrap();
        let walk_id = walk.id.as_str().to_string();
        let mut source = MemorySource::default();
        source
            .skeletons
            .insert(skeleton_id.clone(), skeleton.clone());
        source.sequences.insert(walk_id.clone(), Arc::new(walk));
        let mut asset = AnimationGraphAsset::default();
        asset.skeleton = Some(
            skeletal_assets::ids::SkeletonId::parse(&skeleton_id)
                .unwrap()
                .to_ref(),
        );
        asset
            .parameters
            .push(GraphParameter::new("speed", ParamType::Float));
        let mut b = GraphBuilder::new("main", &[("speed", ParamType::Float)]);
        b.node("out", "anim.output_pose", &[]);
        b.node("p", "anim.sequence_player", &[("sequence", json!(walk_id))]);
        b.node("s", "anim.get_parameter", &[("parameter", json!("speed"))]);
        b.wire("s", "p", "play_rate").wire("p", "out", "pose");
        asset.main = b.into_graph();
        let out = compile_graph(&asset, &source);
        let graph = out
            .graph
            .unwrap_or_else(|| panic!("{:#?}", out.diagnostics));
        (Rig { skeleton, source }, graph, walk_id)
    }

    fn graph_component(rig: &Rig, graph: &Arc<CompiledGraph>) -> AnimationComponent {
        let mut c = AnimationComponent::default();
        c.loaded_skeleton = Some(rig.skeleton.clone());
        c.loaded_graph = Some(graph.clone());
        c.playing = true;
        c.playback_rate = 1.0;
        c
    }

    /// A saved game keeps a door open: the parameter a script set comes back
    /// in the decoded component.
    #[test]
    fn a_parameter_set_by_a_script_is_applied_after_a_load() {
        let (rig, graph, _) = rig();
        let mut c = graph_component(&rig, &graph);
        c.set_animation_float("speed", 0.25).unwrap();
        let data = serde_json::to_value(&c).unwrap();

        let mut loaded = decode_animation_component(&data).unwrap();
        loaded.animation_graph =
            Some(AssetRef::parse("33333333-3333-4333-8333-333333333333").unwrap());
        // Nothing to apply it to yet: it waits, and another save keeps it.
        loaded.animation_phase_step(0.1);
        assert_eq!(
            serde_json::to_value(&loaded).unwrap()["saved_playback"],
            data["saved_playback"]
        );
        loaded.loaded_skeleton = Some(rig.skeleton.clone());
        loaded.loaded_graph = Some(graph);
        loaded.animation_phase_step(0.1);
        assert_eq!(
            loaded.animation().unwrap().parameter("speed"),
            Some(&AnimValue::Float(0.25))
        );
    }

    #[test]
    fn a_sequence_goes_on_from_the_saved_time() {
        let (rig, _, walk_id) = rig();
        let clip = rig.source.sequences[&walk_id].clone();
        let id = AssetId::of(ANIMATION_SEQUENCE_ASSET_KIND, "walk.animseq");
        let ready = |c: &mut AnimationComponent| {
            c.animation_asset_id = id;
            c.bound_animation_id = id;
            c.loaded_animation = Some(clip.clone());
            c.loaded_skeleton = Some(rig.skeleton.clone());
        };
        let mut c = AnimationComponent::default();
        c.legacy_animation = Some(AssetRef::parse(&walk_id).unwrap());
        c.playing = true;
        c.playback_rate = 1.0;
        ready(&mut c);
        c.animation_phase_step(0.25);
        let mut world = World::new();
        let owner = world.spawn();
        let instance = pulsar_world_registry::attach_value(&mut world, owner, c).unwrap();
        keep_playback(&mut world);
        let data =
            serde_json::to_value(&*world.get::<AnimationComponent>(instance).unwrap()).unwrap();

        let mut loaded = decode_animation_component(&data).unwrap();
        ready(&mut loaded);
        loaded.animation_phase_step(0.25);
        assert!(
            (loaded.elapsed_seconds - 0.5).abs() < 1e-5,
            "{}",
            loaded.elapsed_seconds
        );
    }

    fn registered_hub() -> EventHub {
        let hub = EventHub::new();
        pulsar_world_registry::register_component_events(&hub).unwrap();
        hub
    }

    fn frame(world: &mut World, hub: &EventHub, dt: f32, state: &mut ComponentRuntimeState) {
        run_animation_phase(world, dt);
        pulsar_world_registry::tick_live_components(world, hub, dt, 1, state);
        register_notify_events(world, hub);
        flush_animation_notifies(world, hub, |_, _| None);
        hub.flush(FlushPoint::AfterScripts);
    }

    fn x1(world: &World, e: pulsar_scenedb::Entity) -> f32 {
        world
            .get::<AnimationComponent>(e)
            .unwrap()
            .animation()
            .unwrap()
            .pose()
            .bones[1]
            .translation
            .x
    }

    #[test]
    fn an_old_scene_decodes_into_the_internal_player_and_still_round_trips() {
        let id = "22222222-2222-4222-8222-222222222222";
        let old = json!({"animation": id, "playing": true, "looping": true, "playback_rate": 2.0});
        let c = decode_animation_component(&old).unwrap();
        assert_eq!(c.legacy_animation.as_ref().map(|r| r.as_str()), Some(id));
        assert!(c.internal_looping() && c.animation_graph.is_none());
        let saved = serde_json::to_value(&c).unwrap();
        assert_eq!(
            saved["animation"], id,
            "no scene loses its animation on the way through"
        );
        assert_eq!(saved["looping"], true);
        assert_eq!(saved["playback_rate"], 2.0);
        let fresh = serde_json::to_value(AnimationComponent::default()).unwrap();
        assert!(fresh.get("animation").is_none() && fresh.get("looping").is_none());
        // the reflected property panel never shows the compatibility keys
        let mut props: HashMap<String, Value> =
            saved.as_object().unwrap().clone().into_iter().collect();
        <AnimationComponent as ScenePropsProjector>::apply_scene_props(&mut props, None);
        assert!(
            !props.contains_key("animation")
                && !props.contains_key("looping")
                && props.contains_key("animation_graph")
        );
        // one runtime: a graph wins over the old sequence, and says so
        let (rig, graph, _) = rig();
        let mut both = graph_component(&rig, &graph);
        both.legacy_animation = AssetRef::parse(id);
        both.animation_graph = AssetRef::parse("33333333-3333-4333-8333-333333333333");
        both.refresh_diagnostics();
        assert!(
            both.diagnostics
                .iter()
                .any(|d| d.code == "component.sequence_shadowed_by_graph")
        );
        both.ensure_runtime();
        assert_eq!(both.animation().unwrap().graph().unwrap().id, graph.id);
    }

    /// A landing gear: gameplay sets the clip's time, before and after its
    /// assets are there, and nothing but that moves it.
    #[test]
    fn a_scrubbed_sequence_shows_the_time_it_was_given_and_holds_it() {
        let (rig, _, walk_id) = rig();
        // "Walk" slides bone 1 four units along x in its second.
        let clip = rig.source.sequences[&walk_id].clone();
        let reference: AssetRef<AnimationSequenceAssetKind> = AssetRef::parse(&walk_id).unwrap();
        let mut c = AnimationComponent::default();
        c.legacy_animation = Some(reference.clone());
        // Named, but not loaded: the time waits.
        let id = AssetId::of(ANIMATION_SEQUENCE_ASSET_KIND, "gear.animseq");
        c.animation_asset_id = id;
        assert!(c.sequence_loading());
        c.scrub_sequence(reference.clone(), 0.25).unwrap();
        assert_eq!(c.pending_seek, Some(0.25));
        // The clip arrives before the skeleton, then the mesh's skeleton does.
        c.loaded_animation = Some(clip);
        c.bound_animation_id = id;
        let at = c.pending_seek.take().unwrap();
        c.seek_animation(at).unwrap();
        c.loaded_skeleton = Some(rig.skeleton.clone());
        c.refresh_pose();
        let x = |c: &AnimationComponent| c.animation().unwrap().pose().bones[1].translation.x;
        assert!((x(&c) - 1.0).abs() < 1e-5, "{} != 1", x(&c));
        // Time passes, the pose does not.
        for _ in 0..10 {
            c.animation_phase_step(0.1);
        }
        assert!((x(&c) - 1.0).abs() < 1e-5);
        c.scrub_sequence(reference.clone(), 9.0).unwrap();
        assert!((x(&c) - 4.0).abs() < 1e-5, "past the end is the end");
        assert!(c.scrub_sequence(reference.clone(), -1.0).is_err());
        assert!(c.scrub_sequence(reference, f64::NAN).is_err());
        // Playing goes on from the time that was set.
        c.seek_animation(0.0).unwrap();
        c.playing = true;
        c.playback_rate = 1.0;
        c.animation_phase_step(0.25);
        assert!((x(&c) - 1.0).abs() < 1e-5);
    }

    #[test]
    fn a_component_with_a_graph_refuses_to_play_a_bare_sequence() {
        let (rig, graph, walk_id) = rig();
        let mut world = World::new();
        let owner = world.spawn();
        let mut c = graph_component(&rig, &graph);
        c.animation_graph = AssetRef::parse("33333333-3333-4333-8333-333333333333");
        let instance = pulsar_world_registry::attach_value(&mut world, owner, c).unwrap();
        for result in [
            AnimationComponent::anim_play_sequence(&mut world, instance, walk_id.clone(), true),
            AnimationComponent::anim_scrub_sequence(&mut world, instance, walk_id.clone(), 0.5),
            AnimationComponent::anim_set_sequence_time(&mut world, instance, 0.5),
        ] {
            assert!(result.unwrap_err().contains("graph"));
        }
    }

    #[test]
    fn a_graph_component_runs_in_the_animation_phase_with_typed_parameters_and_raises_graph_player_notifies()
     {
        let (rig, graph, walk_id) = rig();
        let hub = registered_hub();
        let mut world = World::new();
        let owner = world.spawn();
        let instance =
            pulsar_world_registry::attach_value(&mut world, owner, graph_component(&rig, &graph))
                .unwrap();
        let got = Arc::new(Mutex::new(Vec::new()));
        let sink = got.clone();
        let id = hub
            .descriptor_by_name("AnimationComponent.animation_notify")
            .unwrap()
            .id;
        let _sub = hub.bus().subscribe_dyn(
            id,
            SubscribeOptions::channel(Channel::Entity(instance.bits())),
            move |event| {
                let DynValue::Bytes(bytes) = &event.fields[0] else {
                    panic!("codec payload")
                };
                let value = pulsar_world_registry::pulsar_script_vm::TypeRegistry::global()
                    .decode_event_value("AnimationNotifyEvent", bytes)
                    .unwrap();
                sink.lock().unwrap().push(
                    value
                        .downcast_ref::<AnimationNotifyEvent>()
                        .unwrap()
                        .clone(),
                );
            },
        );
        let mut state = ComponentRuntimeState::default();
        {
            let mut c = world.get_mut::<AnimationComponent>(instance).unwrap();
            assert!(c.set_animation_float("speed", 2.0).is_ok());
            assert!(matches!(
                c.set_animation_bool("speed", true),
                Err(ParamError::WrongType { .. })
            ));
            assert!(matches!(
                c.set_animation_float("nope", 1.0),
                Err(ParamError::Unknown(_))
            ));
        }
        frame(&mut world, &hub, 0.2, &mut state);
        assert!(
            (x1(&world, instance) - 1.6).abs() < 1e-3,
            "0.2 s at rate 2 is 0.4 of the 4 m slide: {}",
            x1(&world, instance)
        );
        assert!(
            got.lock().unwrap().is_empty(),
            "the 0.5 s notify is not crossed yet"
        );
        frame(&mut world, &hub, 0.1, &mut state);
        let events = got.lock().unwrap().clone();
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(
            (events[0].notify_id.as_str(), events[0].sequence_id.as_str()),
            ("step", walk_id.as_str())
        );
        // pause holds the pose; the physics rig owning the pose does not
        world
            .get_mut::<AnimationComponent>(instance)
            .unwrap()
            .playing = false;
        let held = x1(&world, instance);
        frame(&mut world, &hub, 1.0, &mut state);
        assert_eq!(x1(&world, instance), held);
        world
            .get_mut::<AnimationComponent>(instance)
            .unwrap()
            .playing = true;
        world
            .get_mut::<AnimationComponent>(instance)
            .unwrap()
            .physics_pose = Some(vec![glam::Mat4::IDENTITY]);
        frame(&mut world, &hub, 0.125, &mut state);
        assert!(
            x1(&world, instance) != held,
            "physics owns the whole pose and the clock still moves"
        );
        world
            .get_mut::<AnimationComponent>(instance)
            .unwrap()
            .clear_physics_pose();
    }

    #[test]
    fn two_components_share_the_compiled_graph_and_keep_independent_state_through_teardown() {
        let (rig, graph, _) = rig();
        let hub = registered_hub();
        let mut world = World::new();
        let (oa, ob) = (world.spawn(), world.spawn());
        let a = pulsar_world_registry::attach_value(&mut world, oa, graph_component(&rig, &graph))
            .unwrap();
        let b = pulsar_world_registry::attach_value(&mut world, ob, graph_component(&rig, &graph))
            .unwrap();
        world
            .get_mut::<AnimationComponent>(a)
            .unwrap()
            .set_animation_float("speed", 1.0)
            .unwrap();
        world
            .get_mut::<AnimationComponent>(b)
            .unwrap()
            .set_animation_float("speed", 3.0)
            .unwrap();
        let mut state = ComponentRuntimeState::default();
        frame(&mut world, &hub, 0.25, &mut state);
        assert!((x1(&world, a) - 1.0).abs() < 1e-3 && (x1(&world, b) - 3.0).abs() < 1e-3);
        let ga = world
            .get::<AnimationComponent>(a)
            .unwrap()
            .animation()
            .unwrap()
            .graph()
            .unwrap()
            .clone();
        let gb = world
            .get::<AnimationComponent>(b)
            .unwrap()
            .animation()
            .unwrap()
            .graph()
            .unwrap()
            .clone();
        assert!(
            Arc::ptr_eq(&ga, &gb),
            "one compiled graph for both components"
        );
        // removing one never disturbs the other
        world.despawn(b);
        pulsar_world_registry::process_component_removals(&world, &hub, &mut state);
        frame(&mut world, &hub, 0.25, &mut state);
        assert!((x1(&world, a) - 2.0).abs() < 1e-3);
        // disabling the owner stops the animation without panicking
        let mut link = world
            .get_mut::<pulsar_world_registry::pulsar_scene_model::ComponentOwner>(a)
            .unwrap();
        let was = link.is_enabled();
        link.enabled = 0;
        drop(link);
        frame(&mut world, &hub, 0.25, &mut state);
        assert!(
            world
                .get::<AnimationComponent>(a)
                .unwrap()
                .animation()
                .is_none(),
            "the instance was torn down"
        );
        let mut link = world
            .get_mut::<pulsar_world_registry::pulsar_scene_model::ComponentOwner>(a)
            .unwrap();
        link.enabled = u32::from(was);
        drop(link);
        frame(&mut world, &hub, 0.25, &mut state);
        assert!(
            world
                .get::<AnimationComponent>(a)
                .unwrap()
                .animation()
                .is_some(),
            "re-enabling starts a fresh playback"
        );
    }

    #[test]
    fn montages_overlay_the_graph_pose_and_report_through_the_component() {
        use skeletal_assets::montage::{AnimationMontageAsset, MontageSegment, SlotTrack};
        use skeletal_assets::runtime::montage::{MontageEventKind, MontageResult};
        let (rig, _graph0, walk_id) = rig();
        // graph: walk -> Slot("UpperBody")
        let mut asset = AnimationGraphAsset::default();
        asset.skeleton = Some(
            skeletal_assets::ids::SkeletonId::parse(rig.skeleton.id.as_str())
                .unwrap()
                .to_ref(),
        );
        let mut b = GraphBuilder::new("main", &[]);
        b.node("out", "anim.output_pose", &[]);
        b.node("p", "anim.sequence_player", &[("sequence", json!(walk_id))]);
        b.node("slot", "anim.slot", &[("slot", json!("UpperBody"))]);
        b.wire("p", "slot", "source").wire("slot", "out", "pose");
        asset.main = b.into_graph();
        let graph = compile_graph(&asset, &rig.source).graph.expect("compiles");
        // montage: the same clip on UpperBody, only below b2, one second long
        let mut montage = AnimationMontageAsset::default();
        let mut track = SlotTrack::new("UpperBody", "DefaultGroup");
        track
            .segments
            .push(MontageSegment::new(AssetRef::parse(&walk_id), 0.0));
        track.mask = Some(skeletal_assets::bone_mask::BoneMaskSpec {
            branches: vec![skeletal_assets::bone_mask::MaskBranch {
                bone: "b2".into(),
                depth: None,
                weight: 1.0,
            }],
            default_weight: 0.0,
            ..Default::default()
        });
        montage.tracks.push(track);
        montage.blend_in.duration = 0.0;
        montage.blend_out.duration = 0.0;
        let runtime_skeleton = Arc::new(
            RuntimeSkeleton::new(rig.skeleton.id.as_str(), &rig.skeleton.skeleton()).unwrap(),
        );
        let sequences = &rig.source.sequences;
        let compiled = CompiledMontage::compile(&montage, &runtime_skeleton, &mut |id| {
            let asset = sequences.get(id)?;
            Some(Arc::new(CompiledClip::compile_shared(
                asset,
                &runtime_skeleton,
            )))
        })
        .unwrap();
        let hub = registered_hub();
        let mut world = World::new();
        let owner = world.spawn();
        let c =
            pulsar_world_registry::attach_value(&mut world, owner, graph_component(&rig, &graph))
                .unwrap();
        let mut state = ComponentRuntimeState::default();
        frame(&mut world, &hub, 0.25, &mut state);
        let compiled = Arc::new(compiled);
        let handle = world
            .get_mut::<AnimationComponent>(c)
            .unwrap()
            .play_compiled_montage(compiled.clone(), 1.0, None)
            .unwrap();
        frame(&mut world, &hub, 0.5, &mut state);
        {
            let comp = world.get::<AnimationComponent>(c).unwrap();
            let pose = comp.animation().unwrap().pose();
            assert!(
                (pose.bones[1].translation.x - 3.0).abs() < 1e-3,
                "locomotion is untouched outside the mask: {}",
                pose.bones[1].translation.x
            );
        }
        // A saved game goes on with the Montage from where it was.
        super::keep_playback(&mut world);
        let data = serde_json::to_value(&*world.get::<AnimationComponent>(c).unwrap()).unwrap();
        let mut loaded = decode_animation_component(&data).unwrap();
        loaded.loaded_skeleton = Some(rig.skeleton.clone());
        loaded.loaded_graph = Some(graph.clone());
        loaded.ensure_runtime();
        // As loading it from the project would.
        (loaded.anim.montages).insert(compiled.id.clone(), compiled.clone());
        loaded.animation_phase_step(0.0);
        let playing = loaded.anim.instance.as_ref().unwrap().montages.instances();
        assert_eq!(playing.len(), 1);
        assert!(
            (playing[0].position - 0.5).abs() < 1e-3,
            "{}",
            playing[0].position
        );
        assert_eq!(playing[0].weight, 1.0);
        frame(&mut world, &hub, 2.0, &mut state);
        let events = world
            .get_mut::<AnimationComponent>(c)
            .unwrap()
            .take_montage_events();
        assert!(
            events
                .iter()
                .any(|e| e.handle == handle && matches!(e.kind, MontageEventKind::Started))
        );
        assert!(
            events.iter().any(|e| e.handle == handle
                && matches!(e.kind, MontageEventKind::Ended(MontageResult::Completed))),
            "{events:?}"
        );
        assert!(
            world
                .get_mut::<AnimationComponent>(c)
                .unwrap()
                .take_montage_events()
                .is_empty(),
            "drained"
        );
    }
}

#[cfg(test)]
mod link_tests {
    use super::*;

    const SKELETON_A: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    const SKELETON_B: &str = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";

    /// An animation made for another skeleton than the driven mesh's is a
    /// repairable error; one made for it, or no animation, is fine.
    #[test]
    fn foreign_animations_are_reported() {
        let skeleton: Option<AssetRef<SkeletonAssetKind>> = AssetRef::parse(SKELETON_A);
        let wrong = animation_link_diagnostics(skeleton.as_ref(), Some(SKELETON_B.into()), true);
        assert_eq!(
            wrong.iter().map(|d| d.code).collect::<Vec<_>>(),
            ["component.animation_skeleton_mismatch"]
        );
        assert!(
            animation_link_diagnostics(skeleton.as_ref(), Some(SKELETON_A.into()), true).is_empty()
        );
        assert!(
            animation_link_diagnostics(skeleton.as_ref(), Some(SKELETON_B.into()), false)
                .is_empty()
        );
    }
}

#[cfg(test)]
#[path = "phase3_tests.rs"]
mod phase3_tests;

#[cfg(test)]
#[path = "sockets_tests.rs"]
mod sockets_tests;

#[cfg(test)]
#[path = "course_tests.rs"]
mod course_tests;

#[cfg(test)]
#[path = "phase5_tests.rs"]
mod phase5_tests;

#[cfg(test)]
#[path = "state_event_tests.rs"]
mod state_event_tests;

#[cfg(test)]
#[path = "net_tests.rs"]
mod net_tests;

#[path = "relink.rs"]
mod relink;
pub use relink::relink_animators;

#[cfg(test)]
#[path = "unified_tests.rs"]
mod unified_tests;
