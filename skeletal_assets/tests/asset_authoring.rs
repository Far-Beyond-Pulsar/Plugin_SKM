//! Animation files written from the descriptions of their formats alone.

use std::collections::HashMap;

use pulsar_reflection::{
    AnimationMontageAssetKind as Montage, AnimationSequenceAssetKind as Sequence, AssetKind,
    BlendSpaceAssetKind as BlendSpace, IkRetargeterAssetKind as IkRetargeter,
    IkRigAssetKind as IkRig, RetargetProfileAssetKind as Profile, SkeletonAssetKind as Skeleton,
};
use serde_json::{json, Value};
use skeletal_assets::authoring::{describe, pointers, read};
use skeletal_assets::issue::Severity;
use skeletal_assets::report::asset_report;

const KINDS: [&str; 7] = [
    Skeleton::KIND,
    Sequence::KIND,
    BlendSpace::KIND,
    Montage::KIND,
    IkRig::KIND,
    IkRetargeter::KIND,
    Profile::KIND,
];

fn description(kind: &str) -> Value {
    serde_json::from_str(&describe(kind)).expect("the description is JSON")
}

fn example(kind: &str) -> Value {
    description(kind)["example"].clone()
}

fn refused(kind: &str, file: &Value) -> String {
    match read(kind, &file.to_string()) {
        Ok(_) => panic!("read although it is wrong"),
        Err(why) => why,
    }
}

/// The examples by kind and id, with the second skeleton and the second rig that
/// the retargeters need.
fn project() -> HashMap<(String, String), Vec<u8>> {
    let mut files = HashMap::new();
    let mut put = |kind: &str, file: Value| {
        let id = file["id"].as_str().unwrap().to_string();
        files.insert((kind.to_string(), id), file.to_string().into_bytes());
    };
    for kind in KINDS {
        put(kind, example(kind));
    }
    for (of, field, kind) in [
        (IkRetargeter::KIND, "target_rig", IkRig::KIND),
        (Profile::KIND, "target_skeleton", Skeleton::KIND),
    ] {
        let mut copy = example(kind);
        copy["id"] = example(of)[field].clone();
        put(kind, copy);
    }
    files
}

/// Every text and key in a description.
fn texts(value: &Value, into: &mut Vec<String>) {
    match value {
        Value::String(text) => into.push(text.clone()),
        Value::Array(items) => items.iter().for_each(|item| texts(item, into)),
        Value::Object(fields) => fields.iter().for_each(|(name, field)| {
            into.push(name.clone());
            texts(field, into);
        }),
        _ => {}
    }
}

#[test]
fn every_example_is_a_file_nothing_is_wrong_with() {
    let project = project();
    for kind in KINDS {
        let made = read(kind, &example(kind).to_string()).unwrap_or_else(|e| panic!("{kind}: {e}"));
        assert!(made.notes.is_empty(), "{kind}: {:?}", made.notes);
        let found = asset_report(&project, kind, made.text.as_bytes());
        let bad: Vec<_> = found
            .iter()
            .filter(|p| matches!(p.severity, Severity::Error | Severity::Warning))
            .collect();
        assert!(bad.is_empty(), "{kind}: {bad:?}");
        // Read again, it is the same file.
        assert_eq!(read(kind, &made.text).unwrap().text, made.text, "{kind}");
    }
}

#[test]
fn what_the_descriptions_ask_from_the_types_is_answered() {
    for kind in KINDS {
        let told = description(kind);
        let mut all = Vec::new();
        texts(&told, &mut all);
        for text in all {
            let empty = ["one of ;", "one of }", "; by default", ";  by default"];
            let empty = empty.iter().any(|empty| text.contains(empty)) || text.ends_with("one of ");
            assert!(!empty, "{kind}: {text}");
        }
        for (of, defaults) in told["defaults"].as_object().into_iter().flatten() {
            let some = defaults
                .as_object()
                .is_some_and(|fields| !fields.is_empty());
            assert!(some, "{kind}: no defaults for {of}");
        }
    }
    let rig = description(IkRig::KIND);
    assert_eq!(rig["defaults"]["solver"]["fabrik"]["max_iterations"], 10);
    let blend_space = description(BlendSpace::KIND).to_string();
    assert!(blend_space.contains("one of clamp, wrap; clamp by default"));
}

