//! Clips a sequence lays over the animator (`pulsar_timeline`).
//!
//! A runtime pose layer: nothing the component saves changes, so releasing
//! the last clip gives back exactly what the animator played before, and a
//! save or Play taken meanwhile records none of it. The animator underneath
//! (graph, Montages, its own sequence) keeps running; the layer blends over
//! it by the clips' total weight, and clips that overlap blend by their
//! weights (a crossfade).
//!
//! Time comes from the sequence. A clip that is played *advances to* the new
//! time, raising every notify it passes; a scrub, a bake or a jump moves
//! there without raising any.

#![cfg_attr(test, expect(clippy::disallowed_methods))]

use std::collections::BTreeMap;
use std::sync::Arc;

use pulsar_timeline::{ClipKey, ClipSample, EvalMode};
use skeletal_assets::assets::AnimSeqAsset;
use skeletal_assets::runtime::clip::CompiledClip;
use skeletal_assets::runtime::graph::{PlaybackSpan, SpanOrigin};
use skeletal_assets::runtime::name::Name;
use skeletal_assets::runtime::playback::{EndReason, NotifyOccurrence, NotifyTracker};
use skeletal_assets::runtime::pose::{Pose, RuntimeSkeleton, blend_weighted};

use super::{AnimationComponent, RootMotionModeSetting};

/// The most seconds one update of a playing clip moves (at rate 1 or below);
/// a longer move is a jump.
const MAX_STEP_SECONDS: f64 = 0.5;

/// The live clips of one animator. Never cloned: a duplicated component is
/// not on the sequence.
#[derive(Default)]
pub(crate) struct TimelineLayer {
    clips: BTreeMap<ClipKey, Clip>,
    /// Trackers made, so their playback instances never collide.
    trackers: u64,
}

impl Clone for TimelineLayer {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl std::fmt::Debug for TimelineLayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TimelineLayer")
            .field("clips", &self.clips.len())
            .finish()
    }
}

struct Clip {
    sequence: Arc<AnimSeqAsset>,
    /// The sequence compiled for the skeleton at this address.
    compiled: Option<(usize, Arc<CompiledClip>)>,
    time: f64,
    weight: f32,
    tracker: NotifyTracker,
}

/// The stretches of the clip a playing update goes through to reach `to`,
/// or `None` when it got there by a jump.
fn advance(from: f64, to: f64, rate: f64, length: f64) -> Option<[Option<(f64, f64)>; 2]> {
    let limit = MAX_STEP_SECONDS * rate.abs().max(1.0);
    let moved = to - from;
    if moved * rate >= 0.0 && moved.abs() <= limit {
        return Some([Some((from, to)), None]);
    }
    // A looped clip comes back to its start (its end, backwards).
    let (end, start) = if rate > 0.0 {
        (length, 0.0)
    } else {
        (0.0, length)
    };
    let wrapped = (end - from).abs() <= limit && (to - start).abs() <= limit;
    wrapped.then_some([Some((from, end)), Some((start, to))])
}

impl Clip {
    /// Move to the sample's time and collect what that raises.
    fn move_to(
        &mut self,
        sample: &ClipSample<'_>,
        fresh: bool,
        out: &mut Vec<NotifyOccurrence>,
    ) -> Result<(), String> {
        let from = std::mem::replace(&mut self.time, sample.local_time);
        self.weight = sample.weight;
        let to = sample.local_time;
        let rate = f64::from(sample.rate);
        let length = f64::from(self.sequence.clip.duration);
        let quiet = sample.mode != EvalMode::Playing || sample.weight <= 0.0;
        let spans = if quiet {
            None
        } else if fresh {
            // A clip that just started has played up to here from its start.
            let started = rate > 0.0 && to <= MAX_STEP_SECONDS * rate.max(1.0);
            Some([Some((if started { 0.0 } else { to }, to)), None])
        } else if from == to {
            // It stands still: what is inside a notify state stays inside.
            return Ok(());
        } else {
            advance(from, to, rate, length)
        };
        let Some(spans) = spans else {
            self.tracker.end_all(EndReason::Seek, out);
            return Ok(());
        };
        let Some((_, compiled)) = &self.compiled else {
            return Ok(());
        };
        self.tracker.begin_update();
        let mut result = Ok(());
        for (from, to) in spans.into_iter().flatten() {
            result = result.and(self.tracker.observe_clip(
                &PlaybackSpan {
                    scope: sample.key.player,
                    clip: compiled.clone(),
                    from,
                    to,
                    looping: false,
                    weight: sample.weight,
                    origin: SpanOrigin::SequencePlayer {
                        node: Name::new("timeline"),
                    },
                    mirrored: false,
                    seam: Some((0.0, length)),
                },
                out,
            ));
        }
        self.tracker.end_update(out);
        result
    }
}

