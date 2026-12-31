//! How the files are laid out, for a reader that has never seen one. Choices and
//! defaults are asked from the types the files are read with.
//!
//! The examples refer to each other: with all of them in a project, each passes
//! its own check.

use pulsar_reflection::{
    AnimationGraphAssetKind, AnimationMontageAssetKind, AnimationSequenceAssetKind, AssetKind,
    BlendSpaceAssetKind, IkRetargeterAssetKind, IkRigAssetKind, RetargetProfileAssetKind,
    SkeletalMeshAssetKind, SkeletonAssetKind,
};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};

use crate::animation::KeyInterpolation;
use crate::assets::{ANIMSEQ_FORMAT_VERSION, FORMAT_VERSION};
use crate::blend_space::{
    BlendAxis, BlendSample, EdgePolicy, SampleLoop, SyncMode, BLEND_SPACE_VERSION,
};
use crate::codec::to_stable_pretty;
use crate::curves::CurveInterpolation;
use crate::dependencies::extension_of;
use crate::ik_retarget::{ChainRetarget, RootRetarget, IK_RETARGET_VERSION};
use crate::ik_rig::{IkGoal, IkSolver, PoleSpace, SolverKind, IK_RIG_VERSION};
use crate::montage::{
    AnimationMontageAsset, BlendCurve, InterruptPolicy, MontageRootMotion, MontageSegment,
    MONTAGE_VERSION,
};
use crate::notifies::{NotifyTarget, NotifyValue, RESERVED_NOTIFY_FIELDS};
use crate::notify_schema::NotifyFieldType;
use crate::retarget::{
    BoneMapping, ChainMapping, RootPolicy, RootScale, RotationMode, TranslationMode,
    RETARGET_VERSION,
};
use crate::root_motion::RootMotionSettings;

const SKELETON: &str = "3d1f0a52-7c64-4e0b-9a58-1b6f2c9d7e20";
const OTHER_SKELETON: &str = "3d1f0a52-7c64-4e0b-9a58-1b6f2c9d7e21";
const SEQUENCE: &str = "3d1f0a52-7c64-4e0b-9a58-1b6f2c9d7e22";
const BLEND_SPACE: &str = "3d1f0a52-7c64-4e0b-9a58-1b6f2c9d7e23";
const MONTAGE: &str = "3d1f0a52-7c64-4e0b-9a58-1b6f2c9d7e24";
const RIG: &str = "3d1f0a52-7c64-4e0b-9a58-1b6f2c9d7e25";
const OTHER_RIG: &str = "3d1f0a52-7c64-4e0b-9a58-1b6f2c9d7e26";
const IK_RETARGETER: &str = "3d1f0a52-7c64-4e0b-9a58-1b6f2c9d7e27";
const PROFILE: &str = "3d1f0a52-7c64-4e0b-9a58-1b6f2c9d7e28";

const ID: &str = "UUID. Leave it out when you replace a file, to keep the one it has: other files name it by that. No two files have the same";

/// The layout of a file of `kind`, as the text of a JSON object.
pub fn describe(kind: &str) -> String {
    let mut told = match kind {
        k if k == AnimationGraphAssetKind::KIND => return crate::anim_graph::authoring::describe(),
        k if k == SkeletonAssetKind::KIND => skeleton(),
        k if k == AnimationSequenceAssetKind::KIND => sequence(),
        k if k == BlendSpaceAssetKind::KIND => blend_space(),
        k if k == AnimationMontageAssetKind::KIND => montage(),
        k if k == IkRigAssetKind::KIND => ik_rig(),
        k if k == IkRetargeterAssetKind::KIND => ik_retargeter(),
        k if k == RetargetProfileAssetKind::KIND => retarget_profile(),
        _ => json!({}),
    };
    told["unknown_fields"] = if kind == SkeletonAssetKind::KIND {
        json!("A field this build does not know is refused, as it would be lost")
    } else {
        json!("A field this build does not know is kept at the top of the file, such as a `description` for people; in most other places it is refused, as it would be lost")
    };
    told.to_string()
}

