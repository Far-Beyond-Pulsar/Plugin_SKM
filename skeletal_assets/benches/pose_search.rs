//! Run with `cargo bench -p skeletal_assets --bench pose_search`.
//! What one Pose Search query costs in databases of growing length, beside
//! measuring every pose. The motion is generated: gaits of drifting speed,
//! turn and style, 30 poses a second, in the features of a usual database
//! (feet, pelvis, and the path at three moments). Recorded motion is more
//! varied, and its searches take a few times longer.
use skeletal_assets::animation::AnimationClip;
use skeletal_assets::assets::AnimSeqAsset;
use skeletal_assets::math::Transform;
use skeletal_assets::pose_db::SearchSettings;
use skeletal_assets::runtime::clip::CompiledClip;
use skeletal_assets::runtime::pose::RuntimeSkeleton;
use skeletal_assets::runtime::posesearch::{ChannelSpan, IndexEntry, PoseIndex, SearchClip};
use skeletal_assets::skeleton::{Bone, Skeleton};
use std::hint::black_box;
use std::sync::Arc;
use std::time::Instant;

const CHANNELS: [usize; 7] = [3, 3, 3, 3, 3, 27, 1];
/// Poses in one clip: half a minute.
const CLIP: usize = 900;

fn random(seed: &mut u64) -> f32 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    (*seed >> 40) as f32 / (1u64 << 24) as f32
}

fn motion(poses: usize) -> Vec<f32> {
    let mut seed = 88172645463325252u64;
    let shape: Vec<[f32; 6]> = (0..15)
        .map(|_| std::array::from_fn(|_| random(&mut seed) * 2.0 - 1.0))
        .collect();
    let mut now = [1.4f32, 0.0, 0.0, 0.0]; // speed, turn, two of style
    let mut want = now;
    let mut phase = 0.0f32;
    let mut out = Vec::with_capacity(poses * 43);
    for i in 0..poses {
        if i % 45 == 0 {
            want = [
                random(&mut seed) * 5.5,
                (random(&mut seed) - 0.5) * 4.0,
                random(&mut seed) * 2.0 - 1.0,
                random(&mut seed) * 2.0 - 1.0,
            ];
        }
        for (n, w) in now.iter_mut().zip(want) {
            *n += (w - *n) * 0.08;
        }
        let [speed, turn, a, b] = now;
        phase += (0.9 + speed * 0.28) / 30.0 * std::f32::consts::TAU;
        for s in &shape {
            let gait = s[0] * phase.sin() + s[1] * phase.cos() + 0.3 * s[2] * (2.0 * phase).sin();
            let style = 0.35 * (s[3] * a + s[5] * b) + 0.15 * s[4] * turn;
            out.push(gait * speed.sqrt() * 0.5 + style + 0.02 * random(&mut seed));
        }
        for at in [-0.2f32, 0.2, 0.5] {
            let yaw = turn * at;
            let ahead = [(yaw * 0.5).sin(), 0.0, (yaw * 0.5).cos()].map(|v| v * speed * at);
            let facing = [yaw.sin(), 0.0, yaw.cos()];
            out.extend(ahead.iter().chain(&facing));
            out.extend(facing.map(|v| v * speed));
        }
        out.push((phase / std::f32::consts::TAU).fract());
    }
    out
}

fn main() {
    let skeleton = Skeleton {
        bones: vec![Bone {
            id: "root".into(),
            name: "root".into(),
            parent: None,
            bind_transform: Transform::IDENTITY,
        }],
    };
    let skel = RuntimeSkeleton::new("s", &skeleton).unwrap();
    let still = AnimSeqAsset::new(None, AnimationClip::bind_pose());
    let clip = Arc::new(CompiledClip::compile(&still, &skel));
    for minutes in [1, 10, 60] {
        let poses = minutes * 60 * 30;
        let mut start = 0;
        let spans = CHANNELS.map(|len| {
            start += len;
            ChannelSpan {
                name: String::new(),
                start: start - len,
                len,
                weight: 1.0,
                standardize: true,
            }
        });
        let entries = (0..poses)
            .map(|i| IndexEntry {
                clip: (i / CLIP) as u32,
                time: (i % CLIP) as f32 / 30.0,
            })
            .collect();
        let clips: Vec<SearchClip> = (0..poses.div_ceil(CLIP))
            .map(|i| SearchClip {
                source_id: i.to_string(),
                clip: clip.clone(),
                mirrored: false,
                looping: false,
                exclusions: vec![],
                cost_bias: 0.0,
            })
            .collect();
        let started = Instant::now();
        let index = PoseIndex::from_features(spans.to_vec(), entries, motion(poses));
        let built = started.elapsed();
        // The pose being played, asked to take the path of another moment.
        let mut seed = 1234567u64;
        let asks: Vec<(usize, Vec<f32>)> = (0..400)
            .map(|_| {
                let mut any = || (random(&mut seed) * (poses - 1) as f32) as usize;
                let (at, other) = (any(), any());
                let row = |i: usize| &index.features[i * index.dims..(i + 1) * index.dims];
                let mut query = row(at).to_vec();
                query[24..42].copy_from_slice(&row(other)[24..42]);
                (at, query)
            })
            .collect();
        let settings = SearchSettings::default();
        let started = Instant::now();
        for (at, query) in &asks {
            let e = index.entries[*at];
            black_box(index.search(&clips, query, Some((e.clip, e.time)), 0.0, &settings));
        }
        let search = started.elapsed() / asks.len() as u32;
        let mut costs = Vec::new();
        let started = Instant::now();
        for (_, query) in asks.iter().take(40) {
            index.costs(&clips, query, &mut costs);
            black_box(&costs);
        }
        let all = started.elapsed() / 40;
        println!("{minutes:>3} min, {poses:>6} poses: search {search:>9.1?}, every pose {all:>9.1?}, index built in {built:.0?}");
    }
}
