//! How a bone's keys are written in an `.animseq`: a few as they are, for a
//! person to read, and a recording's hundreds as one string.
//!
//! The string is base64 of little-endian `f32`s: the number of places, of
//! scales and of ways to the next key (one if it never changes, else one per
//! key), then for every key its time and rotation `[x, y, z, w]`, then the
//! places, the scales and the ways. A way is the sum of [`STEPS`] of what holds
//! until the next key. Nothing is rounded.

use base64::prelude::{Engine as _, BASE64_STANDARD};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::animation::{BoneTrack, KeyInterpolation, Keyframe};
use crate::math::Transform;

/// Tracks with fewer keys stay readable.
const FEW: usize = 32;
/// The place, the rotation and the scale of a key, where they hold.
const STEPS: [u8; 3] = [1, 2, 4];

#[derive(Serialize, Deserialize)]
struct Record {
    bone_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    packed: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    keyframes: Option<Vec<Keyframe>>,
}

/// What of `key` holds until the next one, of [`STEPS`]. `None` for a key the
/// string has no room for: one with tangents, or with angles alone.
fn way(key: &Keyframe) -> Option<u8> {
    let modes = [
        key.translation_interpolation,
        key.rotation_interpolation,
        key.scale_interpolation,
    ];
    let plain = key.rotation_quaternion.is_some()
        && !modes.contains(&KeyInterpolation::CubicSpline)
        && key.in_tangent.is_zero()
        && key.out_tangent.is_zero();
    let holds = modes.iter().zip(STEPS);
    let holds = holds.filter(|(mode, _)| **mode == KeyInterpolation::Step);
    plain.then(|| holds.map(|(_, step)| step).sum())
}

/// Whether `track` is written as one string: many keys whose rotations are
/// quaternions and that need no tangents, as every importer and recorder
/// makes them.
pub(crate) fn is_packed(track: &BoneTrack) -> bool {
    track.keyframes.len() >= FEW && track.keyframes.iter().all(|key| way(key).is_some())
}

/// All of them, or the one that they all are.
fn once<T: PartialEq>(mut all: Vec<T>) -> Vec<T> {
    if all.iter().all(|value| *value == all[0]) {
        all.truncate(1);
    }
    all
}

fn pack(keys: &[Keyframe]) -> String {
    let places = keys.iter().map(|key| key.transform.translation.to_array());
    let scales = keys.iter().map(|key| key.transform.scale.to_array());
    let ways = keys
        .iter()
        .map(|key| f32::from(way(key).unwrap_or_default()));
    let places = once(places.collect());
    let scales = once(scales.collect());
    let ways = once(ways.collect());
    let mut numbers = [places.len(), scales.len(), ways.len()]
        .map(|count| count as f32)
        .to_vec();
    for key in keys {
        numbers.push(key.time);
        numbers.extend(key.rotation_quaternion.unwrap_or_default());
    }
    numbers.extend(places.iter().chain(&scales).flatten().chain(&ways));
    let bytes: Vec<u8> = numbers.iter().flat_map(|it| it.to_le_bytes()).collect();
    BASE64_STANDARD.encode(bytes)
}

fn unpack(text: &str) -> Option<Vec<Keyframe>> {
    let bytes = BASE64_STANDARD.decode(text).ok()?;
    let (chunks, []) = bytes.as_chunks::<4>() else {
        return None;
    };
    let numbers: Vec<f32> = chunks.iter().map(|it| f32::from_le_bytes(*it)).collect();
    let (counts, rest) = numbers.split_first_chunk::<3>()?;
    let [places, scales, ways] = counts.map(|count| count as usize);
    let besides = places
        .checked_add(scales)?
        .checked_mul(3)?
        .checked_add(ways)?;
    let keyed = rest.len().checked_sub(besides)?;
    let count = keyed / 5;
    let fits = |many: usize| many == 1 || many == count;
    if count == 0 || keyed % 5 != 0 || !fits(places) || !fits(scales) || !fits(ways) {
        return None;
    }
    let (keys, rest) = rest.split_at(keyed);
    let (places, rest) = rest.split_at(places * 3);
    let (scales, ways) = rest.split_at(scales * 3);
    let at = |all: &[f32], key: usize| {
        let from = if all.len() == 3 { 0 } else { key * 3 };
        [all[from], all[from + 1], all[from + 2]]
    };
    let keys = keys.chunks_exact(5).enumerate().map(|(n, key)| {
        let rotation = [key[1], key[2], key[3], key[4]];
        let to = Transform::from_trs(at(places, n), rotation, at(scales, n));
        let way = ways[if ways.len() == 1 { 0 } else { n }] as u8;
        let [translation, turn, scale] = STEPS.map(|step| {
            if way & step == 0 {
                KeyInterpolation::Linear
            } else {
                KeyInterpolation::Step
            }
        });
        Keyframe {
            translation_interpolation: translation,
            rotation_interpolation: turn,
            scale_interpolation: scale,
            rotation_quaternion: Some(rotation),
            ..Keyframe::linear(key[0], to)
        }
    });
    Some(keys.collect())
}