// ---- asking the types ------------------------------------------------------

/// The names a `T` can have, as its reader gives them when it is shown another.
fn names<T: DeserializeOwned>(wrong: Value) -> String {
    let error = serde_json::from_value::<T>(wrong).err();
    let error = error.map(|error| error.to_string()).unwrap_or_default();
    // unknown variant `?`, expected one of `a`, `b`
    let quoted = error.split('`').skip(1).step_by(2).skip(1);
    quoted.collect::<Vec<_>>().join(", ")
}

fn choices<T: DeserializeOwned>() -> String {
    format!("one of {}", names::<T>(json!("?")))
}

fn choices_or_default<T: DeserializeOwned + Serialize + Default>() -> String {
    let default = serde_json::to_value(T::default()).unwrap_or_default();
    let default = default.as_str().unwrap_or_default();
    format!("{}; {default} by default", choices::<T>())
}

/// What a `T` that is written as `given` has in the fields left out.
fn defaults<T: DeserializeOwned + Serialize>(given: Value) -> Value {
    let text = serde_json::from_value::<T>(given.clone())
        .ok()
        .and_then(|made| to_stable_pretty(&made).ok());
    let made = text.and_then(|text| serde_json::from_str::<Value>(&text).ok());
    let mut made = made.unwrap_or_default();
    if let (Some(made), Some(given)) = (made.as_object_mut(), given.as_object()) {
        made.retain(|name, _| !given.contains_key(name));
    }
    made
}

fn file_of(kind: &str) -> String {
    let extension = extension_of(kind).unwrap_or_default();
    format!("id (UUID) of a .{extension} file")
}

/// What an example refers to.
fn needs(files: &[(&str, &str)]) -> Value {
    let needs = files.iter().map(|(id, kind)| {
        let extension = extension_of(kind).unwrap_or_default();
        let what = format!("the example of .{extension} with this id. Name a file of the project here instead (asset ids are in the files)");
        (id.to_string(), json!(what))
    });
    Value::Object(needs.collect())
}

// ---- parts that several files have -----------------------------------------

fn transform() -> Value {
    json!({
        "translation": "{x, y, z}, in the units of the skeleton (metres in the examples, y up)",
        "rotation": "{x, y, z}: angles in degrees, in the order x, y, z",
        "scale": "{x, y, z}; 1 is the size it has",
    })
}

fn bone_mask() -> Value {
    json!({
        "profile": "optional: name of a mask of the skeleton, used instead of the other fields. A mask that is itself on the skeleton cannot have it",
        "branches": [{
            "bone": "id of a bone: it and the bones below it get the weight. A later branch wins over an earlier one",
            "depth": "optional whole number: how many levels below; without it, all",
            "weight": "number 0 to 1",
        }],
        "default_weight": "number 0 to 1, for all other bones; 0 by default",
    })
}

/// `end`: what a time may be at most.
fn notifies(end: &str) -> Value {
    let target = names::<NotifyTarget>(json!({ "kind": "?" }));
    let payload = json!({
        "target": format!(
            "optional: {{\"kind\": one of {target}}}, who the event is sent to. For `class_variable`, `variable` is the name of the variable of the class that holds the object. Without it, the character itself"
        ),
        "schema": "optional: id of one of `notify_schemas`, which `fields` must follow",
        "fields": [{
            "name": "letters, digits and _, not starting with a digit; unique in the event",
            "type": format!("one of {}", names::<NotifyValue>(json!({ "type": "?" }))),
            "value": "a value of that type",
        }],
    });
    json!({
        "notifies": [{
            "id": "text, unique among the notifies and notify states",
            "name": "text: the event a script or Blueprint listens for",
            "time": format!("seconds, 0 to {end}"),
            "target, schema, fields": "see `event_payload`",
        }],
        "notify_states": [{
            "id": "text, unique among the notifies and notify states",
            "name": "text: the event, which is told of its begin, its ticks and its end",
            "start, end": format!("seconds: 0 <= start < end <= {end}"),
            "tick_interval": "optional: seconds between ticks, more than 0; without it, every frame",
            "disabled": "optional true: it is kept and does nothing",
            "target, schema, fields": "see `event_payload`",
        }],
        "notify_schemas": [{
            "id": "text, unique among the schemas",
            "name": "text",
            "fields": [{
                "name": "as in `event_payload`",
                "type": choices::<NotifyFieldType>(),
                "default": "optional: {\"type\": .., \"value\": ..} of the same type",
                "required": "optional true: every event with this schema must set it, unless it has a default",
            }],
        }],
        "event_payload": payload,
        "reserved_field_names": RESERVED_NOTIFY_FIELDS.join(", "),
    })
}

