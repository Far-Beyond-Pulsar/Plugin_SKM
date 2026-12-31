//! Animation graphs written from the description of the format alone.

use std::collections::HashMap;
use std::path::Path;

use pulsar_reflection::{
    AnimationGraphAssetKind, AnimationSequenceAssetKind, AssetKind, SkeletonAssetKind,
};
use serde_json::{json, Value};
use skeletal_assets::anim_graph::authoring::{describe, pointer, read};
use skeletal_assets::anim_graph::catalogue::{default_properties, GraphKind, CATALOGUE};
use skeletal_assets::anim_graph::instantiate_node;
use skeletal_assets::anim_graph::validate::validate;
use skeletal_assets::animation::AnimationClip;
use skeletal_assets::assets::{AnimSeqAsset, SkeletonAsset};
use skeletal_assets::diagnostics::Diagnostic;
use skeletal_assets::math::Transform;
use skeletal_assets::report::asset_report;
use skeletal_assets::skeleton::{Bone, Skeleton};

fn description() -> Value {
    serde_json::from_str(&describe()).expect("the description is JSON")
}

fn example() -> Value {
    description()["example"].clone()
}

fn refused(file: &Value) -> String {
    match read(&file.to_string()) {
        Ok(_) => panic!("read although it is wrong"),
        Err(why) => why,
    }
}

fn found<'a>(problems: &'a [Diagnostic], code: &str) -> &'a Diagnostic {
    let problem = problems.iter().find(|p| p.code == code);
    problem.unwrap_or_else(|| panic!("no {code} in {problems:?}"))
}

#[test]
fn the_example_passes_its_own_check_and_is_saved_the_same_again() {
    let made = read(&example().to_string()).expect("reads");
    assert!(made.notes.is_empty(), "{:?}", made.notes);
    let problems = validate(&made.asset);
    assert!(problems.is_empty(), "{problems:?}");
    let again = read(&made.text).expect("reads what it wrote");
    assert!(again.notes.is_empty(), "{:?}", again.notes);
    assert_eq!(again.text, made.text);
}

#[test]
fn two_states_that_play_clips_are_made_from_the_description_alone() {
    let skeleton = SkeletonAsset::new(Skeleton {
        bones: vec![Bone {
            id: "root".into(),
            name: "Root".into(),
            parent: None,
            bind_transform: Transform::IDENTITY,
        }],
    });
    let clips =
        [(); 2].map(|()| AnimSeqAsset::new(Some(skeleton.id.clone()), AnimationClip::bind_pose()));

    let mut file = example();
    file["skeleton"] = json!(skeleton.id.as_str());
    for (state, clip) in ["idle_pose", "walk_pose"].into_iter().zip(&clips) {
        let mut graph = description()["state_with_a_clip"].clone();
        graph["nodes"]["clip"]["properties"]["sequence"] = json!(clip.id.as_str());
        let subgraphs = file["subgraphs"].as_array_mut().unwrap();
        let sub = subgraphs.iter_mut().find(|s| s["id"] == state).unwrap();
        sub["graph"] = graph;
    }
    // Nothing runs the standing layer any more.
    let subgraphs = file["subgraphs"].as_array_mut().unwrap();
    subgraphs.retain(|s| s["id"] != "stand");

    let made = read(&file.to_string()).expect("reads");
    let mut project: HashMap<(String, String), Vec<u8>> = HashMap::new();
    let mut put = |kind: &str, id: &str, bytes: Vec<u8>| {
        project.insert((kind.into(), id.into()), bytes);
    };
    let graph = AnimationGraphAssetKind::KIND;
    put(
        graph,
        made.asset.id.as_str(),
        made.text.clone().into_bytes(),
    );
    put(
        SkeletonAssetKind::KIND,
        skeleton.id.as_str(),
        serde_json::to_vec(&skeleton).unwrap(),
    );
    put(
        AnimationSequenceAssetKind::KIND,
        clips[0].id.as_str(),
        serde_json::to_vec(&clips[0]).unwrap(),
    );
    // The second clip is not there yet: that is said in words, and where.
    let problems = asset_report(&project, graph, made.text.as_bytes());
    let missing = found(&problems, "dep.missing");
    assert!(missing.message.contains(clips[1].id.as_str()));
    assert_eq!(
        pointer(&made.asset, missing.location.as_deref().unwrap()),
        "/subgraphs/2/graph/nodes/clip/properties/sequence"
    );

    project.insert(
        (
            AnimationSequenceAssetKind::KIND.into(),
            clips[1].id.as_str().into(),
        ),
        serde_json::to_vec(&clips[1]).unwrap(),
    );
    let problems = asset_report(&project, graph, made.text.as_bytes());
    assert!(problems.is_empty(), "{problems:?}");
}

