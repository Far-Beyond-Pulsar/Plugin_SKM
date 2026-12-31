//! Sequence editor model: bone keys, their interpolation and slopes, value
//! curves and events of one `.animseq`.

use rust_i18n::t;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use skeletal_assets::curves::{AnimationCurve, CurveInterpolation, CurveValue};
use skeletal_assets::diagnostics::Diagnostic;

use super::document::AnimDocument;
use super::notify_edit::{NotifyKind, NotifyView};
use super::selection::AnimSelection;
use super::store::DocStore;
use super::store::Placeholder;
use crate::core::animation::{quaternion_from_euler, KeyframeTangent};
use crate::core::assets::AnimSeqAsset;
use crate::core::{AnimationClip, BoneTrack, KeyInterpolation, Keyframe, Skeleton, Transform};

/// A key by its bone and time (as bits, so it can be compared).
pub type KeyId = (String, u32);

pub const CHANNELS: [&str; 9] = [
    "SkeletalEditor.SequenceModel.PositionX",
    "SkeletalEditor.SequenceModel.PositionY",
    "SkeletalEditor.SequenceModel.PositionZ",
    "SkeletalEditor.SequenceModel.RotationX",
    "SkeletalEditor.SequenceModel.RotationY",
    "SkeletalEditor.SequenceModel.RotationZ",
    "SkeletalEditor.SequenceModel.ScaleX",
    "SkeletalEditor.SequenceModel.ScaleY",
    "SkeletalEditor.SequenceModel.ScaleZ",
];

pub fn channel(t: &Transform, c: usize) -> f32 {
    match c / 3 {
        0 => t.translation.to_array()[c % 3],
        1 => t.rotation.to_array()[c % 3],
        _ => t.scale.to_array()[c % 3],
    }
}

pub fn set_channel(t: &mut Transform, c: usize, v: f32) {
    let part = match c / 3 {
        0 => &mut t.translation,
        1 => &mut t.rotation,
        _ => &mut t.scale,
    };
    match c % 3 {
        0 => part.x = v,
        1 => part.y = v,
        _ => part.z = v,
    }
}

fn quaternion(t: &Transform) -> [f32; 4] {
    quaternion_from_euler(t.rotation).to_array()
}