fn retarget_pose() -> Value {
    json!({
        "what": "optional: turns that bring the two characters into the same pose before they are compared",
        "bone_rotations": [{
            "bone": "id of a bone, once",
            "rotation": "[x, y, z, w]: a quaternion of length 1, on top of the bind pose",
        }],
        "root_translation": "[x, y, z]; 0 by default",
    })
}

fn retarget_modes() -> Value {
    json!({
        "rotation": {
            "interpolated": "spread along the chain by the lengths of the bones",
            "one_to_one": "each bone takes the turn of its source bone",
            "one_to_one_reversed": "the same with the chain in reverse, for mirrored limbs",
            "none": "the bones stay as they are",
        },
        "translation": {
            "none": "the bones keep their own lengths, which is right for most",
            "globally_scaled": "scaled by the sizes of the skeletons, as for the hips",
            "absolute": "as in the source",
        },
    })
}

// ---- the files -------------------------------------------------------------

/// A transform `x` and `y` away that is turned about z.
fn place(x: f64, y: f64, degrees: f64) -> Value {
    json!({
        "translation": { "x": x, "y": y, "z": 0.0 },
        "rotation": { "x": 0.0, "y": 0.0, "z": degrees },
        "scale": { "x": 1.0, "y": 1.0, "z": 1.0 },
    })
}

fn skeleton() -> Value {
    let bone = |id: &str, parent: Option<&str>, at: Value| json!({ "id": id, "name": id, "parent": parent, "bind_transform": at });
    json!({
        "file": {
            "version": FORMAT_VERSION,
            "id": ID,
            "bones": [{
                "id": "text, unique in the skeleton. Clips, meshes, masks and rigs name the bone by it: keep it",
                "name": "text a person sees",
                "parent": "id of the bone it hangs on; null for a root",
                "bind_transform": "its place in the rest pose, from its parent (see `transform`)",
            }],
            "sockets": [{
                "id": "text, unique among the sockets",
                "name": "text, unique among the sockets: what things are attached by",
                "bone_id": "id of a bone",
                "local_transform": "place from that bone (see `transform`)",
            }],
            "masks": [{
                "name": "text, unique among the masks: what graphs and montages name it by",
                "spec": "a bone mask (see `bone_mask`)",
            }],
            "preview_mesh": format!(
                "optional: {}, which the editor shows",
                file_of(SkeletalMeshAssetKind::KIND)
            ),
        },
        "transform": transform(),
        "bone_mask": bone_mask(),
        "warning": "Skeletons are made by importing a character. A bone that is removed or gets another id is lost to every clip, mesh and rig that names it",
        "example": {
            "version": FORMAT_VERSION,
            "id": SKELETON,
            "bones": [
                bone("root", None, place(0.0, 0.0, 0.0)),
                bone("upper_arm", Some("root"), place(0.0, 1.4, 0.0)),
                bone("lower_arm", Some("upper_arm"), place(0.3, 0.0, 0.0)),
                bone("hand", Some("lower_arm"), place(0.25, 0.0, 0.0)),
            ],
            "sockets": [{
                "id": "grip",
                "name": "Grip",
                "bone_id": "hand",
                "local_transform": place(0.05, 0.0, 0.0),
            }],
            "masks": [{
                "name": "Arm",
                "spec": { "branches": [{ "bone": "upper_arm", "weight": 1.0 }] },
            }],
        },
    })
}