#[test]
fn a_file_that_is_none_is_refused_with_the_place() {
    for kind in KINDS {
        assert!(refused(kind, &json!([])).contains("JSON object"), "{kind}");
        let mut file = example(kind);
        file["id"] = json!("not a uuid");
        assert!(refused(kind, &file).starts_with("/id: "), "{kind}");
    }

    let mut file = example(BlendSpace::KIND);
    file["samples"][1]["looping"] = json!("sometimes");
    let why = refused(BlendSpace::KIND, &file);
    assert!(why.starts_with("/samples/1: "), "{why}");
    assert!(why.contains("inherit"), "{why}");

    // An item in an item, behind good ones.
    let mut file = example(Sequence::KIND);
    file["tracks"][0]["keyframes"][2]["time"] = json!("late");
    let why = refused(Sequence::KIND, &file);
    assert!(why.starts_with("/tracks/0/keyframes/2: "), "{why}");

    // Beside the lists there is no item to blame.
    let mut file = example(IkRig::KIND);
    file["name"] = json!(3);
    assert!(!refused(IkRig::KIND, &file).starts_with('/'));

    let mut file = example(Montage::KIND);
    file.as_object_mut().unwrap().remove("version");
    assert!(refused(Montage::KIND, &file).contains("`version` is missing"));
}

#[test]
fn no_field_is_lost() {
    for kind in KINDS {
        let mut file = example(kind);
        file["studio_note"] = json!({ "by": "someone" });
        if kind == Skeleton::KIND {
            assert!(refused(kind, &file).ends_with(": /studio_note"));
            continue;
        }
        let made = read(kind, &file.to_string()).unwrap();
        let kept: Value = serde_json::from_str(&made.text).unwrap();
        assert_eq!(kept["studio_note"], file["studio_note"], "{kind}");
    }

    for (kind, at) in [
        (Skeleton::KIND, "/bones/1"),
        (Sequence::KIND, "/tracks/0/keyframes/1"),
        (BlendSpace::KIND, "/samples/0"),
        (BlendSpace::KIND, "/sync"),
        (Montage::KIND, "/tracks/0"),
        (IkRig::KIND, "/solvers/0"),
        (IkRig::KIND, "/solvers/0/pole"),
        (IkRetargeter::KIND, "/chains/0/ik"),
        (Profile::KIND, "/bone_map/2"),
    ] {
        let mut file = example(kind);
        file.pointer_mut(at).unwrap()["colour"] = json!("red");
        let why = refused(kind, &file);
        assert!(why.ends_with(&format!(": {at}/colour")), "{kind}: {why}");
    }

    // A field of the other solver is none of this one.
    let mut file = example(IkRig::KIND);
    file["solvers"][0]["precision"] = json!(0.1);
    assert!(refused(IkRig::KIND, &file).ends_with(": /solvers/0/precision"));
}

#[test]
fn a_field_that_holds_its_default_is_not_taken_for_a_lost_one() {
    // These are not written while they hold their defaults.
    let mut file = example(Sequence::KIND);
    file["root_motion"] = json!({ "enabled": false });
    file["curves"] = json!([]);
    file["notify_schemas"] = json!([]);
    file["preview_mesh"] = Value::Null;
    file["notifies"][0]["fields"] = json!([]);
    file["notifies"][0]["target"] = json!({ "kind": "self" });
    read(Sequence::KIND, &file.to_string()).unwrap();

    let mut file = example(BlendSpace::KIND);
    file["sync"] = json!({ "leader": null });
    file["y_axis"] = Value::Null;
    read(BlendSpace::KIND, &file.to_string()).unwrap();

    let mut file = example(Montage::KIND);
    file["tracks"][0]["segments"][0]["restart_states_on_loop"] = json!(false);
    file["sections"][1]["next"] = Value::Null;
    read(Montage::KIND, &file.to_string()).unwrap();

    // What is in one that is left out is still looked at.
    let mut file = example(Sequence::KIND);
    file["root_motion"] = json!({ "enabled": false, "speed": 2 });
    let why = refused(Sequence::KIND, &file);
    assert!(why.ends_with(": /root_motion/speed"), "{why}");
}