fn dot(a: [f32; 4], b: [f32; 4]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// Every key of the track has its rotation as a quaternion, each on the same
/// side as the one before, which smooth segments need.
fn align_rotations(track: &mut BoneTrack) {
    let mut previous: Option<[f32; 4]> = None;
    for key in &mut track.keyframes {
        let mut q = key
            .rotation_quaternion
            .unwrap_or_else(|| quaternion(&key.transform));
        if previous.is_some_and(|p| dot(p, q) < 0.0) {
            q = q.map(|v| -v);
            key.in_tangent.rotation = key.in_tangent.rotation.map(|v| -v);
            key.out_tangent.rotation = key.out_tangent.rotation.map(|v| -v);
        }
        key.rotation_quaternion = Some(q);
        previous = Some(q);
    }
}

/// The slope through a key that carries on from its neighbours; flat at the
/// ends of the track.
fn smooth_slope(track: &BoneTrack, i: usize) -> KeyframeTangent {
    let keys = &track.keyframes;
    let mut out = KeyframeTangent::default();
    if i == 0 || i + 1 >= keys.len() {
        return out;
    }
    let (a, b) = (&keys[i - 1], &keys[i + 1]);
    let dt = (b.time - a.time).max(1e-4);
    for c in 0..3 {
        out.translation[c] = (channel(&b.transform, c) - channel(&a.transform, c)) / dt;
        out.scale[c] = (channel(&b.transform, c + 6) - channel(&a.transform, c + 6)) / dt;
    }
    if let (Some(p), Some(q)) = (a.rotation_quaternion, b.rotation_quaternion) {
        out.rotation = std::array::from_fn(|c| (q[c] - p[c]) / dt);
    }
    out
}

struct Moving {
    /// The tracks as they would be with the keys back where the drag began.
    tracks: Vec<BoneTrack>,
    keys: BTreeSet<KeyId>,
    /// How far the keys are from there.
    offset: f32,
    /// The tracks as the drag last left them: what differs from them since is
    /// somebody else's change.
    seen: Vec<BoneTrack>,
}

impl Moving {
    /// Take what others changed into the tracks the drag works from, so that
    /// its next step does not take it back.
    fn take_others(&mut self, clip: &AnimationClip) {
        let same = |a: &Keyframe, b: &Keyframe| format!("{a:?}") == format!("{b:?}");
        let offset = self.offset;
        for (from, seen) in self.tracks.iter_mut().zip(&self.seen) {
            let now = clip.tracks.iter().find(|t| t.bone_id == seen.bone_id);
            let now = now.map(|t| t.keyframes.as_slice()).unwrap_or_default();
            // Where the drag has the key at this time of its start, if this is
            // one it holds.
            let held = |time: f32, keys: &BTreeSet<KeyId>| {
                keys.iter()
                    .filter(|k| k.0 == seen.bone_id)
                    .map(|k| f32::from_bits(k.1))
                    .find(|start| (start + offset).to_bits() == time.to_bits())
            };
            let at = |keys: &[Keyframe], time: f32| {
                keys.iter().position(|k| k.time.to_bits() == time.to_bits())
            };
            for gone in &seen.keyframes {
                if at(now, gone.time).is_some() {
                    continue;
                }
                let start = held(gone.time, &self.keys);
                if let Some(i) = at(&from.keyframes, start.unwrap_or(gone.time)) {
                    from.keyframes.remove(i);
                }
                if let Some(start) = start {
                    self.keys.remove(&(seen.bone_id.clone(), start.to_bits()));
                }
            }
            for key in now {
                if at(&seen.keyframes, key.time).is_some_and(|i| same(&seen.keyframes[i], key)) {
                    continue;
                }
                let mut key = key.clone();
                key.time = held(key.time, &self.keys).unwrap_or(key.time);
                match at(&from.keyframes, key.time) {
                    Some(i) => from.keyframes[i] = key,
                    None => {
                        let i = from.keyframes.partition_point(|k| k.time < key.time);
                        from.keyframes.insert(i, key);
                    }
                }
            }
        }
    }

    /// The drag's tracks as `clip` has them now.
    fn saw(&mut self, clip: &AnimationClip) {
        self.seen = self
            .tracks
            .iter()
            .map(|from| {
                let now = clip.tracks.iter().find(|t| t.bone_id == from.bone_id);
                BoneTrack {
                    bone_id: from.bone_id.clone(),
                    keyframes: now.map(|t| t.keyframes.clone()).unwrap_or_default(),
                }
            })
            .collect();
    }
}

pub struct SequenceModel {
    pub doc: AnimDocument<AnimSeqAsset>,
    pub selection: AnimSelection,
    pub keys: BTreeSet<KeyId>,
    pub auto_key: bool,
    /// The bones keys are made from. Filled by the view.
    pub skeleton: Skeleton,
    clipboard: Vec<(String, Keyframe)>,
    moving: Option<Moving>,
}

crate::editor_model!(
    SequenceModel,
    <pulsar_reflection::AnimationSequenceAssetKind as pulsar_reflection::AssetKind>::KIND
);

impl SequenceModel {
    pub fn open(store: Arc<dyn DocStore>, path: &Path) -> Result<Self, String> {
        let doc = AnimDocument::open(store, path, "")?;
        Ok(Self {
            doc,
            selection: AnimSelection::None,
            keys: BTreeSet::new(),
            auto_key: true,
            skeleton: Skeleton::default(),
            clipboard: Vec::new(),
            moving: None,
        })
    }

    /// An empty model to show a tab with while the clip at `path` is made and
    /// read off the UI thread.
    pub fn placeholder(path: &Path) -> Result<Self, String> {
        let clip = AnimationClip {
            name: String::new(),
            duration: 1.0,
            fps: 30.0,
            tracks: Vec::new(),
        };
        let empty = AnimSeqAsset::new(None, clip).to_text();
        Self::open(Arc::new(Placeholder(empty.into_bytes())), path)
    }

    pub fn asset(&self) -> &AnimSeqAsset {
        self.doc.value()
    }
    pub fn clip(&self) -> &AnimationClip {
        &self.asset().clip
    }
    pub fn length(&self) -> f32 {
        self.clip().duration.max(0.01)
    }
    pub fn fps(&self) -> f32 {
        self.clip().fps_clamped()
    }
    /// Two keys this close are on the same frame.
    fn near(&self) -> f32 {
        0.4 / self.fps()
    }
    fn on_frame(&self, t: f32) -> f32 {
        ((t * self.fps()).round() / self.fps()).clamp(0.0, self.clip().duration)
    }

    pub fn bone(&self) -> Option<&str> {
        match &self.selection {
            AnimSelection::Bone { id } => Some(id),
            _ => None,
        }
    }
    pub fn select_bone(&mut self, id: &str) {
        if self.bone() != Some(id) {
            self.keys.clear();
        }
        self.selection = AnimSelection::Bone { id: id.into() };
    }
    pub fn select_event(&mut self, id: &str) {
        let f = &self.asset().features;
        self.selection = if f.notify_states.iter().any(|s| s.id == id) {
            AnimSelection::NotifyState { id: id.into() }
        } else {
            AnimSelection::Notify { id: id.into() }
        };
        self.keys.clear();
    }

    pub fn key_at(&self, bone: &str, t: f32) -> Option<&Keyframe> {
        let near = self.near();
        let track = self.clip().track(bone)?;
        track.keyframes.iter().find(|k| (k.time - t).abs() < near)
    }
    pub fn key(&self, id: &KeyId) -> Option<&Keyframe> {
        let track = self.clip().track(&id.0)?;
        track.keyframes.iter().find(|k| k.time.to_bits() == id.1)
    }

    /// A bone's local transform at a time: its track, or how the skeleton binds it.
    pub fn pose(&self, bone: &str, t: f32) -> Transform {
        self.clip()
            .track(bone)
            .and_then(|track| track.sample(t))
            .or_else(|| self.skeleton.bone(bone).map(|b| b.bind_transform.clone()))
            .unwrap_or_default()
    }

    /// Change a bone's pose at `t`. Auto key makes the key when there is none.
    pub fn set_pose(
        &mut self,
        bone: &str,
        t: f32,
        gesture: &str,
        change: impl FnOnce(&mut Transform),
    ) -> Result<(), String> {
        let near = self.near();
        let here = self.key_at(bone, t).map(|k| k.time);
        if here.is_none() && !self.auto_key {
            return Err(t!("SkeletalEditor.SequenceModel.TurnOnAutoKeyOrAdd").to_string());
        }
        let time = here.unwrap_or_else(|| self.on_frame(t));
        let mut pose = self.pose(bone, time);
        change(&mut pose);
        let label = t!(
            "SkeletalEditor.SequenceModel.PoseBone",
            bone = self.bone_name(bone)
        )
        .to_string();
        self.doc.edit(&label, Some(gesture), |a| {
            put_key(&mut a.clip, bone, time, pose, near);
            (true, ())
        });
        Ok(())
    }

    pub fn bone_name(&self, id: &str) -> String {
        self.skeleton
            .bone(id)
            .map_or_else(|| id.to_string(), |b| b.name.clone())
    }

    pub fn add_key(&mut self, bone: &str, t: f32) -> Result<(), String> {
        if self.key_at(bone, t).is_some() {
            return Err(t!("SkeletalEditor.SequenceModel.ThisFrameAlreadyHasAKey").to_string());
        }
        let time = self.on_frame(t);
        let pose = self.pose(bone, time);
        let near = self.near();
        self.doc
            .apply(&t!("SkeletalEditor.SequenceModel.AddKey"), |a| {
                put_key(&mut a.clip, bone, time, pose, near);
            });
        self.keys = BTreeSet::from([(bone.to_string(), time.to_bits())]);
        Ok(())
    }

    pub fn delete_keys(&mut self) -> bool {
        let keys = std::mem::take(&mut self.keys);
        if keys.is_empty() {
            return false;
        }
        self.doc
            .edit(&t!("SkeletalEditor.SequenceModel.DeleteKeys"), None, |a| {
                let mut gone = false;
                for track in &mut a.clip.tracks {
                    let before = track.keyframes.len();
                    let bone = track.bone_id.clone();
                    track
                        .keyframes
                        .retain(|k| !keys.contains(&(bone.clone(), k.time.to_bits())));
                    gone |= track.keyframes.len() != before;
                }
                a.clip.tracks.retain(|t| !t.keyframes.is_empty());
                (gone, gone)
            })
    }

    pub fn select_track(&mut self, bone: &str) {
        self.keys = self
            .clip()
            .track(bone)
            .into_iter()
            .flat_map(|t| &t.keyframes)
            .map(|k| (bone.to_string(), k.time.to_bits()))
            .collect();
    }
    pub fn select_all(&mut self) {
        self.keys = self
            .clip()
            .tracks
            .iter()
            .flat_map(|t| {
                t.keyframes
                    .iter()
                    .map(|k| (t.bone_id.clone(), k.time.to_bits()))
            })
            .collect();
    }

    pub fn copy(&mut self) -> usize {
        self.clipboard = self
            .keys
            .iter()
            .filter_map(|id| Some((id.0.clone(), self.key(id)?.clone())))
            .collect();
        self.clipboard.len()
    }

    /// Put the copied keys down so the first is at `t`.
    pub fn paste(&mut self, t: f32) -> Result<(), String> {
        let first = self
            .clipboard
            .iter()
            .map(|(_, k)| k.time)
            .fold(f32::MAX, f32::min);
        let (length, near, at) = (self.clip().duration, self.near(), self.on_frame(t));
        let pasted: Vec<(String, Keyframe)> = self
            .clipboard
            .iter()
            .map(|(bone, k)| {
                let mut k = k.clone();
                k.time = k.time - first + at;
                (bone.clone(), k)
            })
            .filter(|(_, k)| k.time <= length + 1e-4)
            .collect();
        if pasted.is_empty() {
            return Err(t!("SkeletalEditor.SequenceModel.ThereAreNoCopiedKeysThat").to_string());
        }
        self.keys = pasted
            .iter()
            .map(|(b, k)| (b.clone(), k.time.to_bits()))
            .collect();
        self.doc
            .apply(&t!("SkeletalEditor.SequenceModel.PasteKeys"), |a| {
                for (bone, key) in pasted {
                    let track = track_of(&mut a.clip, &bone);
                    track
                        .keyframes
                        .retain(|k| (k.time - key.time).abs() >= near);
                    let at = track.keyframes.partition_point(|k| k.time < key.time);
                    track.keyframes.insert(at, key);
                }
            });
        Ok(())
    }

    /// Begin dragging the selected keys.
    pub fn begin_move(&mut self) {
        let bones: BTreeSet<&str> = self.keys.iter().map(|k| k.0.as_str()).collect();
        let tracks: Vec<BoneTrack> = self
            .clip()
            .tracks
            .iter()
            .filter(|t| bones.contains(t.bone_id.as_str()))
            .cloned()
            .collect();
        self.moving = Some(Moving {
            seen: tracks.clone(),
            tracks,
            keys: self.keys.clone(),
            offset: 0.0,
        });
    }

    /// Move the selected keys by `dt` from where the drag began. Keys they land
    /// on give way.
    pub fn move_keys(&mut self, dt: f32) {
        let Some(mut moving) = self.moving.take() else {
            return;
        };
        moving.take_others(self.clip());
        let (length, near) = (self.clip().duration, self.near());
        let times = moving.keys.iter().map(|k| f32::from_bits(k.1));
        let first = times.clone().fold(f32::MAX, f32::min);
        let last = times.fold(0.0, f32::max);
        let dt = dt.clamp(-first, (length - last).max(-first));
        let mut selected = BTreeSet::new();
        let tracks: Vec<BoneTrack> = moving
            .tracks
            .iter()
            .map(|track| {
                let (mut moved, mut rest): (Vec<Keyframe>, Vec<Keyframe>) =
                    track.keyframes.iter().cloned().partition(|k| {
                        moving
                            .keys
                            .contains(&(track.bone_id.clone(), k.time.to_bits()))
                    });
                for k in &mut moved {
                    k.time += dt;
                    selected.insert((track.bone_id.clone(), k.time.to_bits()));
                }
                rest.retain(|r| moved.iter().all(|m| (m.time - r.time).abs() >= near));
                rest.extend(moved);
                rest.sort_by(|a, b| a.time.total_cmp(&b.time));
                BoneTrack {
                    bone_id: track.bone_id.clone(),
                    keyframes: rest,
                }
            })
            .collect();
        self.doc.edit(
            &t!("SkeletalEditor.SequenceModel.MoveKeys"),
            Some("keys"),
            |a| {
                for track in tracks {
                    if let Some(t) = a.clip.track_mut(&track.bone_id) {
                        *t = track;
                    }
                }
                (true, ())
            },
        );
        self.keys = selected;
        moving.offset = dt;
        moving.saw(self.clip());
        self.moving = Some(moving);
    }

    pub fn end_move(&mut self) {
        self.moving = None;
        self.doc.end_gesture();
    }

    /// Set a channel of the keys being dragged in the curve view.
    pub fn set_key_value(&mut self, id: &KeyId, c: usize, value: f32) {
        if let Some(mut moving) = self.moving.take() {
            moving.take_others(self.clip());
            self.moving = Some(moving);
        }
        self.doc.edit(
            &t!("SkeletalEditor.SequenceModel.MoveKeys"),
            Some("keys"),
            |a| {
                let key = a
                    .clip
                    .track_mut(&id.0)
                    .and_then(|t| t.keyframes.iter_mut().find(|k| k.time.to_bits() == id.1));
                if let Some(key) = key {
                    let mut pose = key.transform.clone();
                    set_channel(&mut pose, c, value);
                    key.set_transform(pose);
                }
                (true, ())
            },
        );
        // The next step of the drag starts from the moved tracks.
        if let Some(mut moving) = self.moving.take() {
            let at = moving.keys.iter().find(|k| k.0 == id.0).cloned();
            if let (Some(at), Some(track)) = (
                at.filter(|_| moving.keys.len() == 1),
                moving.tracks.iter_mut().find(|t| t.bone_id == id.0),
            ) {
                if let Some(key) = track
                    .keyframes
                    .iter_mut()
                    .find(|k| k.time.to_bits() == at.1)
                {
                    let mut pose = key.transform.clone();
                    set_channel(&mut pose, c, value);
                    key.set_transform(pose);
                }
            }
            moving.saw(self.clip());
            self.moving = Some(moving);
        }
    }

    /// How the selected keys lead to the next one. `None` if they differ.
    pub fn interpolation(&self) -> Option<KeyInterpolation> {
        let mut modes = self
            .keys
            .iter()
            .filter_map(|k| self.key(k))
            .map(|k| k.rotation_interpolation);
        let first = modes.next()?;
        modes.all(|m| m == first).then_some(first)
    }

    pub fn set_interpolation(&mut self, mode: KeyInterpolation) {
        let keys = self.keys.clone();
        self.doc
            .apply(&t!("SkeletalEditor.SequenceModel.SetInterpolation"), |a| {
                for track in &mut a.clip.tracks {
                    let picked: Vec<usize> = (0..track.keyframes.len())
                        .filter(|i| {
                            let time = track.keyframes[*i].time.to_bits();
                            keys.contains(&(track.bone_id.clone(), time))
                        })
                        .collect();
                    set_mode(track, &picked, mode);
                }
            });
    }

    /// Make every key of a bone, or of the whole clip, smooth.
    pub fn smooth(&mut self, bone: Option<&str>) {
        self.doc
            .apply(&t!("SkeletalEditor.SequenceModel.SmoothKeys"), |a| {
                for track in &mut a.clip.tracks {
                    if bone.is_none_or(|b| b == track.bone_id) {
                        let all: Vec<usize> = (0..track.keyframes.len()).collect();
                        set_mode(track, &all, KeyInterpolation::CubicSpline);
                    }
                }
            });
    }

    /// The slope of a channel on one side of a key, in units per second.
    pub fn slope(&self, id: &KeyId, c: usize, before: bool) -> f32 {
        let Some(track) = self.clip().track(&id.0) else {
            return 0.0;
        };
        let t = f32::from_bits(id.1);
        // Short enough that a curve between close keys is still straight.
        let h = (t * 2e-5).max(2.5e-4) * if before { -1.0 } else { 1.0 };
        match (track.sample(t), track.sample(t + h)) {
            (Some(a), Some(b)) => {
                let mut d = channel(&b, c) - channel(&a, c);
                if c / 3 == 1 {
                    d = (d + 540.0).rem_euclid(360.0) - 180.0;
                }
                d / h
            }
            _ => 0.0,
        }
    }

    /// Set the slope of a channel through a smooth key.
    pub fn set_slope(&mut self, id: &KeyId, c: usize, slope: f32) {
        self.doc.edit(
            &t!("SkeletalEditor.SequenceModel.EditSlope"),
            Some("slope"),
            |a| {
                let key = a
                    .clip
                    .track_mut(&id.0)
                    .and_then(|t| t.keyframes.iter_mut().find(|k| k.time.to_bits() == id.1));
                let Some(key) = key else {
                    return (false, ());
                };
                match c / 3 {
                    0 => {
                        key.in_tangent.translation[c] = slope;
                        key.out_tangent.translation[c] = slope;
                    }
                    1 => {
                        // Turn the slope of one angle into the quaternion's slope,
                        // keeping what the other two angles do.
                        let q0 = quaternion(&key.transform);
                        let toward = |c: usize| {
                            let mut t = key.transform.clone();
                            set_channel(&mut t, c, channel(&key.transform, c) + 0.05);
                            let mut q = quaternion(&t);
                            if dot(q, q0) < 0.0 {
                                q = q.map(|v| -v);
                            }
                            let d: [f32; 4] = std::array::from_fn(|i| (q[i] - q0[i]) / 0.05);
                            d
                        };
                        let side = key.rotation_quaternion.map_or(1.0, |q| dot(q, q0).signum());
                        let axes = [toward(3), toward(4), toward(5)];
                        let now = key.out_tangent.rotation.map(|v| v * side);
                        let mut rates = solve(&axes, now);
                        rates[c - 3] = slope;
                        let tangent: [f32; 4] = std::array::from_fn(|i| {
                            side * (0..3).map(|a| axes[a][i] * rates[a]).sum::<f32>()
                        });
                        key.in_tangent.rotation = tangent;
                        key.out_tangent.rotation = tangent;
                    }
                    _ => {
                        key.in_tangent.scale[c - 6] = slope;
                        key.out_tangent.scale[c - 6] = slope;
                    }
                }
                (true, ())
            },
        );
    }

    /// Swap left and right.
    pub fn mirror(&mut self) {
        let names: Vec<String> = self.skeleton.bones.iter().map(|b| b.id.clone()).collect();
        self.doc
            .apply(&t!("SkeletalEditor.SequenceModel.MirrorClip"), |a| {
                for track in &mut a.clip.tracks {
                    if let Some(other) = other_side(&track.bone_id).filter(|o| names.contains(o)) {
                        track.bone_id = other;
                    }
                    for key in &mut track.keyframes {
                        let t = &mut key.transform;
                        t.translation.x = -t.translation.x;
                        t.rotation.y = -t.rotation.y;
                        t.rotation.z = -t.rotation.z;
                        for q in key
                            .rotation_quaternion
                            .iter_mut()
                            .chain([&mut key.in_tangent.rotation, &mut key.out_tangent.rotation])
                        {
                            q[1] = -q[1];
                            q[2] = -q[2];
                        }
                        key.in_tangent.translation[0] *= -1.0;
                        key.out_tangent.translation[0] *= -1.0;
                    }
                }
            });
        self.keys.clear();
    }

    /// Change the clip's length. Keys and events past the end are dropped or
    /// pulled in with it.
    pub fn set_length(&mut self, length: f32) {
        self.doc.edit(
            &t!("SkeletalEditor.SequenceModel.SetLength"),
            Some("length"),
            |a| {
                let length = length.clamp(0.05, 3600.0);
                a.clip.duration = length;
                for t in &mut a.clip.tracks {
                    t.keyframes.retain(|k| k.time <= length + 1e-4);
                }
                a.clip.tracks.retain(|t| !t.keyframes.is_empty());
                for n in &mut a.features.notifies {
                    n.time = n.time.min(length);
                }
                for s in &mut a.features.notify_states {
                    s.end = s.end.min(length);
                    s.start = s.start.min((s.end - 0.01).max(0.0));
                }
                for curve in &mut a.features.curves {
                    let late: Vec<String> = (0..curve.len())
                        .filter_map(|i| curve.key(i))
                        .filter(|k| k.1 > length)
                        .map(|k| k.0.to_string())
                        .collect();
                    late.iter().for_each(|id| {
                        curve.remove_key(id);
                    });
                }
                (true, ())
            },
        );
    }

    // ---- curves ---------------------------------------------------------

    pub fn curve(&self, id: &str) -> Option<&AnimationCurve> {
        self.asset().features.curves.iter().find(|c| c.id() == id)
    }

    pub fn add_curve(&mut self) {
        let taken: Vec<String> = self
            .asset()
            .features
            .curves
            .iter()
            .map(|c| c.name().to_string())
            .collect();
        let name = (1..)
            .map(|i| {
                if i == 1 {
                    "Curve".into()
                } else {
                    format!("Curve{i}")
                }
            })
            .find(|n| !taken.contains(n))
            .unwrap_or_default();
        if let Ok(curve) = AnimationCurve::new(name, false) {
            self.selection = AnimSelection::Curve {
                id: curve.id().to_string(),
            };
            self.doc
                .apply(&t!("SkeletalEditor.SequenceModel.AddCurve"), |a| {
                    a.features.curves.push(curve)
                });
        }
    }

    pub fn curve_edit(
        &mut self,
        id: &str,
        label: &str,
        gesture: Option<&str>,
        edit: impl FnOnce(&mut AnimationCurve, f32) -> Result<(), String>,
    ) -> Result<(), String> {
        self.doc.edit(label, gesture, |a| {
            let length = a.clip.duration;
            let curve = a.features.curves.iter_mut().find(|c| c.id() == id);
            let result = curve
                .ok_or_else(|| t!("SkeletalEditor.SequenceModel.TheCurveIsGone").to_string())
                .and_then(|c| edit(c, length));
            (result.is_ok(), result)
        })
    }

    pub fn add_curve_key(&mut self, id: &str, t: f32, value: f32) -> Result<(), String> {
        self.curve_edit(
            id,
            &t!("SkeletalEditor.SequenceModel.AddCurveKey"),
            None,
            |c, length| {
                let value = match c.is_vector() {
                    true => CurveValue::Vector(crate::core::Vec3::new(value, value, value)),
                    false => CurveValue::Float(value),
                };
                let key = uuid::Uuid::new_v4().to_string();
                c.set_key(key, t, value, CurveInterpolation::Linear, length)
            },
        )
    }

    // ---- events ---------------------------------------------------------

    pub fn notify_edit<R>(
        &mut self,
        label: &str,
        gesture: Option<&str>,
        edit: impl FnOnce(&mut NotifyView<'_>, f32) -> (bool, R),
    ) -> R {
        self.doc.edit(label, gesture, |a| {
            let limit = a.clip.duration;
            let f = &mut a.features;
            let mut view = NotifyView {
                notifies: &mut f.notifies,
                states: &mut f.notify_states,
                schemas: &mut f.notify_schemas,
            };
            edit(&mut view, limit)
        })
    }

    /// Delete what is selected: keys first, then an event or a curve.
    pub fn delete_selected(&mut self) -> bool {
        match self.selection.clone() {
            AnimSelection::Notify { id } | AnimSelection::NotifyState { id } => {
                self.selection = AnimSelection::None;
                self.notify_edit(
                    &t!("SkeletalEditor.SequenceModel.DeleteEvent"),
                    None,
                    |v, _| {
                        let gone = v.delete(&id);
                        (gone, gone)
                    },
                )
            }
            AnimSelection::Curve { id } => {
                self.selection = AnimSelection::None;
                self.doc
                    .apply(&t!("SkeletalEditor.SequenceModel.DeleteCurve"), |a| {
                        a.features.curves.retain(|c| c.id() != id)
                    });
                true
            }
            _ => self.delete_keys(),
        }
    }

    pub fn validation(&self) -> Vec<Diagnostic> {
        let a = self.asset();
        let mut features = a.features.clone();
        let mut out = NotifyView {
            notifies: &mut features.notifies,
            states: &mut features.notify_states,
            schemas: &mut features.notify_schemas,
        }
        .diagnostics(a.clip.duration);
        for track in &a.clip.tracks {
            if !self.skeleton.bones.is_empty() && self.skeleton.bone(&track.bone_id).is_none() {
                let bone = &track.bone_id;
                let text = t!(
                    "SkeletalEditor.SequenceModel.TheClipMovesBoneABone",
                    bone = bone
                )
                .to_string();
                out.push(Diagnostic::warning("sequence.unknown_bone", text).at(bone.clone()));
            }
        }
        out
    }

    /// Drop selected keys that are gone, after undo or someone else's edit.
    pub fn prune(&mut self) {
        let keys = std::mem::take(&mut self.keys);
        self.keys = keys.into_iter().filter(|k| self.key(k).is_some()).collect();
        let f = &self.asset().features;
        let gone = match &self.selection {
            AnimSelection::Notify { id } => !f.notifies.iter().any(|n| &n.id == id),
            AnimSelection::NotifyState { id } => !f.notify_states.iter().any(|n| &n.id == id),
            AnimSelection::Curve { id } => self.curve(id).is_none(),
            _ => false,
        };
        if gone {
            self.selection = AnimSelection::None;
        }
    }
}

/// Which of the selection's kinds an event id is, for either editor.
pub fn event_kind(selection: &AnimSelection) -> Option<(NotifyKind, &str)> {
    match selection {
        AnimSelection::Notify { id } => Some((NotifyKind::Notify, id)),
        AnimSelection::NotifyState { id } => Some((NotifyKind::State, id)),
        _ => None,
    }
}

fn track_of<'a>(clip: &'a mut AnimationClip, bone: &str) -> &'a mut BoneTrack {
    let i = clip.tracks.iter().position(|t| t.bone_id == bone);
    let i = i.unwrap_or_else(|| {
        clip.tracks.push(BoneTrack {
            bone_id: bone.into(),
            keyframes: Vec::new(),
        });
        clip.tracks.len() - 1
    });
    &mut clip.tracks[i]
}

