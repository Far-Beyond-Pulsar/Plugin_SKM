//! Damaged copies of every JSON asset of the crate: each is read or refused,
//! never a panic. The `.skmesh` file is tested beside its codec.

use pulsar_reflection::AssetRef;

use crate::anim_graph::AnimationGraphAsset;
use crate::animation::{AnimationClip, BoneTrack, Keyframe};
use crate::assets::{AnimSeqAsset, SkeletonAsset};
use crate::blend_space::{BlendSample, BlendSpaceAsset};
use crate::ik_retarget::IkRetargetAsset;
use crate::ik_rig::IkRigAsset;
use crate::math::Transform;
use crate::montage::{AnimationMontageAsset, MontageSegment, SlotTrack};
use crate::pose_db::{check_index, encode_index, PoseDbAsset};
use crate::retarget::RetargetProfileAsset;
use crate::skeleton::{Bone, Skeleton};

/// Gives damaged copies of `valid` to `read`.
fn damage(valid: &str, read: impl Fn(&str)) {
    let read = |bytes: &[u8]| {
        if let Ok(text) = std::str::from_utf8(bytes) {
            read(text);
        }
    };
    pulsar_fuzz::survives(&pulsar_fuzz::json(valid.as_bytes()), read);
    pulsar_fuzz::survives(&pulsar_fuzz::bytes(valid.as_bytes(), 100), read);
}

fn json_of(asset: &impl serde::Serialize) -> String {
    serde_json::to_string_pretty(asset).expect("plain data")
}

#[test]
fn a_damaged_skeleton_or_sequence_is_refused() {
    let bone = |id: &str, parent: Option<&str>| Bone {
        id: id.into(),
        name: id.into(),
        parent: parent.map(str::to_string),
        bind_transform: Transform::IDENTITY,
    };
    let skeleton = SkeletonAsset::new(Skeleton {
        bones: vec![bone("root", None), bone("arm", Some("root"))],
    });
    let text = skeleton.to_text();
    assert!(SkeletonAsset::parse(&text).is_ok());
    damage(&text, |text| {
        let _ = SkeletonAsset::parse(text);
        let _ = SkeletonAsset::peek_id(text);
    });

    // Few keys are written as they are, many as one packed string.
    for keys in [2_u16, 40] {
        let key = |n: u16| {
            let time = f32::from(n) / f32::from(keys);
            Keyframe {
                rotation_quaternion: Some([0.0, 0.0, 0.0, 1.0]),
                ..Keyframe::linear(time, Transform::IDENTITY)
            }
        };
        let clip = AnimationClip {
            name: "Run".into(),
            duration: 1.0,
            fps: 30.0,
            tracks: vec![BoneTrack {
                bone_id: "arm".into(),
                keyframes: (0..keys).map(key).collect(),
            }],
        };
        let text = AnimSeqAsset::new(Some(skeleton.id.clone()), clip).to_text();
        assert!(AnimSeqAsset::parse(&text).is_ok());
        damage(&text, |text| {
            let _ = AnimSeqAsset::parse(text);
            let _ = AnimSeqAsset::peek_id(text);
        });
    }
}

#[test]
fn a_damaged_blend_space_montage_or_graph_is_refused() {
    let mut blend = BlendSpaceAsset::default();
    blend.samples.push(BlendSample::new(None, 0.0, None));
    damage(&json_of(&blend), |text| {
        let _ = BlendSpaceAsset::parse(text);
    });

    let mut montage = AnimationMontageAsset::default();
    let mut track = SlotTrack::new("DefaultSlot", "DefaultGroup");
    track.segments.push(MontageSegment::new(None, 0.0));
    montage.tracks.push(track);
    damage(&json_of(&montage), |text| {
        let _ = AnimationMontageAsset::parse(text);
    });

    damage(&json_of(&AnimationGraphAsset::default()), |text| {
        let _ = AnimationGraphAsset::parse(text);
    });
}

#[test]
fn a_damaged_rig_retargeter_or_pose_database_is_refused() {
    let rig = IkRigAsset::new("Rig", AssetRef::new());
    damage(&json_of(&rig), |text| {
        let _ = IkRigAsset::parse(text);
    });
    let retarget = RetargetProfileAsset::new("Profile", AssetRef::new(), AssetRef::new());
    damage(&json_of(&retarget), |text| {
        let _ = RetargetProfileAsset::parse(text);
    });
    let ik_retarget = IkRetargetAsset::new("Retargeter", AssetRef::new(), AssetRef::new());
    damage(&json_of(&ik_retarget), |text| {
        let _ = IkRetargetAsset::parse(text);
    });
    let database = PoseDbAsset::new("Poses", AssetRef::new());
    damage(&json_of(&database), |text| {
        let _ = PoseDbAsset::parse(text);
    });
}

#[test]
fn a_damaged_pose_index_is_rebuilt() {
    let key = PoseDbAsset::new("Poses", AssetRef::new()).index_key(&[]);
    let valid = encode_index(&key, &[7; 64]);
    pulsar_fuzz::survives(&pulsar_fuzz::bytes(&valid, 200), |bytes| {
        let _ = check_index(bytes, &key);
    });
}
