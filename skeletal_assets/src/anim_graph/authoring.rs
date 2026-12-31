//! Animation graphs written as text: by an assistant, a script or a person
//! without the editor.
//!
//! [`describe`] says how a `.animgraph` file is laid out, from the same tables
//! the editor and the compiler use. [`read`] takes a text that leaves out what
//! the catalogue knows (a node's pins and default properties, a wire's id) and
//! refuses one that has fields this build would lose. [`pointer`] says where in
//! the file a finding of [`validate`](super::validate) is.

use std::collections::HashSet;

use graphy_blueprint::{
    BlueprintComment, Connection, DataType, GraphDescription, NodeInstance, PinInstance,
};
use pulsar_reflection::{AnimationGraphAssetKind, AssetKind};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Map, Value};

use super::catalogue::{
    default_properties, node_def, AnimPinType, DynamicPins, GraphKind, NodeDef, ParamType, PinDef,
    PropDef, PropKind, CATALOGUE,
};
use super::{
    data_connection, migrate, refresh_node_pins, AnimSubGraph, AnimationGraphAsset, GraphParameter,
    Motion, ANIM_GRAPH_VERSION,
};
use crate::codec::{lost_fields, peek_uuid, pointer_step, CodecError};
use crate::dependencies::extension_of;
use crate::diagnostics::Diagnostic;
use crate::issue::Severity;

/// Fields the format leaves out when they are empty.
const LEFT_OUT: &[&str] = &["skeleton", "description", "range", "follows", "zip_ties"];

/// Some codecs make up an id, another one with every read.
pub(crate) const NO_ID: &str = "/id: a UUID is missing here, which no other file may have";

/// The property of a node that names it on the canvas, on any node type.
const TITLE: &str = "title";

/// A text read as an animation graph.
pub struct Authored {
    pub asset: AnimationGraphAsset,
    /// The whole file, with what the text left out.
    pub text: String,
    /// What was changed in it, and names that mean nothing.
    pub notes: Vec<Diagnostic>,
}

/// Read `text`, and complete it. `Err` says why it is no animation graph, and
/// where; what is wrong inside one is for [`validate`](super::validate).
pub fn read(text: &str) -> Result<Authored, String> {
    let mut value: Value = serde_json::from_str(text).map_err(|e| format!("not JSON: {e}"))?;
    if value.get("version").is_none() && value.get("main").is_some() {
        return Err(format!(
            "`version` is missing; it is {ANIM_GRAPH_VERSION} in this build"
        ));
    }
    if peek_uuid(text).is_none() {
        return Err(NO_ID.into());
    }
    // A file with no version, or version 1, has another layout.
    let old = value
        .get("version")
        .is_none_or(|version| version.as_u64() == Some(1));
    let made = if old {
        HashSet::new()
    } else {
        complete(&mut value)
    };
    let (mut asset, migration) =
        AnimationGraphAsset::parse_migrating(&value.to_string()).map_err(|error| {
            let place = match &error {
                CodecError::Malformed(_) if !old => locate(&value),
                _ => None,
            };
            place.unwrap_or_else(|| error.to_string())
        })?;

    let lost = if old {
        migrate::lost_fields(&value)
    } else {
        let kept = serde_json::to_value(&asset).map_err(|e| e.to_string())?;
        lost_fields(&value, &kept, LEFT_OUT)
    };
    if !lost.is_empty() {
        return Err(format!(
            "this build does not know these fields and would lose them: {}",
            lost.join(", ")
        ));
    }

    let mut notes: Vec<Diagnostic> = migration
        .notes
        .into_iter()
        .map(|note| Diagnostic::new(Severity::Info, "graph.migrated", note))
        .collect();
    fit_pins(&mut asset, &made, &mut notes);
    unknown_properties(&asset, &mut notes);
    let text = asset.to_text().map_err(|e| e.to_string())?;
    Ok(Authored { asset, text, notes })
}

// ---- completing a text -----------------------------------------------------

fn fill(object: &mut Map<String, Value>, defaults: impl IntoIterator<Item = (String, Value)>) {
    for (key, value) in defaults {
        object.entry(key).or_insert(value);
    }
}