fn put_key(clip: &mut AnimationClip, bone: &str, time: f32, pose: Transform, near: f32) {
    let track = track_of(clip, bone);
    let at = track
        .keyframes
        .iter()
        .position(|k| (k.time - time).abs() < near)
        .unwrap_or_else(|| track.insert_keyframe(time, pose.clone()));
    track.keyframes[at].set_transform(pose);
}

fn set_mode(track: &mut BoneTrack, picked: &[usize], mode: KeyInterpolation) {
    if picked.is_empty() {
        return;
    }
    let cubic = mode == KeyInterpolation::CubicSpline;
    if cubic {
        align_rotations(track);
    }
    for &i in picked {
        if cubic {
            let slope = smooth_slope(track, i);
            track.keyframes[i].in_tangent = slope;
            track.keyframes[i].out_tangent = slope;
            if i + 1 < track.keyframes.len() && !picked.contains(&(i + 1)) {
                track.keyframes[i + 1].in_tangent = smooth_slope(track, i + 1);
            }
        }
        let key = &mut track.keyframes[i];
        key.translation_interpolation = mode;
        key.rotation_interpolation = mode;
        key.scale_interpolation = mode;
    }
}

/// How fast each angle turns to give a quaternion slope (least squares).
fn solve(axes: &[[f32; 4]; 3], slope: [f32; 4]) -> [f32; 3] {
    let m: [[f32; 3]; 3] = std::array::from_fn(|i| std::array::from_fn(|j| dot(axes[i], axes[j])));
    let v: [f32; 3] = std::array::from_fn(|i| dot(axes[i], slope));
    let det = |m: &[[f32; 3]; 3]| {
        m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
            - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
    };
    let whole = det(&m);
    if whole.abs() < 1e-22 {
        return [0.0; 3];
    }
    std::array::from_fn(|c| {
        let mut with = m;
        (0..3).for_each(|r| with[r][c] = v[r]);
        det(&with) / whole
    })
}