fn sequence() -> Value {
    let key =
        |time: f64, degrees: f64| json!({ "time": time, "transform": place(0.0, 1.4, degrees) });
    let mut file = json!({
        "version": format!("1 to {ANIMSEQ_FORMAT_VERSION}; 1 for a new file. It is raised by itself for what needs it"),
        "id": ID,
        "skeleton": format!("{}: whose bones it moves; or null", file_of(SkeletonAssetKind::KIND)),
        "preview_mesh": format!("optional: {}, which the editor shows", file_of(SkeletalMeshAssetKind::KIND)),
        "name": "text",
        "duration": "seconds, 0 or more",
        "fps": "frames per second of the timeline, such as 30; keys can be between frames",
        "tracks": [{
            "bone_id": "id of a bone of the skeleton, once. Bones without a track keep their pose",
            "keyframes": "keys (see `keyframe`), in order of time",
            "packed": "instead of `keyframes`: the keys of a recording as one text. Leave it as it is, or replace the whole track by one with `keyframes`. Many keys with quaternions are written like this by themselves",
        }],
        "curves": [{
            "id": "text, unique among the curves",
            "name": "text, unique among the curves: what graphs and scripts read it by",
            "data": "{\"kind\": \"Float\", \"keys\": [..]} or {\"kind\": \"Vector\", \"keys\": [..]}, see `curve_key`",
        }],
        "root_motion": {
            "enabled": "true: the motion of the root moves the character through the world instead of the pose",
            "source_bone": "id of the bone it is taken from; null is the first root",
            "translation": "[x, y, z]: true or false for each way it may move",
            "rotation": "true or false: whether it turns the character",
        },
    });
    let events = notifies("the duration");
    for list in ["notifies", "notify_states", "notify_schemas"] {
        file[list] = events[list].clone();
    }
    json!({
        "file": file,
        "keyframe": {
            "time": "seconds",
            "transform": "the whole place of the bone from its parent, not a change: a bone that only turns still has the translation of its bind pose (see `transform`)",
            "rotation_quaternion": "optional [x, y, z, w]. Where it is set, it is what plays and the angles in `transform` are not: change both, or leave it out of every key of the track",
            "translation_interpolation, rotation_interpolation, scale_interpolation": format!(
                "{}: the way to the next key",
                choices_or_default::<KeyInterpolation>()
            ),
            "in_tangent, out_tangent": "for CubicSpline: {\"translation\": [x, y, z], \"rotation\": [x, y, z, w], \"scale\": [x, y, z]}, per second",
        },
        "curve_key": {
            "id": "text, unique in the curve",
            "time": "seconds, 0 to the duration, no two the same",
            "value": "a number, or {x, y, z} for a Vector",
            "interpolation": choices_or_default::<CurveInterpolation>(),
        },
        "transform": transform(),
        "event_payload": events["event_payload"],
        "reserved_field_names": events["reserved_field_names"],
        "defaults": {
            "root_motion": defaults::<RootMotionSettings>(json!({})),
        },
        "size": "A recording has hundreds of keys for each bone. Read and write the part you need by its place, such as /tracks/3 or /notifies",
        "example": {
            "version": FORMAT_VERSION,
            "id": SEQUENCE,
            "skeleton": SKELETON,
            "name": "Raise Arm",
            "duration": 1.0,
            "fps": 30.0,
            "tracks": [{
                "bone_id": "upper_arm",
                "keyframes": [key(0.0, 0.0), key(0.5, 80.0), key(1.0, 0.0)],
            }],
            "notifies": [{ "id": "raised", "name": "Raised", "time": 0.5 }],
        },
        "example_needs": needs(&[(SKELETON, SkeletonAssetKind::KIND)]),
    })
}