fn pairs<const N: usize>(defaults: [(&str, Value); N]) -> [(String, Value); N] {
    defaults.map(|(key, value)| (key.to_string(), value))
}

/// Add what a writer may leave out. Returns the nodes that were written with no
/// pins, as `graph/node`: they get those of the catalogue.
fn complete(file: &mut Value) -> HashSet<String> {
    let mut made = HashSet::new();
    if let Some(main) = file.get_mut("main") {
        complete_graph("main", "AnimGraph", main, &mut made);
    }
    let subgraphs = file.get_mut("subgraphs").and_then(Value::as_array_mut);
    for sub in subgraphs.into_iter().flatten() {
        let text = |key: &str| sub.get(key).and_then(Value::as_str).map(str::to_string);
        let id = text("id").unwrap_or_default();
        let name = text("name").unwrap_or_else(|| id.clone());
        if let Some(graph) = sub.get_mut("graph") {
            complete_graph(&id, &name, graph, &mut made);
        }
    }
    made
}

fn complete_graph(label: &str, name: &str, graph: &mut Value, made: &mut HashSet<String>) {
    let Some(graph) = graph.as_object_mut() else {
        return;
    };
    fill(
        graph,
        pairs([
            ("nodes", json!({})),
            ("connections", json!([])),
            ("metadata", json!({})),
        ]),
    );
    if let Some(metadata) = graph.get_mut("metadata").and_then(Value::as_object_mut) {
        fill(
            metadata,
            pairs([
                ("name", json!(name)),
                ("description", json!("")),
                ("version", json!("1.0.0")),
                ("created_at", json!("")),
                ("modified_at", json!("")),
            ]),
        );
    }
    let nodes = graph.get_mut("nodes").and_then(Value::as_object_mut);
    for (id, node) in nodes.into_iter().flatten() {
        let Some(node) = node.as_object_mut() else {
            continue;
        };
        fill(node, pairs([("id", json!(id)), ("properties", json!({}))]));
        if node.contains_key("inputs") || node.contains_key("outputs") {
            continue;
        }
        let def = node.get("node_type").and_then(Value::as_str);
        let Some(def) = def.and_then(node_def) else {
            continue;
        };
        if let Some(properties) = node.get_mut("properties").and_then(Value::as_object_mut) {
            fill(properties, default_properties(def));
        }
        made.insert(format!("{label}/{id}"));
    }
    let connections = graph.get_mut("connections").and_then(Value::as_array_mut);
    for wire in connections.into_iter().flatten() {
        let end = |key: &str| wire.get(key).and_then(Value::as_str);
        let ends = (
            end("source_node"),
            end("source_pin"),
            end("target_node"),
            end("target_pin"),
        );
        // With an end missing, that is what the reader is told, not the id.
        let id = match ends {
            (Some(from), Some(out), Some(to), Some(into)) => {
                data_connection(from, out, to, into).id
            }
            _ => String::new(),
        };
        if let Some(wire) = wire.as_object_mut() {
            fill(
                wire,
                pairs([("id", json!(id)), ("connection_type", json!("Data"))]),
            );
        }
    }
}

/// Give every node the pins its properties ask for.
fn fit_pins(asset: &mut AnimationGraphAsset, made: &HashSet<String>, notes: &mut Vec<Diagnostic>) {
    let types = asset.param_types();
    let lookup = |name: &str| types.get(name).copied();
    let subs = asset.subgraphs.iter_mut();
    let subs = subs.map(|sub| (sub.id.as_str(), &mut sub.graph));
    for (label, graph) in std::iter::once(("main", &mut asset.main)).chain(subs) {
        let mut nodes: Vec<&mut NodeInstance> = graph.nodes.values_mut().collect();
        nodes.sort_by(|a, b| a.id.cmp(&b.id));
        for node in nodes {
            let before = (pin_shape(&node.inputs), pin_shape(&node.outputs));
            refresh_node_pins(node, &lookup);
            let changed = before != (pin_shape(&node.inputs), pin_shape(&node.outputs));
            let at = format!("{label}/{}", node.id);
            if changed && !made.contains(&at) {
                notes.push(
                    Diagnostic::new(
                        Severity::Info,
                        "graph.pins_refreshed",
                        "The node's pins did not match its properties; they do in the text returned here",
                    )
                    .at(at),
                );
            }
        }
    }
    asset.relink_pins();
}

