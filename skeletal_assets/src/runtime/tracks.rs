//! The keys of a compiled clip.
//!
//! Most clips are recorded or baked: every bone has a key at the same times and
//! moves in a straight line between them. Those bones are kept as one table,
//! a row of bones for each time, so a sample looks up one place for all of
//! them and reads two rows. A bone that steps or follows a curve keeps keys of
//! its own.

use glam::{Vec3, Vec4};

use crate::animation::{cubic_quaternion, hermite, KeyInterpolation, KeyframeTangent};

use super::pose::{slerp_short, BoneTransform};

#[derive(Clone, Debug)]
pub(super) struct Key {
    pub(super) time: f32,
    pub(super) value: BoneTransform,
    pub(super) translation: KeyInterpolation,
    pub(super) rotation: KeyInterpolation,
    pub(super) scale: KeyInterpolation,
    pub(super) in_tangent: KeyframeTangent,
    pub(super) out_tangent: KeyframeTangent,
    /// Raw polynomial components, which need not be a unit quaternion.
    pub(super) quaternion: Option<Vec4>,
}

/// Bones with a key at the same times, straight from one to the next.
#[derive(Clone, Debug)]
struct Table {
    times: Vec<f32>,
    /// The bone of each column.
    bones: Vec<u32>,
    /// A row of `bones` for each of `times`.
    rows: Vec<BoneTransform>,
}

/// Where a bone's keys are.
#[derive(Clone, Copy, Debug)]
enum Track {
    Table { table: u32, column: u32 },
    Curved(u32),
}

/// The keys of every bone of a clip.
#[derive(Clone, Debug, Default)]
pub(super) struct Tracks {
    /// By bone; `None` for one the clip does not move.
    of: Vec<Option<Track>>,
    tables: Vec<Table>,
    /// The bones with keys of their own.
    curved: Vec<(u32, Vec<Key>)>,
}

impl Tracks {
    /// `keys`: those of each bone in the order of their times; none for one
    /// the clip does not move.
    pub(super) fn new(mut keys: Vec<Vec<Key>>) -> Self {
        let mut out = Self {
            of: vec![None; keys.len()],
            ..Self::default()
        };
        let mut together: Vec<Vec<usize>> = Vec::new();
        for keys in keys.iter_mut().filter(|keys| !keys.is_empty()) {
            if keys.iter().all(|key| key.value == keys[0].value) && keys.iter().all(Key::straight) {
                // It holds still: one row says it.
                keys.truncate(1);
                keys[0].time = 0.0;
            }
        }
        for (bone, own) in keys.iter().enumerate() {
            if own.is_empty() {
                continue;
            }
            let (_, before_last) = own.split_last().expect("it has keys");
            if !before_last.iter().all(Key::straight) || !own.iter().all(|k| k.time.is_finite()) {
                out.of[bone] = Some(Track::Curved(out.curved.len() as u32));
                out.curved.push((bone as u32, own.clone()));
                continue;
            }
            let times = |other: &[usize]| {
                let other = &keys[other[0]];
                other.len() == own.len() && other.iter().zip(own).all(|(a, b)| a.time == b.time)
            };
            match together.iter_mut().find(|bones| times(bones)) {
                Some(bones) => bones.push(bone),
                None => together.push(vec![bone]),
            }
        }
        for (table, bones) in together.into_iter().enumerate() {
            for (column, bone) in bones.iter().enumerate() {
                out.of[*bone] = Some(Track::Table {
                    table: table as u32,
                    column: column as u32,
                });
            }
            let times: Vec<f32> = keys[bones[0]].iter().map(|key| key.time).collect();
            let rows = (0..times.len())
                .flat_map(|row| bones.iter().map(move |bone| (row, *bone)))
                .map(|(row, bone)| keys[bone][row].value)
                .collect();
            out.tables.push(Table {
                times,
                bones: bones.into_iter().map(|bone| bone as u32).collect(),
                rows,
            });
        }
        out
    }