impl AnimationComponent {
    /// Whether a sequence has clips on this animator.
    pub fn on_timeline(&self) -> bool {
        !self.anim_timeline.clips.is_empty()
    }

    /// Take this update's timeline clips (each with its loaded sequence) and
    /// drop the `released` ones, then show the pose. Saved fields are not
    /// touched.
    pub fn apply_timeline(
        &mut self,
        samples: &[(ClipSample<'_>, Arc<AnimSeqAsset>)],
        released: &[ClipKey],
    ) {
        self.reconcile_notify_playback();
        let mut raised = Vec::new();
        for key in released {
            if let Some(mut clip) = self.anim_timeline.clips.remove(key) {
                clip.tracker.end_all(EndReason::Stopped, &mut raised);
            }
        }
        let skeleton = self.anim.skeleton.clone();
        for (sample, sequence) in samples {
            let layer = &mut self.anim_timeline;
            let trackers = &mut layer.trackers;
            let fresh = !layer.clips.contains_key(&sample.key);
            let clip = layer.clips.entry(sample.key).or_insert_with(|| {
                *trackers += 1;
                Clip {
                    sequence: sequence.clone(),
                    compiled: None,
                    time: sample.local_time,
                    weight: 0.0,
                    tracker: NotifyTracker::numbered_from(*trackers << 32),
                }
            });
            if !Arc::ptr_eq(&clip.sequence, sequence) {
                clip.sequence = sequence.clone();
                clip.compiled = None;
            }
            clip.compile_for(skeleton.as_ref());
            if let Err(error) = clip.move_to(sample, fresh, &mut raised) {
                tracing::warn!(%error, asset = sample.asset, "timeline clip notifies");
            }
        }
        self.notify_playback.push_played(raised);
        if self.on_timeline() {
            // It can not show a pose with others.
            self.plan_share(None, 0.0);
        }
        self.refresh_pose();
    }

    /// Drop every clip (the component left the live set).
    pub(super) fn clear_timeline(&mut self) {
        let mut raised = Vec::new();
        for clip in self.anim_timeline.clips.values_mut() {
            clip.tracker.end_all(EndReason::Teardown, &mut raised);
        }
        self.anim_timeline.clips.clear();
        self.notify_playback.push_played(raised);
    }

    /// `base` with the timeline's clips blended over it.
    pub(super) fn with_timeline(&mut self, base: &mut Pose) {
        let Some(skeleton) = self.anim.skeleton.clone() else {
            return;
        };
        let discard_root = self.root_motion_mode != RootMotionModeSetting::NoRootMotionExtraction;
        let mut total = 0.0;
        let mut poses = Vec::new();
        for clip in self.anim_timeline.clips.values_mut() {
            clip.compile_for(Some(&skeleton));
            let Some((_, compiled)) = &clip.compiled else {
                continue;
            };
            let time = clip.time as f32;
            // Outside the asset there is nothing to show.
            if !(0.0..=compiled.duration).contains(&time) || clip.weight <= 0.0 {
                continue;
            }
            let mut pose = compiled.sample(&skeleton, time);
            if discard_root {
                compiled.remove_root_motion(&skeleton, &mut pose.bones, time);
            }
            total += clip.weight;
            poses.push((Arc::new(pose), clip.weight));
        }
        if let Some(pose) = blend_weighted(poses) {
            base.blend_to(&pose, total.min(1.0));
        }
    }
}

impl Clip {
    /// Compile for `skeleton`; nothing for a sequence of another one.
    fn compile_for(&mut self, skeleton: Option<&Arc<RuntimeSkeleton>>) {
        let Some(skeleton) = skeleton else {
            self.compiled = None;
            return;
        };
        let at = Arc::as_ptr(skeleton) as usize;
        if self.compiled.as_ref().is_some_and(|(made, _)| *made == at) {
            return;
        }
        let fits = skeleton.is_empty()
            || self
                .sequence
                .skeleton
                .as_ref()
                .is_none_or(|id| id.as_str() == skeleton.id);
        self.compiled = fits.then(|| {
            let clip = CompiledClip::compile_shared(&self.sequence, skeleton);
            (at, Arc::new(clip))
        });
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use pulsar_scenedb::World;
    use pulsar_timeline::{ClipKey, ClipSample, EvalMode, TimelineDriver};
    use serde_json::json;
    use skeletal_assets::assets::{AnimSeqAsset, SkeletonAsset};

    use super::{AnimationComponent, advance};
    use crate::AnimationTimelineDriver;

    #[test]
    fn playing_advances_through_and_a_jump_does_not() {
        let one = |from, to, rate| advance(from, to, rate, 2.0);
        assert_eq!(one(0.5, 0.6, 1.0), Some([Some((0.5, 0.6)), None]));
        assert_eq!(one(0.6, 0.5, -1.0), Some([Some((0.6, 0.5)), None]));
        assert_eq!(one(0.2, 1.8, 1.0), None);
        assert_eq!(one(1.0, 0.9, 1.0), None);
        assert_eq!(
            one(1.9, 0.1, 1.0),
            Some([Some((1.9, 2.0)), Some((0.0, 0.1))])
        );
        assert_eq!(
            one(0.1, 1.9, -1.0),
            Some([Some((0.1, 0.0)), Some((2.0, 1.9))])
        );
        assert_eq!(one(0.0, 1.5, 4.0), Some([Some((0.0, 1.5)), None]));
    }

    fn skeleton() -> Arc<SkeletonAsset> {
        let bones = (0..2)
            .map(|i| skeletal_assets::skeleton::Bone {
                id: format!("b{i}"),
                name: format!("b{i}"),
                parent: (i > 0).then(|| "b0".to_string()),
                bind_transform: skeletal_assets::math::Transform::IDENTITY,
            })
            .collect();
        Arc::new(SkeletonAsset::new(skeletal_assets::skeleton::Skeleton {
            bones,
        }))
    }

    /// One second in which bone b1 slides from `from` to `to` along x, with a
    /// notify half way.
    fn sequence_json(skeleton: &SkeletonAsset, from: f32, to: f32) -> serde_json::Value {
        let key = |time: f32, x: f32| {
            json!({"time": time, "transform": {
                "translation": {"x": x, "y": 0.0, "z": 0.0},
                "rotation": {"x": 0.0, "y": 0.0, "z": 0.0},
                "scale": {"x": 1.0, "y": 1.0, "z": 1.0}}})
        };
        json!({
            "version": 2, "skeleton": skeleton.id.as_str(), "name": "Slide",
            "duration": 1.0, "fps": 30.0,
            "tracks": [{"bone_id": "b1", "keyframes": [key(0.0, from), key(1.0, to)]}],
            "notifies": [{"id": "step", "name": "Step", "time": 0.5}]
        })
    }

    fn sequence(skeleton: &SkeletonAsset, from: f32, to: f32) -> Arc<AnimSeqAsset> {
        Arc::new(serde_json::from_value(sequence_json(skeleton, from, to)).unwrap())
    }

    fn animator(skeleton: &Arc<SkeletonAsset>) -> AnimationComponent {
        let mut component = AnimationComponent::default();
        component.loaded_skeleton = Some(skeleton.clone());
        component
    }

    fn sample(clip: u64, time: f64, weight: f32, mode: EvalMode) -> ClipSample<'static> {
        ClipSample {
            key: ClipKey { player: 1, clip },
            object: None,
            asset: "slide.animseq",
            local_time: time,
            weight,
            rate: 1.0,
            mode,
        }
    }

    fn x(component: &AnimationComponent) -> f32 {
        component.bone_world_pose[1][3][0]
    }

    #[test]
    fn playing_raises_what_it_passes_and_scrubbing_and_jumps_do_not() {
        let skeleton = skeleton();
        let slide = sequence(&skeleton, 0.0, 4.0);
        let mut component = animator(&skeleton);
        let play = |component: &mut AnimationComponent, time, mode| {
            component.apply_timeline(&[(sample(1, time, 1.0, mode), slide.clone())], &[]);
        };
        let raised = |component: &AnimationComponent| component.notify_playback.waiting();

        play(&mut component, 0.25, EvalMode::Playing);
        assert_eq!((x(&component), raised(&component)), (1.0, 0));
        play(&mut component, 0.6, EvalMode::Playing);
        assert_eq!(raised(&component), 1, "passed the notify");
        play(&mut component, 0.6, EvalMode::Playing);
        assert_eq!(raised(&component), 1, "standing still");
        play(&mut component, 0.2, EvalMode::Scrubbing);
        play(&mut component, 0.9, EvalMode::Scrubbing);
        play(&mut component, 0.2, EvalMode::Baking);
        assert_eq!(raised(&component), 1);
        // a jump of the playing head is a seek
        play(&mut component, 0.9, EvalMode::Playing);
        assert_eq!(raised(&component), 1);
        // the loop comes round and passes it again
        play(&mut component, 0.1, EvalMode::Playing);
        play(&mut component, 0.55, EvalMode::Playing);
        assert_eq!(raised(&component), 2);
    }

    #[test]
    fn clips_crossfade_and_releasing_gives_back_what_was_there() {
        let skeleton = skeleton();
        let mut component = animator(&skeleton);
        component.playing = false;
        component.ensure_runtime();
        component.refresh_pose();
        let saved = serde_json::to_value(&component).unwrap();
        let rest = component.bone_world_pose.clone();

        let low = sequence(&skeleton, 2.0, 2.0);
        let high = sequence(&skeleton, 6.0, 6.0);
        let scrub = |clip, weight| sample(clip, 0.5, weight, EvalMode::Scrubbing);
        component.apply_timeline(&[(scrub(1, 0.5), low.clone()), (scrub(2, 0.5), high)], &[]);
        assert!(component.on_timeline());
        assert_eq!(x(&component), 4.0);
        // one clip half faded in lies half way from what is underneath
        component.apply_timeline(&[(scrub(1, 0.5), low)], &[ClipKey { player: 1, clip: 2 }]);
        assert_eq!(x(&component), 1.0);
        assert_eq!(serde_json::to_value(&component).unwrap(), saved);
        assert!(!component.clone().on_timeline());

        component.apply_timeline(&[], &[ClipKey { player: 1, clip: 1 }]);
        assert!(!component.on_timeline());
        assert_eq!(component.bone_world_pose, rest);
        assert_eq!(serde_json::to_value(&component).unwrap(), saved);
    }

    #[test]
    fn the_driver_reads_the_file_and_poses_the_objects_animator() {
        let skeleton = skeleton();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("slide.animseq");
        std::fs::write(&file, sequence(&skeleton, 0.0, 4.0).to_text()).unwrap();
        let asset = file.to_string_lossy().into_owned();

        let driver = AnimationTimelineDriver;
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !driver.ready(&asset) {
            assert!(std::time::Instant::now() < until, "never loaded");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(driver.length(&asset), Some(1.0));

        let mut world = World::new();
        let owner = world.spawn();
        let instance =
            pulsar_world_registry::attach_value(&mut world, owner, animator(&skeleton)).unwrap();
        let key = ClipKey { player: 1, clip: 1 };
        let clip = ClipSample {
            object: Some(owner),
            asset: &asset,
            ..sample(1, 0.5, 1.0, EvalMode::Scrubbing)
        };
        driver.evaluate(&mut world, &[clip]);
        let at = |world: &World| {
            world
                .get::<AnimationComponent>(instance)
                .unwrap()
                .bone_world_pose[1][3][0]
        };
        assert_eq!(at(&world), 2.0);
        driver.release(&mut world, &[key, ClipKey { player: 9, clip: 9 }]);
        assert_eq!(at(&world), 0.0);
        assert!(
            !world
                .get::<AnimationComponent>(instance)
                .unwrap()
                .on_timeline()
        );
    }
}