fn pin_shape(pins: &[PinInstance]) -> Vec<(String, DataType)> {
    pins.iter()
        .map(|pin| (pin.id.clone(), pin.pin.data_type.clone()))
        .collect()
}

/// A property the node type does not have is kept and never read: most likely a
/// misspelled one.
fn unknown_properties(asset: &AnimationGraphAsset, notes: &mut Vec<Diagnostic>) {
    for (sub, _, graph) in asset.graphs() {
        let label = sub.map_or("main", |sub| sub.id.as_str());
        let mut nodes: Vec<&NodeInstance> = graph.nodes.values().collect();
        nodes.sort_by(|a, b| a.id.cmp(&b.id));
        for node in nodes {
            let Some(def) = node_def(&node.node_type) else {
                continue;
            };
            let known: Vec<&str> = def.props.iter().map(|prop| prop.name).collect();
            let mut unknown: Vec<&str> = node.properties.keys().map(String::as_str).collect();
            unknown.retain(|key| *key != TITLE && !known.contains(key));
            unknown.sort_unstable();
            for key in unknown {
                let has = if known.is_empty() {
                    "it has none".to_string()
                } else {
                    format!("it has {}", known.join(", "))
                };
                notes.push(
                    Diagnostic::warning(
                        "graph.unknown_property",
                        format!("{} has no property `{key}`; {has}", def.title),
                    )
                    .at(format!("{label}/{}", node.id)),
                );
            }
        }
    }
}

// ---- where something is ----------------------------------------------------

/// The first part of `file` that has the wrong shape, and why.
fn locate(file: &Value) -> Option<String> {
    fn bad<T: DeserializeOwned>(at: &str, value: &Value) -> Option<String> {
        let error = serde_json::from_value::<T>(value.clone()).err()?;
        Some(format!("{at}: {error}"))
    }
    fn items<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = (usize, &'a Value)> {
        let items = value.get(key).and_then(Value::as_array);
        items.into_iter().flatten().enumerate()
    }
    fn graph(at: &str, value: &Value) -> Option<String> {
        let nodes = value.get("nodes").and_then(Value::as_object);
        let mut nodes = nodes.into_iter().flatten();
        nodes
            .find_map(|(id, node)| {
                bad::<NodeInstance>(&format!("{at}/nodes/{}", pointer_step(id)), node)
            })
            .or_else(|| {
                items(value, "connections")
                    .find_map(|(i, wire)| bad::<Connection>(&format!("{at}/connections/{i}"), wire))
            })
            .or_else(|| {
                items(value, "comments")
                    .find_map(|(i, c)| bad::<BlueprintComment>(&format!("{at}/comments/{i}"), c))
            })
            .or_else(|| bad::<GraphDescription>(at, value))
    }
    let Some(main) = file.get("main") else {
        return Some("`main`, the graph that ends in the final pose, is missing".into());
    };
    items(file, "parameters")
        .find_map(|(i, p)| bad::<GraphParameter>(&format!("/parameters/{i}"), p))
        .or_else(|| graph("/main", main))
        .or_else(|| {
            items(file, "subgraphs").find_map(|(i, sub)| {
                let at = format!("/subgraphs/{i}");
                sub.get("graph")
                    .and_then(|inner| graph(&format!("{at}/graph"), inner))
                    .or_else(|| bad::<AnimSubGraph>(&at, sub))
            })
        })
}

/// The graph whose label `text` begins with: where it is in the file, the graph
/// and the rest of `text`.
fn graph_at<'a>(
    asset: &'a AnimationGraphAsset,
    text: &'a str,
) -> Option<(String, &'a GraphDescription, &'a str)> {
    asset.graphs().enumerate().find_map(|(i, (sub, _, graph))| {
        let (label, at) = match sub {
            None => ("main", "/main".to_string()),
            Some(sub) => (sub.id.as_str(), format!("/subgraphs/{}/graph", i - 1)),
        };
        let rest = text.strip_prefix(label)?;
        let rest = if rest.is_empty() {
            rest
        } else {
            rest.strip_prefix('/')?
        };
        Some((at, graph, rest))
    })
}