    /// The local transform of `bone` at `time`; `None` for one the clip does
    /// not move.
    pub(super) fn bone(&self, bone: usize, time: f32) -> Option<BoneTransform> {
        Some(match (*self.of.get(bone)?)? {
            Track::Curved(at) => sample_keys(&self.curved[at as usize].1, time),
            Track::Table { table, column } => {
                let table = &self.tables[table as usize];
                let (a, between) = table.at(time);
                let a = &a[column as usize];
                match between {
                    Some((b, t)) => a.blend(&b[column as usize], t),
                    None => *a,
                }
            }
        })
    }

    /// Put every bone the clip moves at `time`; the others stay as they are.
    pub(super) fn sample(&self, time: f32, bones: &mut [BoneTransform]) {
        let put = |bones: &mut [BoneTransform], bone: u32, at| {
            if let Some(bone) = bones.get_mut(bone as usize) {
                *bone = at;
            }
        };
        for table in &self.tables {
            let (a, between) = table.at(time);
            match between {
                Some((b, t)) => {
                    for ((bone, a), b) in table.bones.iter().zip(a).zip(b) {
                        put(bones, *bone, a.blend(b, t));
                    }
                }
                None => {
                    for (bone, a) in table.bones.iter().zip(a) {
                        put(bones, *bone, *a);
                    }
                }
            }
        }
        for (bone, keys) in &self.curved {
            put(bones, *bone, sample_keys(keys, time));
        }
    }
}

impl Table {
    fn row(&self, row: usize) -> &[BoneTransform] {
        &self.rows[row * self.bones.len()..][..self.bones.len()]
    }

    /// The row at `time`, and the next with how far `time` is towards it when
    /// it is between two.
    fn at(&self, time: f32) -> (&[BoneTransform], Option<(&[BoneTransform], f32)>) {
        let last = self.times.len() - 1;
        if time.is_nan() || time <= self.times[0] {
            return (self.row(0), None);
        }
        if time >= self.times[last] {
            return (self.row(last), None);
        }
        // Not before the first nor past the last, so there is one on each side.
        let next = self.times.partition_point(|at| *at <= time);
        let (from, to) = (self.times[next - 1], self.times[next]);
        let between = (self.row(next), (time - from) / (to - from));
        (self.row(next - 1), Some(between))
    }
}

impl Key {
    /// Whether it goes straight to the next key.
    fn straight(&self) -> bool {
        [self.translation, self.rotation, self.scale] == [KeyInterpolation::Linear; 3]
    }
}

