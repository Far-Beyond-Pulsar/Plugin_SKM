//! Characters too small on the screen to tell apart show one pose together.
//!
//! A character's clocks always run: its state machines, Montages, notifies
//! and pose searches do what they do up close. What a far one leaves out is
//! the pose. It asks what its pose is made of (`AnimInstance::look`: which
//! clips, where in them, how much of each), and every character with the same
//! answer shows the same [`SharedPose`]. The first to need one makes it, with
//! its own graph; it is kept while anyone shows it, and a while after. So a
//! crowd costs the poses its animations pass through, not its heads, and the
//! meshes skin each of them once.
//!
//! One pose stands for a stretch of a clip, so where frames are shorter than
//! that its clocks move once a pose, by the whole stretch, each character in
//! its turn: what they raise comes at most that late. One that plays a Montage
//! or that its animation moves keeps every phase.
//!
//! Who shares: characters under [`SHARES_UNDER`] of the view's height, and
//! above it the smallest of those past [`OWN`]. Never one that physics holds
//! bones of, and one nothing draws (a server, a tool) has nothing to share.
//!
//! How others do it: another engine's Animation Sharing plugin has a team author the
//! states a crowd is in and the clips and copies of each, and picks a leader
//! per state; games with crowds of thousands bake their clips to textures.
//! Here nothing is authored or baked, and any graph works.

use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

use helio_component::skinning::SharedPose;
use rustc_hash::{FxHashMap, FxHasher};
use skeletal_assets::runtime::clip::CompiledClip;
use skeletal_assets::runtime::graph::CompiledGraph;

use super::{AnimationComponent, RootMotionModeSetting};

/// The part of the view's height under which a character may share: a person
/// 35 m away with a 60 degree view, 54 of 1080 pixels.
const SHARES_UNDER: f32 = 0.05;
/// One that shares has its own pose again from this many times that.
const LEAVES_ABOVE: f32 = 1.2;
/// Characters with a pose of their own, at most: more are asked to share from
/// the smallest up, but none that spans [`ALWAYS_OWN`].
const OWN: usize = 400;
const ALWAYS_OWN: f32 = 0.25;
/// Seconds of a clip one pose stands for, and those under [`TINY`].
const STEP: f32 = 1.0 / 30.0;
const TINY_STEP: f32 = 1.0 / 15.0;
const TINY: f32 = 0.02;
/// Animation phases a pose is kept for once nobody shows it, and the poses kept
/// before that is cut to [`KEPT_WHEN_MANY`].
const KEPT: u64 = 600;
const MANY: usize = 4096;
const KEPT_WHEN_MANY: u64 = 30;
/// Phases between looks for poses to drop.
const SWEEP: u64 = 64;

/// How one character takes part in sharing.
#[derive(Debug, Default)]
pub(super) struct Share {
    /// It shares in this phase: seconds of a clip its pose may stand for.
    pub(super) step: Option<f32>,
    /// The pose it shows with others.
    pub(super) shown: Option<Arc<SharedPose>>,
    /// What `shown` was found by.
    key: u64,
    /// The pose its meshes were last told to show.
    told: u64,
    /// Seconds its clocks have not been moved by yet, and until they are.
    waited: f32,
    due: f32,
    /// Its clocks may wait for its next pose.
    waits: bool,
}

impl Share {
    fn takes_turns(&self) -> bool {
        self.waits && self.shown.is_some()
    }

    /// Whether the clocks are left where they are in a phase of `seconds`, by
    /// what the last one said.
    pub(super) fn waits_through(&self, seconds: f32, rate: f32) -> bool {
        self.takes_turns() && self.due - seconds * rate > seconds * 0.5
    }
}

/// The poses a world's characters share.
#[derive(Default)]
pub(crate) struct SharedPoses {
    poses: RwLock<FxHashMap<u64, Kept>>,
    phase: AtomicU64,
}

struct Kept {
    pose: Arc<SharedPose>,
    used: AtomicU64,
    /// What its key names by address, held so that no other asset gets it.
    _made_of: MadeOf,
}

type MadeOf = (
    Option<Arc<CompiledGraph>>,
    Arc<skeletal_assets::assets::SkeletonAsset>,
    Vec<Arc<CompiledClip>>,
);