/// The location of a finding about `asset`, as a JSON pointer into its file. A
/// location in another asset stays as it is.
pub fn pointer(asset: &AnimationGraphAsset, location: &str) -> String {
    let own = format!("{}:{}/", AnimationGraphAssetKind::KIND, asset.id.as_str());
    let found = if let Some(via) = location.strip_prefix(&own) {
        match via.strip_prefix("graphs/") {
            None => Some(format!("/{via}")),
            // `<graph>/nodes/<node>/<property>`, as the dependency edges name it.
            Some(place) => graph_at(asset, place).and_then(|(at, _, rest)| {
                let (node, property) = rest.strip_prefix("nodes/")?.rsplit_once('/')?;
                let node = pointer_step(node);
                Some(format!("{at}/nodes/{node}/properties/{property}"))
            }),
        }
    } else if let Some(i) = asset.parameters.iter().position(|p| p.id == location) {
        Some(format!("/parameters/{i}"))
    } else {
        graph_at(asset, location).map(|(at, graph, rest)| {
            if graph.nodes.contains_key(rest) {
                return format!("{at}/nodes/{}", pointer_step(rest));
            }
            match graph.connections.iter().position(|wire| wire.id == rest) {
                Some(i) => format!("{at}/connections/{i}"),
                None => at,
            }
        })
    };
    found.unwrap_or_else(|| location.to_string())
}

// ---- describing the file ---------------------------------------------------

/// How the file spells an enum value.
fn word(value: impl Serialize) -> String {
    let value = serde_json::to_value(value).unwrap_or_default();
    value.as_str().unwrap_or_default().to_string()
}

fn words<T: Serialize>(values: impl IntoIterator<Item = T>) -> String {
    let words: Vec<String> = values.into_iter().map(word).collect();
    words.join(", ")
}