fn blend_space() -> Value {
    let axis = json!({
        "name": "text; the two axes have different names",
        "min, max": "numbers, min < max: what the axis spans, such as 0 to 600 for a speed in cm/s",
        "grid_divisions": "whole number, 1 or more: the grid the editor shows and snaps to",
        "edge": format!("{}: what an input outside the axis does; wrap is for angles", choices_or_default::<EdgePolicy>()),
        "smoothing_time": "seconds in which the input follows a change, 0 or more",
    });
    json!({
        "file": {
            "version": BLEND_SPACE_VERSION,
            "id": ID,
            "name": "text",
            "skeleton": format!("{}; every sample's clip is made for the same one", file_of(SkeletonAssetKind::KIND)),
            "x_axis": axis,
            "y_axis": "optional: a second axis, laid out as `x_axis`. With it, every sample has a `y`; without it, none has",
            "samples": [{
                "id": "text, unique among the samples",
                "sequence": format!("{}: the clip", file_of(AnimationSequenceAssetKind::KIND)),
                "x, y": "where the clip plays alone, inside the axes; no two samples at one place",
                "play_rate": "number more than 0",
                "looping": choices_or_default::<SampleLoop>(),
                "phase_offset": "number from 0 up to but not 1: where in the clip it starts",
                "sync_group": "optional text: with sync mode `markers`, clips of one group keep in step",
            }],
            "sync": {
                "mode": format!("{}: `phase` keeps the clips at the same part of their cycle, which walking and running need", choices_or_default::<SyncMode>()),
                "leader": "optional: id of the sample whose speed the others follow; without it, the one with the most weight",
            },
        },
        "samples_needed": "At least 2 for one axis; at least 3, not on one line, for two axes",
        "defaults": {
            "axis": defaults::<BlendAxis>(json!({ "name": "", "min": 0.0, "max": 1.0 })),
            "sample": defaults::<BlendSample>(json!({ "id": "", "x": 0.0 })),
        },
        "example": {
            "version": BLEND_SPACE_VERSION,
            "id": BLEND_SPACE,
            "name": "By Speed",
            "skeleton": SKELETON,
            "x_axis": { "name": "Speed", "min": 0.0, "max": 600.0, "smoothing_time": 0.1 },
            "samples": [
                { "id": "slow", "sequence": SEQUENCE, "x": 0.0, "play_rate": 0.5 },
                { "id": "fast", "sequence": SEQUENCE, "x": 600.0, "play_rate": 1.5 },
            ],
            "sync": { "mode": "phase" },
        },
        "example_needs": needs(&[
            (SKELETON, SkeletonAssetKind::KIND),
            (SEQUENCE, AnimationSequenceAssetKind::KIND),
        ]),
    })
}