impl Serialize for BoneTrack {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if is_packed(self) {
            return Record {
                bone_id: self.bone_id.clone(),
                packed: Some(pack(&self.keyframes)),
                keyframes: None,
            }
            .serialize(serializer);
        }
        #[derive(Serialize)]
        struct Readable<'a> {
            bone_id: &'a str,
            keyframes: &'a [Keyframe],
        }
        Readable {
            bone_id: &self.bone_id,
            keyframes: &self.keyframes,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for BoneTrack {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let record = Record::deserialize(deserializer)?;
        let of = &record.bone_id;
        let keyframes = match (record.packed, record.keyframes) {
            // One of them would be dropped, and which was meant cannot be told.
            (Some(_), Some(_)) => {
                return Err(serde::de::Error::custom(format!(
                    "the track of `{of}` has both `packed` and `keyframes`: leave one of them out"
                )))
            }
            (Some(packed), None) => unpack(&packed).ok_or_else(|| {
                serde::de::Error::custom(format!("the packed keys of `{of}` are damaged"))
            })?,
            (None, keyframes) => keyframes.unwrap_or_default(),
        };
        Ok(Self {
            bone_id: record.bone_id,
            keyframes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turning(count: usize) -> BoneTrack {
        let key = |n: usize| {
            let turn = glam::Quat::from_rotation_y(n as f32 * 0.01).to_array();
            let to = Transform::from_trs([0.1, n as f32 / 3.0, 0.0], turn, [1.0; 3]);
            Keyframe {
                rotation_quaternion: Some(turn),
                ..Keyframe::linear(n as f32 / 30.0, to)
            }
        };
        BoneTrack {
            bone_id: "hips".into(),
            keyframes: (0..count).map(key).collect(),
        }
    }

    #[test]
    fn a_recording_is_small_and_comes_back_as_it_was() {
        let mut track = turning(900);
        // As an importer has them: the last key holds, and what does not change.
        for key in &mut track.keyframes {
            key.scale_interpolation = KeyInterpolation::Step;
        }
        let last = track.keyframes.last_mut().unwrap();
        last.translation_interpolation = KeyInterpolation::Step;
        last.rotation_interpolation = KeyInterpolation::Step;
        let text = serde_json::to_string(&track).unwrap();
        assert!(text.len() < 900 * 50, "{} bytes", text.len());
        let again: BoneTrack = serde_json::from_str(&text).unwrap();
        assert_eq!(again.keyframes.len(), 900);
        for (a, b) in track.keyframes.iter().zip(&again.keyframes) {
            assert_eq!(a.time, b.time);
            assert_eq!(a.rotation_quaternion, b.rotation_quaternion);
            assert_eq!(a.transform, b.transform);
            assert_eq!(a.translation_interpolation, b.translation_interpolation);
            assert_eq!(a.rotation_interpolation, b.rotation_interpolation);
            assert_eq!(a.scale_interpolation, b.scale_interpolation);
        }
        assert!(!is_packed(&turning(5)), "a few keys stay readable");
        let both = text.replacen('{', "{\"keyframes\":[],", 1);
        let why = serde_json::from_str::<BoneTrack>(&both).unwrap_err();
        assert!(why.to_string().contains("`hips` has both"), "{why}");
        let cut = text.replace("packed\":\"AA", "packed\":\"");
        assert_ne!(cut, text);
        assert!(serde_json::from_str::<BoneTrack>(&cut).is_err());
    }
}