/// The layout of a `.animgraph` file, as the text of a JSON object.
pub fn describe() -> String {
    let nodes: Map<String, Value> = CATALOGUE
        .iter()
        .map(|def| (def.type_id.to_string(), describe_node(def)))
        .collect();
    let kinds: Map<String, Value> = GraphKind::ALL
        .into_iter()
        .map(|kind| (word(kind), describe_kind(kind)))
        .collect();
    let follows: Map<String, Value> = Motion::ALL
        .into_iter()
        .map(|motion| (word(motion), json!(describe_motion(motion))))
        .collect();
    json!({
        "file": {
            "version": format!("{ANIM_GRAPH_VERSION}"),
            "id": "UUID. Leave it out when you replace a file, to keep the one it has: scenes and other files name it by that. No two files have the same",
            "name": "text",
            "skeleton": format!(
                "optional: id (UUID) of the .{} file of the character. Nodes with `needs_skeleton` do not work without it, and the clips must be made for the same one",
                extension(pulsar_reflection::SkeletonAssetKind::KIND)
            ),
            "parameters": [{
                "id": "text, unique among the parameters",
                "name": "what nodes and scripts call it: letters, digits and _, not starting with a digit, unique",
                "type": format!("one of {}", words(ParamType::ALL)),
                "default": "a value of that type; a vector is [x, y, z]",
                "description": "optional text",
                "range": "optional [least, most]: what the preview's slider spans, not a limit",
                "follows": "optional: how the character moves, which sets the parameter by itself until something else does; one of `follows` below",
            }],
            "main": "the graph (see `graph`) of kind `main`",
            "subgraphs": [{
                "id": "text, unique among the sub-graphs: what a node's property names it by",
                "name": "text",
                "kind": format!("one of {}", words(GraphKind::ALL.into_iter().filter(|kind| *kind != GraphKind::Main))),
                "graph": "a graph (see `graph`) of that kind",
            }],
        },
        "graph": {
            "nodes": {
                "<id of the node, unique in the graph>": {
                    "node_type": "one of `nodes` below",
                    "position": "{\"x\": 0.0, \"y\": 0.0}: where the canvas shows it; 280 between columns and 160 between rows is readable",
                    "properties": "object: those of the node type. One that is left out of a new node has its default",
                    "inputs, outputs": "the pins. Leave both out of a new node: they are made from the node type and its properties, and which wires a pin has from `connections`. In a node that exists, leave them as they are and change only `properties` and `connections`",
                },
            },
            "connections": [{
                "source_node": "id of a node",
                "source_pin": "one of its outputs",
                "target_node": "id of a node of the same graph",
                "target_pin": "one of its inputs. An input takes one wire; an output feeds any number",
                "id, connection_type": "leave both out",
            }],
            "metadata, comments, zip_ties, custom_event_defs": "what the editor keeps with a graph; leave them out of a new one and as they are in one that exists",
        },
        "graph_kinds": kinds,
        "follows": follows,
        "state_machine": "In `main`, an `anim.state_machine` node names a sub-graph of kind `state_machine`. That one has an `sm.entry`, an `sm.state` for each state and an `sm.transition` for each way from one state to another. Wire the entry's `start` to the first state's `default`, the `leave` of the state a transition starts at to its `from`, and the `arrive` of the state it goes to to its `to`. Every state names a sub-graph of kind `state_pose`, every transition one of kind `transition_rule`; give each its own",
        "wires": "The types of both ends must be the same: nothing is converted by itself. A required input must have a wire. An optional one without a wire uses the property of the same name",
        "bone_mask": {
            "profile": "optional: name of a mask of the skeleton, used instead of the other fields",
            "branches": [{
                "bone": "id of a bone: it and the bones below it get the weight",
                "depth": "optional whole number: how many levels below",
                "weight": "number 0 to 1",
            }],
            "default_weight": "number 0 to 1, for all other bones",
        },
        "nodes": nodes,
        "example": example(),
        "example_says": "A character with two states, Idle and Walk, by its speed. It stands in place in both, because the example names no clip of a project. To play clips, set `skeleton` and give each state's sub-graph the graph `state_with_a_clip`",
        "state_with_a_clip": state_with_a_clip(&format!(
            "<id of an .{} file>",
            extension(pulsar_reflection::AnimationSequenceAssetKind::KIND)
        )),
        "unknown_fields": "A field this build does not know is kept at the top of the file, and refused anywhere else, as it would be lost",
    })
    .to_string()
}

fn extension(kind: &str) -> &'static str {
    extension_of(kind).unwrap_or_default()
}

fn describe_kind(kind: GraphKind) -> Value {
    let what = match kind {
        GraphKind::Main => "the whole pose of the character",
        GraphKind::Layer => "a part that `anim.layer` nodes run, as often as needed",
        GraphKind::StateMachine => "states and the ways between them",
        GraphKind::StatePose => "the pose of one state",
        GraphKind::TransitionRule => "when a transition may start",
    };
    json!({ "what": what, "has_exactly_one": kind.terminal() })
}

fn describe_motion(motion: Motion) -> String {
    let what = match motion {
        Motion::Speed => "speed over the ground, cm/s",
        Motion::Direction => {
            "way it goes, degrees from the way it faces: 90 to its right, -90 to its left"
        }
        Motion::Crouching => "whether it is crouched",
        Motion::Swimming => "whether it swims",
        Motion::Falling => "whether it is off the ground",
    };
    format!("{}: {what}", word(motion.ty()))
}