fn montage() -> Value {
    let blend = format!(
        "{{\"duration\": seconds, 0 or more, \"curve\": {}}}",
        choices_or_default::<BlendCurve>()
    );
    let mut file = json!({
        "version": MONTAGE_VERSION,
        "id": ID,
        "name": "text",
        "skeleton": format!("{}; every clip is made for the same one", file_of(SkeletonAssetKind::KIND)),
        "tracks": [{
            "id": "text, unique among the tracks",
            "slot": "name of a slot: letters, digits, _ and spaces. The Slot node with this name in the character's animation graph plays the track; without such a node nothing is seen",
            "group": "name of the group the slot is in. No two tracks have the same slot and group",
            "mask": "optional: a bone mask (see `bone_mask`), for a part of the body",
            "segments": [{
                "id": "text, unique in the montage",
                "sequence": format!("{}: the clip", file_of(AnimationSequenceAssetKind::KIND)),
                "start": "seconds on the montage's timeline. Segments of one track do not overlap",
                "clip_start, clip_end": "seconds in the clip: the part that plays. Without `clip_end`, to the end of the clip",
                "play_rate": "number more than 0",
                "loop_count": "whole number, 1 or more: how often the part plays",
                "restart_states_on_loop": "optional true: notify states begin again with each time",
            }],
        }],
        "sections": [{
            "id": "text, unique among the sections",
            "name": "text, unique among the sections: what scripts jump to",
            "start": "seconds; it goes on to the start of the next one. The first starts at 0",
            "next": "optional: id of the section that plays after this one; its own id repeats it. Without it the montage ends",
        }],
        "blend_in, blend_out": blend,
        "blend_out_time": "optional: seconds before the end at which it starts to blend out",
        "group": "name of the group whose montages `interrupt` is about",
        "interrupt": format!("{}: what happens when one of the group plays already", choices_or_default::<InterruptPolicy>()),
        "priority": "whole number; more is more important",
        "root_motion": format!("{}: where the motion through the world comes from", choices_or_default::<MontageRootMotion>()),
    });
    let events = notifies("the length of the montage");
    for list in ["notifies", "notify_states", "notify_schemas"] {
        file[list] = events[list].clone();
    }
    json!({
        "file": file,
        "bone_mask": bone_mask(),
        "event_payload": events["event_payload"],
        "reserved_field_names": events["reserved_field_names"],
        "defaults": {
            "file": defaults::<AnimationMontageAsset>(json!({ "version": MONTAGE_VERSION, "id": MONTAGE, "name": "" })),
            "segment": defaults::<MontageSegment>(json!({ "id": "", "start": 0.0 })),
        },
        "example": {
            "version": MONTAGE_VERSION,
            "id": MONTAGE,
            "name": "Raise Arm Twice",
            "skeleton": SKELETON,
            "tracks": [{
                "id": "arm",
                "slot": "UpperBody",
                "group": crate::montage::DEFAULT_SLOT_GROUP,
                "mask": { "profile": "Arm" },
                "segments": [
                    { "id": "twice", "sequence": SEQUENCE, "start": 0.0, "loop_count": 2 },
                ],
            }],
            "sections": [
                { "id": "first", "name": "First", "start": 0.0, "next": "second" },
                { "id": "second", "name": "Second", "start": 1.0 },
            ],
            "blend_in": { "duration": 0.1, "curve": "ease_out" },
            "blend_out": { "duration": 0.2 },
        },
        "example_needs": needs(&[
            (SKELETON, SkeletonAssetKind::KIND),
            (SEQUENCE, AnimationSequenceAssetKind::KIND),
        ]),
    })
}