#[test]
fn every_node_type_is_described_with_all_it_has() {
    let nodes = &description()["nodes"];
    for def in CATALOGUE {
        let node = &nodes[def.type_id];
        assert_eq!(node["title"], def.title, "{}", def.type_id);
        let pins = [("inputs", def.inputs), ("outputs", def.outputs)];
        for (key, pins) in pins {
            for pin in pins {
                let text = node[key][pin.name].as_str();
                assert!(text.is_some(), "{} {}", def.type_id, pin.name);
            }
        }
        for prop in def.props {
            let text = node["properties"][prop.name].as_str();
            assert!(text.is_some(), "{} {}", def.type_id, prop.name);
        }
    }
    let kinds = &description()["graph_kinds"];
    for kind in GraphKind::ALL {
        let name = serde_json::to_value(kind).unwrap();
        let end = &kinds[name.as_str().unwrap()]["has_exactly_one"];
        assert_eq!(end, kind.terminal());
    }
}

#[test]
fn a_node_written_without_pins_is_the_one_the_editor_makes() {
    for def in CATALOGUE {
        let mut file = example();
        file["main"]["nodes"]["new"] =
            json!({ "node_type": def.type_id, "position": { "x": 0.0, "y": 0.0 } });
        let made = read(&file.to_string()).unwrap_or_else(|e| panic!("{}: {e}", def.type_id));
        let node = &made.asset.main.nodes["new"];
        let editor = instantiate_node("new", def.type_id, (0.0, 0.0), &|_| None).unwrap();
        assert_eq!(node.properties, default_properties(def));
        assert_eq!(
            serde_json::to_value(node).unwrap(),
            serde_json::to_value(&editor).unwrap()
        );
    }
}

#[test]
fn pins_follow_the_properties_and_the_change_is_noted() {
    let mut file = example();
    file["main"]["nodes"]["mix"] =
        json!({ "node_type": "anim.blend_multi", "position": { "x": 0.0, "y": 0.0 } });
    let made = read(&file.to_string()).unwrap();
    assert_eq!(made.asset.main.nodes["mix"].inputs.len(), 6);

    let mut file: Value = serde_json::from_str(&made.text).unwrap();
    file["main"]["nodes"]["mix"]["properties"]["count"] = json!(4);
    let made = read(&file.to_string()).unwrap();
    assert_eq!(made.asset.main.nodes["mix"].inputs.len(), 8);
    let note = found(&made.notes, "graph.pins_refreshed");
    assert_eq!(note.location.as_deref(), Some("main/mix"));
}