fn describe_node(def: &NodeDef) -> Value {
    let mut node = Map::new();
    node.insert("title".into(), json!(def.title));
    node.insert("what".into(), json!(def.doc));
    node.insert("graphs".into(), json!(words(def.graphs)));
    let pins = |pins: &[PinDef], input: bool| -> Map<String, Value> {
        pins.iter()
            .map(|pin| (pin.name.to_string(), json!(describe_pin(pin, input))))
            .collect()
    };
    let mut inputs = pins(def.inputs, true);
    let mut outputs = pins(def.outputs, false);
    match def.dynamic {
        DynamicPins::None => {}
        DynamicPins::PoseWeightPairs {
            count_prop,
            stem,
            weight_stem,
        } => {
            let pose = AnimPinType::Pose.type_name();
            inputs.insert(
                format!("{stem}_<i>"),
                json!(format!(
                    "{pose}, required: one for each i from 0 to `{count_prop}` - 1"
                )),
            );
            if let Some(weight) = weight_stem {
                let number = AnimPinType::Float.type_name();
                inputs.insert(
                    format!("{weight}_<i>"),
                    json!(format!("{number}, optional: the weight of `{stem}_<i>`")),
                );
            }
        }
        DynamicPins::GoalTransforms { list_prop } => {
            let target = AnimPinType::Transform.type_name();
            inputs.insert(
                "goal_<name>".into(),
                json!(format!(
                    "{target}, optional: one for each name in `{list_prop}`"
                )),
            );
        }
        DynamicPins::OutputOfParameter { param_prop } => {
            outputs.insert(
                "value".into(),
                json!(format!(
                    "The value; its type is that of the parameter `{param_prop}` names: {}",
                    ParamType::ALL
                        .map(|ty| format!("{} is {}", word(ty), ty.pin_type().type_name()))
                        .join(", ")
                )),
            );
        }
    }
    let properties: Map<String, Value> = def
        .props
        .iter()
        .map(|prop| (prop.name.to_string(), json!(describe_property(prop))))
        .collect();
    for (key, part) in [
        ("inputs", inputs),
        ("outputs", outputs),
        ("properties", properties),
    ] {
        if !part.is_empty() {
            node.insert(key.into(), Value::Object(part));
        }
    }
    if def.eval.needs_skeleton {
        node.insert("needs_skeleton".into(), json!(true));
    }
    Value::Object(node)
}

/// `what` after `facts`, when there is something to say.
fn with_doc(facts: String, what: &str) -> String {
    if what.is_empty() {
        facts
    } else {
        format!("{facts}. {what}")
    }
}

fn describe_pin(pin: &PinDef, input: bool) -> String {
    let facts = match (input, pin.required) {
        (true, true) => format!("{}, required", pin.ty.type_name()),
        (true, false) => format!("{}, optional", pin.ty.type_name()),
        (false, _) => pin.ty.type_name().to_string(),
    };
    with_doc(facts, pin.doc)
}

fn describe_property(prop: &PropDef) -> String {
    let kind = match prop.kind {
        PropKind::Float { min, max } => format!("number {min} to {max}"),
        PropKind::Int { min, max } => format!("whole number {min} to {max}"),
        PropKind::Bool => "true or false".into(),
        PropKind::Text => "text".into(),
        PropKind::Enum(options) => format!("one of {}", options.join(", ")),
        PropKind::Bone => "id of a bone of the skeleton".into(),
        PropKind::Curve => "name of an animation curve".into(),
        PropKind::Parameter(_) => "name of a parameter of this file".into(),
        PropKind::Slot => "name of a slot: letters, digits and _".into(),
        PropKind::CachedPose => "name of a cached pose".into(),
        PropKind::SyncGroup => "name of a sync group".into(),
        PropKind::Asset(kind) => format!("id (UUID) of an .{} file", extension(kind)),
        PropKind::SubGraph(kind) => format!("id of a sub-graph of kind {}", word(kind)),
        PropKind::BoneMask => "array of bone masks (see `bone_mask`)".into(),
        PropKind::BoneList => "array of bone ids".into(),
        PropKind::NameList => "array of different names: letters, digits and _".into(),
        PropKind::Vector => "[x, y, z]".into(),
    };
    let facts = if prop.required {
        format!("{kind}, required")
    } else if prop.default.is_empty() {
        format!("{kind}, none by default")
    } else {
        format!("{kind}, {} by default", prop.default)
    };
    with_doc(facts, prop.doc)
}

/// A node as a writer gives it: no pins, only the properties that matter.
fn short_node(ty: &str, x: f32, y: f32, properties: Value) -> Value {
    json!({ "node_type": ty, "position": { "x": x, "y": y }, "properties": properties })
}

fn short_wire(from: &str, out: &str, to: &str, into: &str) -> Value {
    json!({ "source_node": from, "source_pin": out, "target_node": to, "target_pin": into })
}