/// The bone's name on the other side of the body.
pub fn other_side(id: &str) -> Option<String> {
    const SIDES: [(&str, &str); 6] = [
        ("_l", "_r"),
        ("_L", "_R"),
        (".l", ".r"),
        (".L", ".R"),
        ("Left", "Right"),
        ("left", "right"),
    ];
    for (l, r) in SIDES {
        for (a, b) in [(l, r), (r, l)] {
            if a.len() == 2 {
                if let Some(stem) = id.strip_suffix(a) {
                    return Some(format!("{stem}{b}"));
                }
            } else if id.contains(a) {
                return Some(id.replacen(a, b, 1));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anim_editors::document::AnimAsset;
    use crate::anim_editors::store::MemStore;
    use crate::core::sample::sample_assets;

    fn model() -> SequenceModel {
        model_of(|_| {})
    }

    fn model_of(change: impl FnOnce(&mut AnimSeqAsset)) -> SequenceModel {
        let (skeleton, mut seq) = sample_assets();
        change(&mut seq);
        let store = Arc::new(MemStore::default());
        let path = Path::new("run.animseq");
        store.write_atomic(path, seq.to_text().as_bytes()).unwrap();
        let mut m = SequenceModel::open(store, path).unwrap();
        m.skeleton = skeleton.skeleton();
        m
    }

    fn busiest(m: &SequenceModel) -> String {
        let t = m.clip().tracks.iter().max_by_key(|t| t.keyframes.len());
        t.unwrap().bone_id.clone()
    }

    #[test]
    fn a_placeholder_cannot_be_saved() {
        let mut model = SequenceModel::placeholder(std::path::Path::new("Old.skelanim")).unwrap();
        assert!(model.doc.save_overwrite().is_err());
    }

    #[test]
    fn auto_key_writes_at_the_frame_and_one_drag_is_one_undo() {
        // Only the first and last keys, so there are frames between them.
        let mut m = model_of(|seq| {
            for track in &mut seq.clip.tracks {
                let last = track.keyframes.pop();
                track.keyframes.truncate(1);
                track.keyframes.extend(last);
            }
        });
        let bone = busiest(&m);
        let count = m.clip().track(&bone).unwrap().keyframes.len();
        // Just off a frame that has no key.
        let step = 1.0 / m.fps();
        let free = (1..).find(|i| m.key_at(&bone, *i as f32 * step).is_none());
        let t = (free.unwrap() as f32 + 0.02) * step;
        for v in [10.0, 20.0, 30.0] {
            m.set_pose(&bone, t, "g", |p| set_channel(p, 3, v)).unwrap();
        }
        m.doc.end_gesture();
        let written = m.key_at(&bone, t).unwrap().time;
        assert!((channel(&m.pose(&bone, written), 3) - 30.0).abs() < 1e-3);
        assert!(m.doc.undo());
        assert_eq!(m.clip().track(&bone).unwrap().keyframes.len(), count);
        assert!(!m.doc.can_undo());
        m.auto_key = false;
        assert!(m.set_pose(&bone, t, "g", |_| {}).is_err());
    }

    #[test]
    fn a_drag_keeps_what_others_change_meanwhile() {
        let mut m = model();
        let bone = busiest(&m);
        let times: Vec<f32> = m
            .clip()
            .track(&bone)
            .unwrap()
            .keyframes
            .iter()
            .map(|k| k.time)
            .collect();
        let (dragged, changed, removed) = (times[1], times[3], times[5]);
        let added = (times[6] + times[7]) / 2.0;
        m.keys = BTreeSet::from([(bone.clone(), dragged.to_bits())]);
        m.begin_move();
        let step = (times[2] - times[1]) / 2.0;
        m.move_keys(step);

        // Someone else edits the same bone while the key is held.
        let mut theirs = m.doc.value().clone();
        let track = theirs.clip.track_mut(&bone).unwrap();
        track.keyframes.retain(|k| k.time != removed);
        let key = track
            .keyframes
            .iter_mut()
            .find(|k| k.time == changed)
            .unwrap();
        key.transform.translation.x += 2.0;
        let new_x = key.transform.translation.x;
        let held = track
            .keyframes
            .iter_mut()
            .find(|k| k.time == dragged + step)
            .unwrap();
        held.transform.translation.y += 3.0;
        let new_y = held.transform.translation.y;
        let mut extra = track.keyframes[0].clone();
        extra.time = added;
        let at = track.keyframes.partition_point(|k| k.time < added);
        track.keyframes.insert(at, extra);
        assert!(m.doc.apply_shared(AnimAsset::shared_json(&theirs)).unwrap());

        m.move_keys(step / 2.0);
        let keys = &m.clip().track(&bone).unwrap().keyframes;
        let at = |t: f32| keys.iter().find(|k| (k.time - t).abs() < 1e-5);
        assert!(at(added).is_some(), "their new key stays");
        assert!(at(removed).is_none(), "their removed key stays gone");
        assert_eq!(at(changed).unwrap().transform.translation.x, new_x);
        let held = at(dragged + step / 2.0).expect("the held key moved");
        assert_eq!(held.transform.translation.y, new_y, "with their change");
        assert!(at(dragged).is_none() && at(dragged + step).is_none());
        m.end_move();
    }

    #[test]
    fn moving_keys_back_restores_what_they_passed_over() {
        let mut m = model();
        let bone = busiest(&m);
        let before = serde_json::to_string(m.clip()).unwrap();
        let time = m.clip().track(&bone).unwrap().keyframes[1].time;
        let next = m.clip().track(&bone).unwrap().keyframes[2].time;
        m.keys = BTreeSet::from([(bone.clone(), time.to_bits())]);
        m.begin_move();
        m.move_keys(next - time);
        let n = m.clip().track(&bone).unwrap().keyframes.len();
        m.move_keys(0.0);
        assert_eq!(m.clip().track(&bone).unwrap().keyframes.len(), n + 1);
        assert_eq!(serde_json::to_string(m.clip()).unwrap(), before);
        m.move_keys(99.0);
        assert!((f32::from_bits(m.keys.first().unwrap().1) - m.clip().duration).abs() < 1e-4);
        m.end_move();
    }

    #[test]
    fn smooth_keys_keep_their_values_and_slopes_can_be_set() {
        let mut m = model();
        let bone = busiest(&m);
        let keys: Vec<f32> = m
            .clip()
            .track(&bone)
            .unwrap()
            .keyframes
            .iter()
            .map(|k| k.time)
            .collect();
        let before: Vec<f32> = keys
            .iter()
            .map(|t| channel(&m.pose(&bone, *t), 3))
            .collect();
        m.smooth(Some(&bone));
        for (t, v) in keys.iter().zip(before) {
            assert!((channel(&m.pose(&bone, *t), 3) - v).abs() < 0.05);
        }
        let id = (bone.clone(), keys[1].to_bits());
        m.set_slope(&id, 3, 90.0);
        assert!(
            (m.slope(&id, 3, false) - 90.0).abs() < 4.0,
            "{}",
            m.slope(&id, 3, false)
        );
        assert!((m.slope(&id, 3, true) - 90.0).abs() < 4.0);
    }

    #[test]
    fn copy_paste_delete_and_mirror() {
        let mut m = model();
        let bone = busiest(&m);
        m.select_track(&bone);
        assert!(m.copy() > 1);
        m.keys = m.keys.iter().take(1).cloned().collect();
        m.copy();
        m.paste(m.length() * 0.5).unwrap();
        assert!(m.key_at(&bone, m.on_frame(m.length() * 0.5)).is_some());
        assert!(m.delete_selected());
        assert!(m.keys.is_empty());
        assert_eq!(other_side("thigh_l").as_deref(), Some("thigh_r"));
        assert_eq!(other_side("LeftArm").as_deref(), Some("RightArm"));
        assert_eq!(other_side("spine"), None);
        let text = serde_json::to_string(m.clip()).unwrap();
        m.mirror();
        m.mirror();
        assert_eq!(
            serde_json::to_string(m.clip())
                .unwrap()
                .replace("-0.0", "0.0"),
            text.replace("-0.0", "0.0")
        );
    }
}