fn sample_keys(keys: &[Key], time: f32) -> BoneTransform {
    let first = &keys[0];
    let last = &keys[keys.len() - 1];
    if keys.len() == 1 || time.is_nan() || time <= first.time {
        return first.value;
    }
    if time >= last.time {
        return last.value;
    }
    let i = keys
        .partition_point(|k| k.time <= time)
        .saturating_sub(1)
        .min(keys.len() - 2);
    let (a, b) = (&keys[i], &keys[i + 1]);
    let span = b.time - a.time;
    if !span.is_finite() || span <= 0.0 {
        return a.value;
    }
    let t = ((time - a.time) / span).clamp(0.0, 1.0);

    let translation = match a.translation {
        KeyInterpolation::Step => a.value.translation,
        KeyInterpolation::Linear => a.value.translation.lerp(b.value.translation, t),
        KeyInterpolation::CubicSpline => Vec3::new(
            hermite(
                a.value.translation.x,
                b.value.translation.x,
                a.out_tangent.translation[0],
                b.in_tangent.translation[0],
                t,
                span,
            ),
            hermite(
                a.value.translation.y,
                b.value.translation.y,
                a.out_tangent.translation[1],
                b.in_tangent.translation[1],
                t,
                span,
            ),
            hermite(
                a.value.translation.z,
                b.value.translation.z,
                a.out_tangent.translation[2],
                b.in_tangent.translation[2],
                t,
                span,
            ),
        ),
    };
    let scale = match a.scale {
        KeyInterpolation::Step => a.value.scale,
        KeyInterpolation::Linear => a.value.scale.lerp(b.value.scale, t),
        KeyInterpolation::CubicSpline => Vec3::new(
            hermite(
                a.value.scale.x,
                b.value.scale.x,
                a.out_tangent.scale[0],
                b.in_tangent.scale[0],
                t,
                span,
            ),
            hermite(
                a.value.scale.y,
                b.value.scale.y,
                a.out_tangent.scale[1],
                b.in_tangent.scale[1],
                t,
                span,
            ),
            hermite(
                a.value.scale.z,
                b.value.scale.z,
                a.out_tangent.scale[2],
                b.in_tangent.scale[2],
                t,
                span,
            ),
        ),
    };
    let rotation = match a.rotation {
        KeyInterpolation::Step => a.value.rotation,
        KeyInterpolation::Linear => slerp_short(a.value.rotation, b.value.rotation, t),
        KeyInterpolation::CubicSpline => a
            .quaternion
            .zip(b.quaternion)
            .and_then(|(qa, qb)| {
                cubic_quaternion(
                    qa.to_array(),
                    qb.to_array(),
                    a.out_tangent.rotation,
                    b.in_tangent.rotation,
                    t,
                    span,
                )
            })
            .unwrap_or(a.value.rotation),
    };
    BoneTransform::new(translation, rotation, scale)
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Quat;

    fn key(time: f32, i: f32, how: KeyInterpolation) -> Key {
        Key {
            time,
            value: BoneTransform::new(
                Vec3::new(i, -0.5 * i, 2.0),
                Quat::from_rotation_y(0.3 * i),
                Vec3::splat(1.0 + 0.1 * i),
            ),
            translation: how,
            rotation: how,
            scale: how,
            in_tangent: Default::default(),
            out_tangent: Default::default(),
            quaternion: None,
        }
    }

    /// Six bones: two with keys at the same times, one with others, one that
    /// steps, one that holds still and one the clip does not move.
    fn clip() -> Vec<Vec<Key>> {
        use KeyInterpolation::{Linear, Step};
        let every = |step: f32, count: usize, by: f32, how| -> Vec<Key> {
            let key = |i: usize| key(0.1 + i as f32 * step, i as f32 * by, how);
            (0..count).map(key).collect()
        };
        vec![
            every(0.25, 5, 1.0, Linear),
            every(0.25, 5, -0.7, Linear),
            every(0.4, 3, 0.5, Linear),
            every(0.25, 5, 1.0, Step),
            every(0.25, 5, 0.0, Linear),
            Vec::new(),
        ]
    }

    #[test]
    fn a_bone_is_where_its_own_keys_put_it() {
        let keys = clip();
        let tracks = Tracks::new(keys.clone());
        let rest = BoneTransform::new(Vec3::ONE, Quat::IDENTITY, Vec3::ONE);
        let times = (-2..=30).map(|i| i as f32 * 0.05);
        for time in times.chain([0.1, 0.35, 1.1, f32::NAN]) {
            let mut bones = vec![rest; keys.len()];
            tracks.sample(time, &mut bones);
            for (bone, keys) in keys.iter().enumerate() {
                let own = (!keys.is_empty()).then(|| sample_keys(keys, time));
                assert_eq!(tracks.bone(bone, time), own, "bone {bone} at {time}");
                assert_eq!(bones[bone], own.unwrap_or(rest), "bone {bone} at {time}");
            }
        }
    }

    #[test]
    fn bones_with_keys_at_the_same_times_are_looked_up_once() {
        let tracks = Tracks::new(clip());
        let tables: Vec<_> = tracks
            .tables
            .iter()
            .map(|t| (&t.bones[..], t.times.len()))
            .collect();
        assert_eq!(tables, [(&[0, 1][..], 5), (&[2][..], 3), (&[4][..], 1)]);
        assert_eq!(tracks.curved.len(), 1);
        assert_eq!(tracks.curved[0].0, 3);
    }
}