impl SharedPoses {
    /// A phase begins: drop what nobody has shown for a while.
    pub(crate) fn begin(&self) {
        let phase = self.phase.fetch_add(1, Ordering::Relaxed) + 1;
        if !phase.is_multiple_of(SWEEP) {
            return;
        }
        let mut poses = self.poses.write().unwrap_or_else(PoisonError::into_inner);
        let keep = if poses.len() > MANY {
            KEPT_WHEN_MANY
        } else {
            KEPT
        };
        poses.retain(|_, kept| {
            Arc::strong_count(&kept.pose) > 1 || *kept.used.get_mut() + keep >= phase
        });
    }

    fn get(&self, key: u64) -> Option<Arc<SharedPose>> {
        let poses = self.poses.read().unwrap_or_else(PoisonError::into_inner);
        let kept = poses.get(&key)?;
        kept.used
            .store(self.phase.load(Ordering::Relaxed), Ordering::Relaxed);
        Some(kept.pose.clone())
    }

    /// Keep `pose` under `key`, or take the one another thread kept first.
    fn keep(&self, key: u64, pose: SharedPose, made_of: MadeOf) -> Arc<SharedPose> {
        let mut poses = self.poses.write().unwrap_or_else(PoisonError::into_inner);
        let kept = poses.entry(key).or_insert_with(|| Kept {
            pose: Arc::new(pose),
            used: AtomicU64::new(self.phase.load(Ordering::Relaxed)),
            _made_of: made_of,
        });
        kept.pose.clone()
    }
}

/// The part of the view's height under which characters share, for characters
/// that span `spans`.
pub(crate) fn threshold(spans: impl Iterator<Item = f32>) -> f32 {
    let mut own: Vec<f32> = spans.filter(|span| *span >= SHARES_UNDER).collect();
    if own.len() <= OWN {
        return SHARES_UNDER;
    }
    let (_, smallest_own, _) = own.select_nth_unstable_by(OWN - 1, |a, b| b.total_cmp(a));
    smallest_own.min(ALWAYS_OWN)
}

impl AnimationComponent {
    /// Decide whether it shares in this phase, spanning `span` of the view
    /// (`None`: nothing draws it) with characters under `threshold` sharing.
    pub(crate) fn plan_share(&mut self, span: Option<f32>, threshold: f32) {
        let shares_now = self.anim.share.shown.is_some();
        let under = threshold * if shares_now { LEAVES_ABOVE } else { 1.0 };
        let held = self.physics_pose.is_some()
            || !self.physics_bone_overrides.is_empty()
            || self.on_timeline();
        let step = span
            .filter(|span| *span < under && self.playing && !held && self.loaded_skeleton.is_some())
            .map(|span| if span < TINY { TINY_STEP } else { STEP });
        self.anim.share.step = step;
        // Root motion is part of the pose: one it moves samples its own.
        let moves = self.root_motion_authority.logs_moves()
            || match self.root_motion_mode {
                RootMotionModeSetting::RootMotionFromEverything => true,
                RootMotionModeSetting::RootMotionFromMontagesOnly => self.montage_playing(),
                _ => false,
            };
        if let Some(instance) = self.anim.instance.as_mut() {
            instance.set_poses(step.is_none() || moves);
        }
        self.anim.share.waits = step.is_some() && !moves && !self.montage_playing();
        if step.is_none() {
            self.leave_shared();
        }
    }

    /// The seconds to move its clocks by, `seconds` after the last phase.
    /// `None`: not in this one, the pose it shows stands for longer.
    pub(crate) fn clocks_due(&mut self, seconds: f32) -> Option<f32> {
        let share = &mut self.anim.share;
        share.waited += seconds;
        share.due -= seconds * self.playback_rate.abs();
        let Some(step) = share.step.filter(|_| share.takes_turns()) else {
            // Those that begin together take turns from the first pose on.
            let step = share.step.unwrap_or(STEP);
            share.due = (self.anim.turn as f32 * 0.618_034).fract() * step;
            return Some(std::mem::take(&mut share.waited));
        };
        if share.due > seconds * 0.5 {
            return None;
        }
        // What it is late or early by counts for the next: so those that take
        // turns stay spread over the phases, as many in each.
        share.due = (share.due + step).max(0.0);
        Some(std::mem::take(&mut share.waited))
    }

    fn montage_playing(&self) -> bool {
        let montages = self.anim.instance.as_ref().map(|i| i.montages.instances());
        montages.is_some_and(|montages| !montages.is_empty())
    }