fn ik_rig() -> Value {
    let solver = |of: &str| json!({ "id": "", "name": "", "type": of, "chain": "", "goal": "" });
    let solvers = names::<SolverKind>(json!({ "type": "?" }));
    let solver_defaults = solvers.split(", ").map(|of| {
        let defaults = defaults::<IkSolver>(solver(of));
        (of.to_string(), defaults)
    });
    let solver_defaults = Value::Object(solver_defaults.collect());
    json!({
        "file": {
            "version": IK_RIG_VERSION,
            "id": ID,
            "name": "text",
            "skeleton": file_of(SkeletonAssetKind::KIND),
            "retarget_root": "optional: id of the bone the whole character is moved by, such as the hips",
            "chains": [{
                "id": "text, unique among the chains",
                "name": "letters, digits and _, not starting with a digit, unique: retargeters pair the chains of two rigs by it",
                "start_bone, end_bone": "ids of bones; the end is the start or below it",
                "goal": "optional: id of the goal that moves its end",
            }],
            "goals": [{
                "id": "text, unique among the goals",
                "name": "as the name of a chain, unique among the goals: the graph has a pin for it",
                "bone": "id of the bone it is for, usually the end of a chain",
                "position_alpha, rotation_alpha": "numbers 0 to 1: how much it counts",
                "default_offset": "[x, y, z] from its bone while nothing moves it",
            }],
            "solvers": [{
                "id": "text, unique among the solvers",
                "name": "text",
                "enabled": "true or false",
                "type": format!("one of {solvers}"),
                "chain, goal": "ids of one of `chains` and one of `goals`",
                "take_goal_rotation": "true or false: whether the last bone turns with the goal",
            }],
            "joint_limits": [{
                "bone": "id of a bone, once",
                "min_degrees, max_degrees": "[x, y, z]: how far it may turn about each of its axes",
            }],
        },
        "solvers_say": "They run in the order of the list; one that is later wins",
        "solver_types": {
            "two_bone": {
                "what": "an arm or a leg: its chain has exactly 3 bones",
                "pole": format!(
                    "optional: where the elbow or knee points. {{\"bone\": optional id of a bone, \"offset\": [x, y, z], \"space\": {}}}",
                    choices_or_default::<PoleSpace>()
                ),
                "allow_stretch": "true or false: whether it gets longer to reach the goal",
                "max_stretch": "number, 1 or more: how much longer",
            },
            "fabrik": {
                "what": "a chain of 2 or more bones, such as a spine or a tail",
                "precision": "number more than 0: how near is near enough",
                "max_iterations": "whole number 1 to 256",
                "respect_joint_limits": "true or false",
            },
        },
        "defaults": {
            "goal": defaults::<IkGoal>(json!({ "id": "", "name": "", "bone": "" })),
            "solver": solver_defaults,
        },
        "example": {
            "version": IK_RIG_VERSION,
            "id": RIG,
            "name": "One Arm",
            "skeleton": SKELETON,
            "retarget_root": "root",
            "chains": [{
                "id": "arm", "name": "Arm", "start_bone": "upper_arm", "end_bone": "hand", "goal": "hand_goal",
            }],
            "goals": [{ "id": "hand_goal", "name": "Hand", "bone": "hand" }],
            "solvers": [{
                "id": "arm_solver", "name": "Arm", "type": "two_bone", "chain": "arm", "goal": "hand_goal",
                "pole": { "offset": [0.0, 0.0, -1.0], "space": "component" },
            }],
            "joint_limits": [{
                "bone": "lower_arm", "min_degrees": [0.0, 0.0, 0.0], "max_degrees": [0.0, 0.0, 140.0],
            }],
        },
        "example_needs": needs(&[(SKELETON, SkeletonAssetKind::KIND)]),
    })
}

fn ik_retargeter() -> Value {
    json!({
        "file": {
            "version": IK_RETARGET_VERSION,
            "id": ID,
            "name": "text",
            "source_rig": format!("{}: of the character the clips were made for", file_of(IkRigAssetKind::KIND)),
            "target_rig": format!("{}: of the character that is to play them; not the source rig", file_of(IkRigAssetKind::KIND)),
            "chains": [{
                "id": "text, unique among the chains",
                "target_chain": "name of a chain of the target rig, once",
                "source_chain": "optional: name of the chain of the source rig it follows; without it the chain is not moved",
                "fk": {
                    "enabled": "true or false",
                    "rotation": format!("{} (see `modes`)", choices_or_default::<RotationMode>()),
                    "translation": format!("{} (see `modes`)", choices_or_default::<TranslationMode>()),
                    "rotation_alpha, translation_alpha": "numbers 0 to 1: how much of it is taken",
                },
                "ik": {
                    "enabled": "true: the goal of the target chain follows the end of the source chain, so that a foot stays on the ground. The target chain needs a goal in its rig",
                    "blend_to_source": "number 0 to 1: how far the goal follows",
                    "static_offset": "[x, y, z] added to the goal",
                    "scale_vertical": "number more than 0: scales its height above the root",
                    "extension": "number more than 0: scales the reach",
                },
            }],
            "source_pose, target_pose": "see `pose`",
            "root": {
                "rotation_alpha, translation_alpha": "numbers 0 to 1",
                "scale_horizontal, scale_vertical": "numbers more than 0, such as the size of the target by that of the source",
                "offset": "[x, y, z]",
            },
        },
        "modes": retarget_modes(),
        "pose": retarget_pose(),
        "defaults": {
            "chain": defaults::<ChainRetarget>(json!({ "id": "", "target_chain": "" })),
            "root": defaults::<RootRetarget>(json!({})),
        },
        "example": {
            "version": IK_RETARGET_VERSION,
            "id": IK_RETARGETER,
            "name": "Arm to Arm",
            "source_rig": RIG,
            "target_rig": OTHER_RIG,
            "chains": [{
                "id": "arm", "target_chain": "Arm", "source_chain": "Arm", "ik": { "enabled": true },
            }],
            "root": { "scale_horizontal": 0.8, "scale_vertical": 0.8 },
        },
        "example_needs": needs(&[
            (RIG, IkRigAssetKind::KIND),
            (OTHER_RIG, IkRigAssetKind::KIND),
        ]),
    })
}