#[test]
fn keys_out_of_order_are_told() {
    let mut file = example(Sequence::KIND);
    let keys = file["tracks"][0]["keyframes"].as_array_mut().unwrap();
    keys.swap(1, 2);
    let made = read(Sequence::KIND, &file.to_string()).unwrap();
    assert_eq!(made.notes[0].code, "animseq.keys_out_of_order");
    let place = pointers(Sequence::KIND, &made.text);
    let at = made.notes[0].location.as_deref().unwrap();
    assert_eq!(place(at), "/tracks/0/keyframes");
}

#[test]
fn a_finding_is_given_as_a_place_in_the_file() {
    let place = |kind: &str, location: &str| {
        let file = example(kind);
        pointers(kind, &file.to_string())(location)
    };
    let own = |kind: &str, via: &str| {
        let id = example(kind)["id"].as_str().unwrap().to_string();
        place(kind, &format!("{kind}:{id}/{via}"))
    };
    assert_eq!(place(BlendSpace::KIND, "fast"), "/samples/1");
    assert_eq!(place(Skeleton::KIND, "hand"), "/bones/3");
    assert_eq!(place(Sequence::KIND, "upper_arm"), "/tracks/0");
    assert_eq!(place(IkRig::KIND, "lower_arm"), "/joint_limits/0");
    assert_eq!(place(Profile::KIND, "target_skeleton"), "/target_skeleton");
    assert_eq!(
        own(BlendSpace::KIND, "samples/fast/sequence"),
        "/samples/1/sequence"
    );
    assert_eq!(
        own(Montage::KIND, "tracks/arm/segments/twice/sequence"),
        "/tracks/0/segments/0/sequence"
    );
    // Another asset is where this one names it; what is nowhere stays.
    let skeleton = example(Skeleton::KIND)["id"].as_str().unwrap().to_string();
    let other = format!("{}:{skeleton}", Skeleton::KIND);
    assert_eq!(place(IkRig::KIND, &other), "/skeleton");
    assert_eq!(place(IkRig::KIND, "nobody"), "nobody");
}

#[test]
fn older_files_are_brought_up_to_date() {
    let blend_space = include_str!("fixtures/v1/locomotion.blendspace");
    let montage = include_str!("fixtures/v1/reload.montage");
    for (kind, old) in [(BlendSpace::KIND, blend_space), (Montage::KIND, montage)] {
        let made = read(kind, old).unwrap();
        let file: Value = serde_json::from_str(&made.text).unwrap();
        assert_eq!(file["version"], 2, "{kind}");
        // The tools compare what two reads give.
        assert_eq!(read(kind, old).unwrap().text, made.text, "{kind}");
    }
    // An id is never made up: it would be another one with every read.
    let none = include_str!("fixtures/v1/no_id.blendspace");
    assert!(read(BlendSpace::KIND, none).is_err());

    for (kind, file) in [
        (Sequence::KIND, include_str!("fixtures/v1/walk_v1.animseq")),
        (
            Sequence::KIND,
            include_str!("fixtures/v1/footstep_v3.animseq"),
        ),
        (IkRig::KIND, include_str!("fixtures/v2/humanoid_a.ikrig")),
        (
            IkRetargeter::KIND,
            include_str!("fixtures/v2/a_to_b.ikretarget"),
        ),
        (
            Profile::KIND,
            include_str!("fixtures/v2/a_to_b.animretarget"),
        ),
    ] {
        read(kind, file).unwrap_or_else(|e| panic!("{kind}: {e}"));
    }
}

#[test]
fn a_track_with_packed_and_readable_keys_is_refused() {
    let mut file = example(Sequence::KIND);
    let key = file["tracks"][0]["keyframes"][0].clone();
    let keys = (0..40).map(|n| {
        let mut key = key.clone();
        key["time"] = json!(f64::from(n) / 40.0);
        key["rotation_quaternion"] = json!([0.0, 0.0, 0.0, 1.0]);
        key
    });
    file["tracks"][0]["keyframes"] = keys.collect();
    let made = read(Sequence::KIND, &file.to_string()).unwrap();
    let mut packed: Value = serde_json::from_str(&made.text).unwrap();
    assert!(packed["tracks"][0]["packed"].is_string());

    // As a client does that adds keys and leaves the text.
    packed["tracks"][0]["keyframes"] = json!([key]);
    let why = refused(Sequence::KIND, &packed);
    assert!(why.starts_with("/tracks/0: "), "{why}");
    assert!(why.contains("`upper_arm` has both"), "{why}");
}