    /// Show a pose of its own again.
    fn leave_shared(&mut self) {
        if self.anim.share.shown.take().is_some() {
            self.anim.share.told = 0;
            self.shown_generation = self.pose_generation.wrapping_sub(1);
            self.refresh_pose();
        }
    }

    /// After its clocks moved: the pose it shows with others, made if nobody
    /// has.
    pub(crate) fn find_shared(&mut self, poses: &SharedPoses) {
        let Some(step) = self.anim.share.step else {
            return;
        };
        let key = self.shared_key(step);
        if self.anim.share.shown.is_some() && key == Some(self.anim.share.key) {
            // Most phases: a pose stands for longer than one of them.
            return;
        }
        let found = key.and_then(|key| {
            self.anim.share.key = key;
            poses.get(key).or_else(|| {
                let (made_of, pose) = self.make_shared()?;
                Some(poses.keep(key, pose, made_of))
            })
        });
        match found {
            Some(pose) => self.anim.share.shown = Some(pose),
            None => {
                // Nothing to go by (it has not moved yet, its graph is gone).
                self.anim.share.step = None;
                if let Some(instance) = self.anim.instance.as_mut() {
                    instance.set_poses(true);
                }
                self.leave_shared();
                self.refresh_pose();
            }
        }
    }

    fn shared_key(&self, step: f32) -> Option<u64> {
        let look = self.anim.instance.as_ref()?.look(step)?;
        let mut key = FxHasher::default();
        look.hash(&mut key);
        super::ptr_of(&self.loaded_skeleton).hash(&mut key);
        super::ptr_of(&self.loaded_graph).hash(&mut key);
        Some(key.finish())
    }

    fn make_shared(&mut self) -> Option<(MadeOf, SharedPose)> {
        let skeleton = self.loaded_skeleton.clone()?;
        self.name_bones();
        let instance = self.anim.instance.as_mut()?;
        let runtime = self.anim.skeleton.as_ref()?;
        let pose = instance.catch_up();
        if pose.bones.len() != runtime.len() {
            return None;
        }
        let curves = Arc::new(pose.curves.clone());
        let pose = runtime
            .to_mesh_space(&pose.bones)
            .iter()
            .map(|m| m.to_cols_array_2d())
            .collect();
        let clips = instance
            .report
            .spans
            .iter()
            .map(|span| span.clip.clone())
            .collect();
        let made_of = (self.loaded_graph.clone(), skeleton, clips);
        Some((
            made_of,
            SharedPose::new(self.bone_ids.clone(), pose, curves),
        ))
    }

    /// The pose its meshes are to be told of, once per change.
    pub(crate) fn take_shared(&mut self) -> Option<Arc<SharedPose>> {
        let shown = self.anim.share.shown.as_ref()?;
        if std::mem::replace(&mut self.anim.share.told, shown.id()) == shown.id() {
            return None;
        }
        Some(shown.clone())
    }

    /// Whether it shows a pose together with others.
    pub fn shares_pose(&self) -> bool {
        self.anim.share.shown.is_some()
    }

    /// The bones' model-space matrices as they are shown, without physics:
    /// its own pose, or the one it shares.
    pub fn animated_pose(&self) -> &[[[f32; 4]; 4]] {
        match &self.anim.share.shown {
            Some(shared) => &shared.pose,
            None => &self.bone_world_pose,
        }
    }

    /// Its meshes changed: they have been told nothing.
    pub(super) fn tell_again(&mut self) {
        self.anim.share.told = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_small_crowd_shares_only_what_is_too_small_to_tell() {
        let spans = (0..OWN).map(|i| 0.01 + i as f32 / OWN as f32);
        assert_eq!(threshold(spans), SHARES_UNDER);
    }

    #[test]
    fn a_large_one_leaves_the_largest_their_own() {
        let spans: Vec<f32> = (0..4 * OWN)
            .map(|i| SHARES_UNDER + 0.1 * i as f32 / (4 * OWN) as f32)
            .collect();
        let under = threshold(spans.iter().copied());
        assert_eq!(spans.iter().filter(|span| **span >= under).count(), OWN);
    }

    #[test]
    fn who_fills_the_view_never_shares() {
        assert_eq!(threshold(std::iter::repeat_n(0.9, 2 * OWN)), ALWAYS_OWN);
    }
}