fn retarget_profile() -> Value {
    let bones = ["root", "upper_arm", "lower_arm", "hand"];
    let bone_map =
        bones.map(|bone| json!({ "id": bone, "source_bone": bone, "target_bone": bone }));
    json!({
        "file": {
            "version": RETARGET_VERSION,
            "id": ID,
            "name": "text",
            "source_skeleton": format!("{}: the one the clips were made for", file_of(SkeletonAssetKind::KIND)),
            "target_skeleton": format!("{}: the one that is to play them", file_of(SkeletonAssetKind::KIND)),
            "source_rig, target_rig": format!("both or neither: {}, of the source and of the target skeleton. With them the profile maps chains, without them bones", file_of(IkRigAssetKind::KIND)),
            "bone_map": [{
                "id": "text, unique among the mappings",
                "source_bone": "id of a bone of the source skeleton",
                "target_bone": "id of a bone of the target skeleton, once. A bone that is not mapped keeps its pose",
                "rotation": format!("{} (see `modes`)", choices_or_default::<RotationMode>()),
                "translation": format!("{} (see `modes`)", choices_or_default::<TranslationMode>()),
            }],
            "chain_map": [{
                "id": "text, unique among the mappings",
                "source_chain": "name of a chain of the source rig",
                "target_chain": "name of a chain of the target rig, once",
                "rotation, translation": "as in `bone_map`",
                "rotation_alpha, translation_alpha": "numbers 0 to 1: how much of it is taken",
            }],
            "source_pose, target_pose": "see `pose`",
            "root": {
                "source_root, target_root": "ids of the bones that carry the character, such as the hips. Without them its motion and height are not carried over",
                "scale": format!(
                    "{{\"mode\": one of {}}}: `auto` compares the heights of the two roots; `fixed` also has `factor`, a number more than 0",
                    names::<RootScale>(json!({ "mode": "?" }))
                ),
                "translation_alpha, rotation_alpha": "numbers 0 to 1",
            },
        },
        "modes": retarget_modes(),
        "pose": retarget_pose(),
        "defaults": {
            "bone_mapping": defaults::<BoneMapping>(json!({ "id": "", "source_bone": "", "target_bone": "" })),
            "chain_mapping": defaults::<ChainMapping>(json!({ "id": "", "source_chain": "", "target_chain": "" })),
            "root": defaults::<RootPolicy>(json!({})),
        },
        "example": {
            "version": RETARGET_VERSION,
            "id": PROFILE,
            "name": "Bone to Bone",
            "source_skeleton": SKELETON,
            "target_skeleton": OTHER_SKELETON,
            "bone_map": bone_map,
            "root": { "source_root": "root", "target_root": "root" },
        },
        "example_needs": needs(&[
            (SKELETON, SkeletonAssetKind::KIND),
            (OTHER_SKELETON, SkeletonAssetKind::KIND),
        ]),
    })
}