#[test]
fn a_wrong_file_is_refused_with_the_reason_and_the_place() {
    assert!(read("{ \"version\": 2, ").err().unwrap().contains("line 1"));
    let change = |change: fn(&mut Value)| {
        let mut file = example();
        change(&mut file);
        refused(&file)
    };
    let no_version = change(|f| drop(f.as_object_mut().unwrap().remove("version")));
    assert!(no_version.contains("`version` is missing"), "{no_version}");
    let newer = change(|f| f["version"] = json!(99));
    assert!(newer.contains("newer"), "{newer}");
    let no_id = change(|f| drop(f.as_object_mut().unwrap().remove("id")));
    assert!(no_id.contains("id"), "{no_id}");
    let no_main = change(|f| drop(f.as_object_mut().unwrap().remove("main")));
    assert!(no_main.contains("`main`"), "{no_main}");
    let node = change(|f| {
        let node = &mut f["main"]["nodes"]["states"];
        drop(node.as_object_mut().unwrap().remove("position"));
    });
    assert!(node.starts_with("/main/nodes/states: "), "{node}");
    assert!(node.contains("position"), "{node}");
    let wire = change(|f| f["subgraphs"][0]["graph"]["connections"][1]["target_pin"] = json!(3));
    assert!(
        wire.starts_with("/subgraphs/0/graph/connections/1: "),
        "{wire}"
    );
    let parameter = change(|f| f["parameters"][0]["type"] = json!("number"));
    assert!(parameter.starts_with("/parameters/0: "), "{parameter}");
}

#[test]
fn a_field_this_build_does_not_know_survives_or_is_refused() {
    let mut file = example();
    file["written_by"] = json!({ "tool": "a later build" });
    let made = read(&file.to_string()).unwrap();
    let kept: Value = serde_json::from_str(&made.text).unwrap();
    assert_eq!(kept["written_by"], file["written_by"]);

    for (place, at) in [
        ("/parameters/0", "/parameters/0/later"),
        ("/main", "/main/later"),
        ("/main/nodes/states", "/main/nodes/states/later"),
        ("/main/connections/0", "/main/connections/0/later"),
        ("/subgraphs/0", "/subgraphs/0/later"),
    ] {
        let mut file = example();
        file.pointer_mut(place).unwrap()["later"] = json!(true);
        let why = refused(&file);
        assert!(why.ends_with(at), "{why}");
    }
}

#[test]
fn a_misspelled_property_is_named() {
    let mut file = example();
    file["subgraphs"][0]["graph"]["nodes"]["idle_to_walk"]["properties"]["durration"] = json!(1.0);
    let made = read(&file.to_string()).unwrap();
    let note = found(&made.notes, "graph.unknown_property");
    assert!(note.message.contains("durration") && note.message.contains("duration,"));
    assert_eq!(
        pointer(&made.asset, note.location.as_deref().unwrap()),
        "/subgraphs/0/graph/nodes/idle_to_walk"
    );
}

#[test]
fn what_is_wrong_in_a_graph_is_found_at_its_place_in_the_file() {
    let mut file = example();
    file["parameters"][0]["follows"] = json!("falling");
    let wires = file["subgraphs"][0]["graph"]["connections"].as_array_mut();
    wires.unwrap().remove(0);
    file["main"]["nodes"]["states"]["properties"]["machine"] = json!("nothing");
    let made = read(&file.to_string()).unwrap();
    let problems = validate(&made.asset);
    for (code, place) in [
        ("graph.parameter_follows", "/parameters/0"),
        ("sm.no_default_state", "/subgraphs/0/graph"),
        ("graph.missing_subgraph", "/main/nodes/states"),
    ] {
        let at = found(&problems, code).location.clone().unwrap();
        assert_eq!(pointer(&made.asset, &at), place, "{code}");
    }
}

#[test]
fn the_files_of_the_examples_and_older_versions_read_without_a_loss() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let examples = root.join("../examples_assets/examples/animation_graphs");
    let mut files: Vec<_> = std::fs::read_dir(examples)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|e| e == "animgraph"))
        .collect();
    assert!(!files.is_empty());
    files.push(root.join("tests/fixtures/v2/locomotion.animgraph"));
    for path in files {
        let text = std::fs::read_to_string(&path).unwrap();
        let made = read(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        assert!(
            made.notes.is_empty(),
            "{}: {:?}",
            path.display(),
            made.notes
        );
    }
    let old = root.join("tests/fixtures/v1/locomotion.animgraph");
    let mut old: Value = serde_json::from_str(&std::fs::read_to_string(old).unwrap()).unwrap();
    read(&old.to_string()).expect("version 1 is migrated");
    old["nodes"][0]["later"] = json!(true);
    assert!(refused(&old).ends_with("/nodes/0/later"));
}