/// The graph of a state that plays the clip `sequence`.
fn state_with_a_clip(sequence: &str) -> Value {
    json!({
        "nodes": {
            "clip": short_node("anim.sequence_player", 0.0, 0.0, json!({ "sequence": sequence, "looping": "loop" })),
            "result": short_node("anim.state_result", 280.0, 0.0, json!({})),
        },
        "connections": [short_wire("clip", "pose", "result", "pose")],
    })
}

/// A whole graph with two states that needs no other file.
fn example() -> Value {
    let state = |name: &str, pose: &str, y: f32| {
        let properties = json!({ "name": name, "pose_graph": pose });
        short_node("sm.state", 280.0, y, properties)
    };
    let transition = |rule: &str, y: f32| {
        let properties = json!({ "rule": rule, "duration": 0.25 });
        short_node("sm.transition", 560.0, y, properties)
    };
    let pose = |id: &str, name: &str| {
        json!({
            "id": id, "name": name, "kind": GraphKind::StatePose,
            "graph": {
                "nodes": {
                    "still": short_node("anim.layer", 0.0, 0.0, json!({ "layer": "stand" })),
                    "result": short_node("anim.state_result", 280.0, 0.0, json!({})),
                },
                "connections": [short_wire("still", "pose", "result", "pose")],
            },
        })
    };
    let rule = |id: &str, name: &str, op: &str, speed: f32| {
        json!({
            "id": id, "name": name, "kind": GraphKind::TransitionRule,
            "graph": {
                "nodes": {
                    "speed": short_node("anim.get_parameter", 0.0, 0.0, json!({ "parameter": "Speed" })),
                    "compare": short_node("math.compare", 280.0, 0.0, json!({ "op": op, "b": speed })),
                    "result": short_node("rule.result", 560.0, 0.0, json!({})),
                },
                "connections": [
                    short_wire("speed", "value", "compare", "a"),
                    short_wire("compare", "result", "result", "can_enter"),
                ],
            },
        })
    };
    json!({
        "version": ANIM_GRAPH_VERSION,
        "id": "3d1f0a52-7c64-4e0b-9a58-1b6f2c9d7e10",
        "name": "Two States",
        "parameters": [{
            "id": "speed",
            "name": "Speed",
            "type": ParamType::Float,
            "default": 0.0,
            "range": [0.0, 600.0],
            "follows": Motion::Speed,
        }],
        "main": {
            "nodes": {
                "states": short_node("anim.state_machine", 0.0, 0.0, json!({ "machine": "moves" })),
                "output": short_node("anim.output_pose", 280.0, 0.0, json!({})),
            },
            "connections": [short_wire("states", "pose", "output", "pose")],
        },
        "subgraphs": [
            {
                "id": "moves", "name": "Moves", "kind": GraphKind::StateMachine,
                "graph": {
                    "nodes": {
                        "entry": short_node("sm.entry", 0.0, 0.0, json!({})),
                        "idle": state("Idle", "idle_pose", 0.0),
                        "walk": state("Walk", "walk_pose", 320.0),
                        "idle_to_walk": transition("starts", 80.0),
                        "walk_to_idle": transition("stops", 240.0),
                    },
                    "connections": [
                        short_wire("entry", "start", "idle", "default"),
                        short_wire("idle", "leave", "idle_to_walk", "from"),
                        short_wire("walk", "arrive", "idle_to_walk", "to"),
                        short_wire("walk", "leave", "walk_to_idle", "from"),
                        short_wire("idle", "arrive", "walk_to_idle", "to"),
                    ],
                },
            },
            pose("idle_pose", "Idle"),
            pose("walk_pose", "Walk"),
            rule("starts", "Starts to walk", "gt", 10.0),
            rule("stops", "Stops", "lt", 5.0),
            {
                "id": "stand", "name": "Stand", "kind": GraphKind::Layer,
                "graph": {
                    "nodes": {
                        "input": short_node("anim.layer_input", 0.0, 0.0, json!({})),
                        "output": short_node("anim.layer_output", 280.0, 0.0, json!({})),
                    },
                    "connections": [short_wire("input", "pose", "output", "pose")],
                },
            },
        ],
    })
}