/// A graph the editor saved, with the wires of every pin filled in.
fn saved() -> Value {
    serde_json::from_str(include_str!("fixtures/v2/locomotion.animgraph")).unwrap()
}

fn read_back(file: &Value) -> Value {
    let made = read(&file.to_string()).expect("reads");
    serde_json::from_str(&made.text).unwrap()
}

/// What `file` is saved as, which was `held` before the change. A list may be
/// shorter than in `file` only when the change left it alone and `held` is read
/// with all of it: the asset tools refuse the write otherwise.
fn saved_as(held: &Value, file: &Value) -> Value {
    /// The item of `list` that `item` was, wherever it is there.
    fn counterpart<'a>(list: Option<&'a Value>, item: &Value, i: usize) -> Option<&'a Value> {
        let list = list?.as_array()?;
        match item.get("id") {
            Some(id) => list.iter().find(|other| other.get("id") == Some(id)),
            None => list.get(i),
        }
    }
    fn compare(at: &str, given: &Value, kept: &Value, held: Option<&Value>, whole: Option<&Value>) {
        match (given, kept) {
            (Value::Object(given), Value::Object(kept)) => {
                for (key, given) in given {
                    let at = format!("{at}/{key}");
                    let kept = kept.get(key).unwrap_or_else(|| panic!("{at} is lost"));
                    let held = held.and_then(|held| held.get(key));
                    let whole = whole.and_then(|whole| whole.get(key));
                    compare(&at, given, kept, held, whole);
                }
            }
            (Value::Array(items), Value::Array(left)) if left.len() < items.len() => {
                assert_eq!(Some(given), held, "{at} was changed, and is shorter");
                assert_eq!(held, whole, "{at} was not read as it was");
            }
            (Value::Array(given), Value::Array(kept)) => {
                for (i, (given, kept)) in given.iter().zip(kept).enumerate() {
                    let held = counterpart(held, given, i);
                    let whole = counterpart(whole, given, i);
                    compare(&format!("{at}/{i}"), given, kept, held, whole);
                }
            }
            _ => {}
        }
    }
    let kept = read_back(file);
    compare("", file, &kept, Some(held), Some(&read_back(held)));
    kept
}

/// The wires of a pin.
fn wires<'a>(graph: &'a Value, node: &str, side: &str, pin: &str) -> &'a Value {
    let pins = graph["nodes"][node][side].as_array().unwrap();
    let pin = pins.iter().find(|p| p["id"] == pin).unwrap();
    &pin["connected_to"]
}

const MACHINE: &str = "/subgraphs/0/graph";

fn machine(file: &mut Value) -> &mut Value {
    file.pointer_mut(MACHINE).unwrap()
}

#[test]
fn a_wire_is_removed_by_taking_out_the_connection() {
    let mut file = saved();
    let list = machine(&mut file)["connections"].as_array_mut().unwrap();
    list.retain(|wire| wire["id"] != "entry.start->idle.default");
    let mut kept = saved_as(&saved(), &file);
    let graph = machine(&mut kept);
    assert_eq!(wires(graph, "entry", "outputs", "start"), &json!([]));
    assert_eq!(wires(graph, "idle", "inputs", "default"), &json!([]));
}

#[test]
fn a_wire_is_moved_by_changing_the_connection() {
    let mut file = saved();
    let list = machine(&mut file)["connections"].as_array_mut().unwrap();
    let wire = list.iter_mut().find(|wire| wire["source_node"] == "entry");
    let wire = wire.unwrap();
    wire["target_node"] = json!("run");
    wire["id"] = json!("entry.start->run.default");
    let mut kept = saved_as(&saved(), &file);
    let graph = machine(&mut kept);
    let moved = json!(["entry.start->run.default"]);
    assert_eq!(wires(graph, "entry", "outputs", "start"), &moved);
    assert_eq!(wires(graph, "idle", "inputs", "default"), &json!([]));
    assert_eq!(wires(graph, "run", "inputs", "default"), &moved);
}

#[test]
fn a_node_is_deleted_with_its_connections() {
    let mut file = saved();
    let graph = machine(&mut file);
    graph["nodes"].as_object_mut().unwrap().remove("stop");
    let list = graph["connections"].as_array_mut().unwrap();
    list.retain(|wire| wire["target_node"] != "stop");
    let mut kept = saved_as(&saved(), &file);
    let graph = machine(&mut kept);
    assert!(graph["nodes"].get("stop").is_none());
    assert_eq!(wires(graph, "run", "outputs", "leave"), &json!([]));
    assert_eq!(wires(graph, "idle", "outputs", "arrive"), &json!([]));
}

#[test]
fn a_sub_graph_before_others_is_deleted() {
    let mut file = saved();
    let graph = machine(&mut file);
    graph["nodes"].as_object_mut().unwrap().remove("run");
    let list = graph["connections"].as_array_mut().unwrap();
    list.retain(|wire| wire["source_node"] != "run" && wire["target_node"] != "run");
    let list = file["subgraphs"].as_array_mut().unwrap();
    let place = list.iter().position(|sub| sub["id"] == "pose_run").unwrap();
    assert!(place + 1 < list.len());
    list.remove(place);
    // One after it changes too.
    let rule = &mut list[place];
    assert_eq!(rule["id"], "rule_go");
    rule["graph"]["connections"] = json!([]);
    let mut kept = saved_as(&saved(), &file);
    let graph = machine(&mut kept);
    assert_eq!(wires(graph, "go", "inputs", "to"), &json!([]));
    let rule = &kept["subgraphs"][place]["graph"];
    assert_eq!(wires(rule, "res", "inputs", "can_enter"), &json!([]));
}

#[test]
fn lowering_a_count_takes_the_pins_away() {
    let mut file = saved();
    file["main"]["nodes"]["mix"] = json!({
        "node_type": "anim.blend_multi",
        "position": { "x": 0.0, "y": 0.0 },
        "properties": { "count": 4 },
    });
    let held = read_back(&file);
    let pins = |file: &Value| {
        let pins = file["main"]["nodes"]["mix"]["inputs"].as_array();
        pins.unwrap().len()
    };
    assert_eq!(pins(&held), 8);
    let mut file = held.clone();
    file["main"]["nodes"]["mix"]["properties"]["count"] = json!(2);
    assert_eq!(pins(&saved_as(&held, &file)), 4);
}

#[test]
fn an_old_file_reads_the_same_each_time_and_in_little_time() {
    let old = include_str!("fixtures/v1/locomotion.animgraph");
    let mut old: Value = serde_json::from_str(old).unwrap();
    let text = old.to_string();
    assert_eq!(read(&text).unwrap().text, read(&text).unwrap().text);
    old.as_object_mut().unwrap().remove("id");
    assert!(refused(&old).starts_with("/id: "));

    // Every connection twice, in a long chain: twice the work with every node.
    let count = 64;
    let mut nodes = vec![json!({ "id": "n0", "type": "output", "name": "Out" })];
    nodes.extend((1..count).map(|i| json!({ "id": format!("n{i}"), "type": "sequence" })));
    let edges = (1..count).flat_map(|i| {
        let edge = json!({ "from": format!("n{i}"), "to": format!("n{}", i - 1) });
        [edge.clone(), edge]
    });
    let chain = json!({
        "version": 1,
        "id": "d0a4b100-0000-4000-8000-0000000000c9",
        "nodes": nodes,
        "connections": edges.collect::<Vec<_>>(),
    });
    let made = read(&chain.to_string()).unwrap();
    assert_eq!(made.asset.main.nodes.len(), count);
}
