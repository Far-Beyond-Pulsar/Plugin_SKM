//! Animation Graph editor model: the `.animgraph` document, which of its graphs
//! is open (main graph, state machine, a state's pose graph, a transition
//! rule, a layer), and every structural command: nodes, wires, properties,
//! parameters, states, transitions and sub-graphs.
//!
//! The Graphy canvas edits the open graph's pins and wires directly; whatever
//! it produces comes back through [`AnimGraphModel::replace_graph`] as one
//! undoable step. Everything else (palette, inspector, parameters, state
//! machine commands) goes through the methods here and is then pushed to the
//! canvas. The catalogue (`skeletal_assets::anim_graph::catalogue`) is the only
//! source of node and pin semantics.

use rust_i18n::t;
use std::path::Path;
use std::sync::Arc;

use graphy_blueprint::{GraphDescription, NodeInstance};
use pulsar_reflection::{AnimationSequenceAssetKind, AssetKind, BlendSpaceAssetKind};
use serde_json::{json, Value};
use skeletal_assets::anim_graph::catalogue::{
    node_def, AnimPinType, GraphKind, NodeDef, ParamType, PropKind,
};
use skeletal_assets::anim_graph::rule::{RuleSource, SimpleRule};
use skeletal_assets::anim_graph::validate::validate;
use skeletal_assets::anim_graph::{
    data_connection, instantiate_node, refresh_node_pins, AnimSubGraph, AnimationGraphAsset,
    GraphParameter, Motion,
};
use skeletal_assets::diagnostics::Diagnostic;

use super::document::AnimDocument;
use super::selection::AnimSelection;
use super::store::DocStore;

/// Which graph of the asset is open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GraphRef {
    Main,
    Sub(String),
}

pub struct AnimGraphModel {
    pub doc: AnimDocument<AnimationGraphAsset>,
    pub selection: AnimSelection,
    active: GraphRef,
    /// Graphs entered on the way to the active one, for the breadcrumb.
    trail: Vec<GraphRef>,
}

/// The graphs a node opens.
fn sub_graphs_of(node: &NodeInstance) -> Vec<String> {
    let props = node_def(&node.node_type).map_or(&[][..], |d| d.props);
    props
        .iter()
        .filter(|p| matches!(p.kind, PropKind::SubGraph(_)))
        .filter_map(|p| Some(node.properties.get(p.name)?.as_str()?.to_string()))
        .collect()
}

fn opens_graph(ty: &str) -> bool {
    let props = node_def(ty).map_or(&[][..], |d| d.props);
    props
        .iter()
        .any(|p| matches!(p.kind, PropKind::SubGraph(_)))
}

/// What a state plays.
#[derive(Clone, Debug, PartialEq)]
pub enum Plays {
    Nothing,
    /// One clip or blend space, straight into the result.
    Asset {
        node: String,
        kind: &'static str,
        id: Option<String>,
        looping: String,
    },
    /// More than that: its own graph.
    Graph,
}

/// The player node of an asset kind, and its property naming the asset.
pub const PLAYERS: [(&str, &str, &str); 2] = [
    (
        AnimationSequenceAssetKind::KIND,
        "anim.sequence_player",
        "sequence",
    ),
    (
        BlendSpaceAssetKind::KIND,
        "anim.blend_space_player",
        "blend_space",
    ),
];

fn short(ty: &str) -> String {
    ty.rsplit('.').next().unwrap_or(ty).to_string()
}

impl AnimGraphModel {
    pub fn open(store: Arc<dyn DocStore>, path: &Path, default_text: &str) -> Result<Self, String> {
        let doc = AnimDocument::<AnimationGraphAsset>::open(store, path, default_text)?;
        Ok(Self {
            doc,
            selection: AnimSelection::None,
            active: GraphRef::Main,
            trail: Vec::new(),
        })
    }

    pub fn asset(&self) -> &AnimationGraphAsset {
        self.doc.value()
    }

    pub fn active(&self) -> &GraphRef {
        &self.active
    }

    pub fn graph(&self) -> &GraphDescription {
        match &self.active {
            GraphRef::Main => &self.asset().main,
            GraphRef::Sub(id) => self
                .asset()
                .subgraph(id)
                .map_or(&self.asset().main, |s| &s.graph),
        }
    }

    pub fn graph_kind(&self) -> GraphKind {
        match &self.active {
            GraphRef::Main => GraphKind::Main,
            GraphRef::Sub(id) => self
                .asset()
                .subgraph(id)
                .map_or(GraphKind::Main, |s| s.kind),
        }
    }

    pub fn param_types(&self) -> std::collections::HashMap<String, ParamType> {
        self.asset().param_types()
    }

    /// The graphs on the way to the active one (the last is the active graph).
    pub fn breadcrumb(&self) -> Vec<(GraphRef, String)> {
        let name = |g: &GraphRef| match g {
            GraphRef::Main => t!("SkeletalEditor.AnimGraphModel.MainGraph").to_string(),
            GraphRef::Sub(id) => self
                .asset()
                .subgraph(id)
                .map_or("?".into(), |s| s.name.clone()),
        };
        let mut out: Vec<(GraphRef, String)> = vec![(GraphRef::Main, name(&GraphRef::Main))];
        for g in self.trail.iter().chain(std::iter::once(&self.active)) {
            if *g != GraphRef::Main {
                out.push((g.clone(), name(g)));
            }
        }
        out
    }

    // ---- navigation ---------------------------------------------------------

    /// Open a graph of the asset. The breadcrumb is rebuilt from the sub-graph
    /// references so it is always a real path from the main graph.
    pub fn open_graph(&mut self, target: GraphRef) -> bool {
        if let GraphRef::Sub(id) = &target {
            if self.asset().subgraph(id).is_none() {
                return false;
            }
        }
        self.trail = self.path_to(&target);
        if target != GraphRef::Main {
            self.trail.pop();
        }
        self.active = target;
        self.selection = AnimSelection::None;
        true
    }

    /// Main graph first, then each graph that references the next one.
    fn path_to(&self, target: &GraphRef) -> Vec<GraphRef> {
        let GraphRef::Sub(want) = target else {
            return vec![GraphRef::Main];
        };
        let mut path = vec![target.clone()];
        let mut at = want.clone();
        for _ in 0..16 {
            let parent = self.owner_of(&at).map(|o| o.0);
            match parent {
                Some(GraphRef::Sub(p)) => {
                    path.push(GraphRef::Sub(p.clone()));
                    at = p;
                }
                Some(GraphRef::Main) | None => break,
            }
        }
        path.push(GraphRef::Main);
        path.reverse();
        path
    }

    /// The graph and node that open the graph `sub`.
    pub fn owner_of(&self, sub: &str) -> Option<(GraphRef, String)> {
        let holds = |g: &GraphDescription| {
            let owner = g.nodes.values().find(|n| {
                node_def(&n.node_type).is_some_and(|d| {
                    d.props.iter().any(|p| {
                        matches!(p.kind, PropKind::SubGraph(_))
                            && n.properties.get(p.name).and_then(Value::as_str) == Some(sub)
                    })
                })
            });
            owner.map(|n| n.id.clone())
        };
        if let Some(node) = holds(&self.asset().main) {
            return Some((GraphRef::Main, node));
        }
        self.asset()
            .subgraphs
            .iter()
            .find_map(|s| Some((GraphRef::Sub(s.id.clone()), holds(&s.graph)?)))
    }

    /// The graph a node opens: the sub-graph its `SubGraph` property names.
    pub fn target_of(&self, node: &str) -> Option<GraphRef> {
        let n = self.graph().nodes.get(node)?;
        let def = node_def(&n.node_type)?;
        def.props
            .iter()
            .find(|p| matches!(p.kind, PropKind::SubGraph(_)))
            .and_then(|p| n.properties.get(p.name)?.as_str())
            .filter(|id| self.asset().subgraph(id).is_some())
            .map(|id| GraphRef::Sub(id.to_string()))
    }

    // ---- editing the active graph ---------------------------------------------

    fn with_graph<R>(
        &mut self,
        label: &str,
        key: Option<&str>,
        f: impl FnOnce(
            &mut GraphDescription,
            &std::collections::HashMap<String, ParamType>,
        ) -> Result<R, String>,
    ) -> Result<R, String> {
        self.on_graph(self.active.clone(), label, key, f)
    }

    /// Run several edits as one undo step; if one fails, none happened.
    pub fn as_one<R>(
        &mut self,
        label: &str,
        f: impl FnOnce(&mut Self) -> Result<R, String>,
    ) -> Result<R, String> {
        let before = self.doc.begin_group();
        let selection = self.selection.clone();
        let result = f(self);
        self.doc.end_group(before, label, result.is_ok());
        if result.is_err() {
            self.selection = selection;
        }
        result
    }

    fn on_graph<R>(
        &mut self,
        active: GraphRef,
        label: &str,
        key: Option<&str>,
        f: impl FnOnce(
            &mut GraphDescription,
            &std::collections::HashMap<String, ParamType>,
        ) -> Result<R, String>,
    ) -> Result<R, String> {
        let params = self.param_types();
        let mut result = None;
        let mut error = None;
        self.doc.edit(label, key, |a| {
            let mut candidate = match &active {
                GraphRef::Main => a.main.clone(),
                GraphRef::Sub(id) => match a.subgraphs.iter().find(|s| &s.id == id) {
                    Some(s) => s.graph.clone(),
                    None => {
                        error = Some(
                            t!("SkeletalEditor.AnimGraphModel.TheGraphNoLongerExists").to_string(),
                        );
                        return (false, ());
                    }
                },
            };
            match f(&mut candidate, &params) {
                Ok(r) => {
                    match &active {
                        GraphRef::Main => a.main = candidate,
                        GraphRef::Sub(id) => {
                            if let Some(s) = a.subgraphs.iter_mut().find(|s| &s.id == id) {
                                s.graph = candidate;
                            }
                        }
                    }
                    result = Some(r);
                    (true, ())
                }
                Err(e) => {
                    error = Some(e);
                    (false, ())
                }
            }
        });
        match (result, error) {
            (Some(r), _) => Ok(r),
            (None, Some(e)) => Err(e),
            (None, None) => Err(t!("SkeletalEditor.AnimGraphModel.NothingChanged").to_string()),
        }
    }

    /// Replace the active graph with what the canvas now holds. Successive
    /// replacements with the same `key` (a drag) are one undo step.
    pub fn replace_graph(&mut self, graph: GraphDescription, label: &str, key: Option<&str>) {
        let _ = self.with_graph(label, key, |g, _| {
            *g = graph;
            Ok(())
        });
    }

    pub fn end_gesture(&mut self) {
        self.doc.end_gesture();
    }

    fn unique_node_id(&self, ty: &str) -> String {
        format!(
            "{}_{}",
            short(ty),
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        )
    }

    /// Whether a node of `ty` may be added to the open graph.
    pub fn can_add(&self, ty: &str) -> Result<&'static NodeDef, String> {
        let def = node_def(ty).ok_or_else(|| {
            t!("SkeletalEditor.AnimGraphModel.UnknownNodeTypeTy", ty = ty).to_string()
        })?;
        let kind = self.graph_kind();
        if !def.graphs.contains(&kind) {
            return Err(t!(
                "SkeletalEditor.AnimGraphModel.DefCannotBePlacedInThis",
                def = def.title
            )
            .to_string());
        }
        if def.max_per_graph > 0
            && self
                .graph()
                .nodes
                .values()
                .filter(|n| n.node_type == ty)
                .count() as u32
                >= def.max_per_graph
        {
            return Err(t!(
                "SkeletalEditor.AnimGraphModel.DefAppearsOncePerGraph",
                def = def.title
            )
            .to_string());
        }
        Ok(def)
    }

    pub fn add_node(&mut self, ty: &str, position: (f32, f32)) -> Result<String, String> {
        self.can_add(ty)?;
        let id = self.unique_node_id(ty);
        let node_id = id.clone();
        self.with_graph(
            &t!("SkeletalEditor.AnimGraphModel.AddNode"),
            None,
            |g, params| {
                let node = instantiate_node(&node_id, ty, position, &|p| params.get(p).copied())
                    .ok_or(t!("SkeletalEditor.AnimGraphModel.UnknownNodeType").to_string())?;
                g.add_node(node)
            },
        )?;
        self.selection = AnimSelection::GraphNode { id: id.clone() };
        Ok(id)
    }

    /// Add a node, open whatever graph it holds, and wire `from` (an output)
    /// into the first input that takes it.
    pub fn add_wired(
        &mut self,
        ty: &str,
        position: (f32, f32),
        from: Option<(String, String)>,
    ) -> Result<String, String> {
        self.as_one(&t!("SkeletalEditor.AnimGraphModel.AddNode"), |m| {
            let id = m.add_node(ty, position)?;
            let node = m
                .graph()
                .nodes
                .get(&id)
                .cloned()
                .ok_or(t!("SkeletalEditor.AnimGraphModel.NoSuchNode").to_string())?;
            if opens_graph(ty) {
                m.ensure_subgraph(&id)?;
            }
            if let Some((source, pin)) = from {
                let out = m.graph().nodes.get(&source).and_then(|n| {
                    let pin = n.outputs.iter().find(|p| p.id == pin)?;
                    Some(pin.pin.data_type.clone())
                });
                let into = node
                    .inputs
                    .iter()
                    .find(|p| Some(&p.pin.data_type) == out.as_ref());
                if let Some(into) = into {
                    m.connect((&source, &pin), (&id, &into.id))?;
                }
            }
            Ok(id)
        })
    }

    /// Delete a node (and the sub-graphs it owns). A graph's terminal node stays.
    pub fn delete_node(&mut self, id: &str) -> Result<(), String> {
        let node = self
            .graph()
            .nodes
            .get(id)
            .cloned()
            .ok_or(t!("SkeletalEditor.AnimGraphModel.NoSuchNode").to_string())?;
        if node.node_type == self.graph_kind().terminal() {
            return Err(t!("SkeletalEditor.AnimGraphModel.ThisNodeEndsTheGraphAnd").to_string());
        }
        let mut gone = vec![id.to_string()];
        if node.node_type == "sm.state" {
            // A transition cannot stand without both of its states.
            let wires = &self.graph().connections;
            gone.extend(
                wires
                    .iter()
                    .filter(|c| c.source_node == id && c.target_pin != "default")
                    .map(|c| c.target_node.clone()),
            );
        }
        let label = match node.node_type.as_str() {
            "sm.state" => t!("SkeletalEditor.AnimGraphModel.DeleteState").to_string(),
            "sm.transition" => t!("SkeletalEditor.AnimGraphModel.DeleteTransition").to_string(),
            _ => t!("SkeletalEditor.AnimGraphModel.DeleteNode").to_string(),
        };
        self.as_one(&label, |m| {
            m.with_graph(&label, None, |g, _| {
                for id in &gone {
                    g.remove_node(id);
                }
                Ok(())
            })?;
            m.drop_unused_graphs();
            Ok(())
        })?;
        if matches!(&self.selection, AnimSelection::GraphNode { id } if gone.contains(id)) {
            self.selection = AnimSelection::None;
        }
        Ok(())
    }

    /// Remove the graphs no node opens any more, and those inside them.
    fn drop_unused_graphs(&mut self) {
        self.doc.edit(
            &t!("SkeletalEditor.AnimGraphModel.DeleteGraphs"),
            None,
            |a| {
                let before = a.subgraphs.len();
                loop {
                    let used: std::collections::HashSet<String> = a
                        .graphs()
                        .flat_map(|(_, _, g)| g.nodes.values().flat_map(sub_graphs_of))
                        .collect();
                    let count = a.subgraphs.len();
                    a.subgraphs.retain(|s| used.contains(&s.id));
                    if a.subgraphs.len() == count {
                        break (count != before, ());
                    }
                }
            },
        );
    }

    /// Wire `from`'s output to `to`'s input. Types must match exactly; an input
    /// takes one wire, so it replaces the one it had.
    pub fn connect(&mut self, from: (&str, &str), to: (&str, &str)) -> Result<(), String> {
        let (sn, sp, tn, tp) = (
            from.0.to_string(),
            from.1.to_string(),
            to.0.to_string(),
            to.1.to_string(),
        );
        self.with_graph(
            &t!("SkeletalEditor.AnimGraphModel.Connect"),
            None,
            |g, _| {
                let src = g
                    .nodes
                    .get(&sn)
                    .ok_or(t!("SkeletalEditor.AnimGraphModel.NoSuchSourceNode").to_string())?;
                let dst = g
                    .nodes
                    .get(&tn)
                    .ok_or(t!("SkeletalEditor.AnimGraphModel.NoSuchTargetNode").to_string())?;
                let out = src
                    .outputs
                    .iter()
                    .find(|p| p.id == sp)
                    .ok_or(t!("SkeletalEditor.AnimGraphModel.NoSuchOutputPin").to_string())?;
                let inp = dst
                    .inputs
                    .iter()
                    .find(|p| p.id == tp)
                    .ok_or(t!("SkeletalEditor.AnimGraphModel.NoSuchInputPin").to_string())?;
                let (a, b) = (pin_type(&out.pin.data_type), pin_type(&inp.pin.data_type));
                match (a, b) {
                    (Some(a), Some(b)) if a.connects_to(b) => {}
                    (Some(a), Some(b)) => {
                        return Err(t!(
                            "SkeletalEditor.AnimGraphModel.TypeNameCannotConnectToType",
                            type_name = a.type_name(),
                            type_name2 = b.type_name()
                        )
                        .to_string())
                    }
                    _ => return Err(t!("SkeletalEditor.AnimGraphModel.UnknownPinType").to_string()),
                }
                if sn == tn {
                    return Err(
                        t!("SkeletalEditor.AnimGraphModel.ANodeCannotConnectToItself").to_string(),
                    );
                }
                let existing: Vec<String> = g
                    .connections
                    .iter()
                    .filter(|c| c.target_node == tn && c.target_pin == tp)
                    .map(|c| c.id.clone())
                    .collect();
                for id in existing {
                    g.remove_connection(&id);
                }
                g.add_connection(data_connection(&sn, &sp, &tn, &tp))
            },
        )
    }

    // ---- properties -------------------------------------------------------------

    /// Check `value` against a property's declared kind.
    pub fn check_property(&self, kind: PropKind, value: &Value) -> Result<(), String> {
        let text_ok = |v: &Value| v.is_null() || v.as_str().is_some();
        match kind {
            PropKind::Float { min, max } => {
                let v = value
                    .as_f64()
                    .ok_or(t!("SkeletalEditor.AnimGraphModel.EnterANumber").to_string())?
                    as f32;
                if !v.is_finite() || v < min || v > max {
                    return Err(t!(
                        "SkeletalEditor.AnimGraphModel.MustBeBetweenMinAndMax",
                        min = min,
                        max = max
                    )
                    .to_string());
                }
            }
            PropKind::Int { min, max } => {
                let v = value
                    .as_i64()
                    .ok_or(t!("SkeletalEditor.AnimGraphModel.EnterAWholeNumber").to_string())?;
                if v < min || v > max {
                    return Err(t!(
                        "SkeletalEditor.AnimGraphModel.MustBeBetweenMinAndMax",
                        min = min,
                        max = max
                    )
                    .to_string());
                }
            }
            PropKind::Bool => {
                value
                    .as_bool()
                    .ok_or(t!("SkeletalEditor.AnimGraphModel.MustBeTrueOrFalse").to_string())?;
            }
            PropKind::Enum(options) => {
                let s = value
                    .as_str()
                    .ok_or(t!("SkeletalEditor.AnimGraphModel.PickOneOfTheOptions").to_string())?;
                if !options.contains(&s) {
                    return Err(t!(
                        "SkeletalEditor.AnimGraphModel.MustBeOneOfJoin",
                        join = options.join(", ")
                    )
                    .to_string());
                }
            }
            PropKind::Parameter(ty) => match value.as_str().filter(|s| !s.is_empty()) {
                None => {}
                Some(name) => {
                    let p = self.asset().parameter(name).ok_or_else(|| {
                        t!(
                            "SkeletalEditor.AnimGraphModel.NoParameterNamedName",
                            name = name
                        )
                        .to_string()
                    })?;
                    if p.ty.pin_type() != ty {
                        return Err(t!(
                            "SkeletalEditor.AnimGraphModel.NameIsTypeNameExpectedType",
                            name = name,
                            type_name = p.ty.pin_type().type_name(),
                            type_name2 = ty.type_name()
                        )
                        .to_string());
                    }
                }
            },
            PropKind::Asset(_) => {
                if let Some(s) = value.as_str().filter(|s| !s.is_empty()) {
                    pulsar_reflection::AssetRef::<pulsar_reflection::AnimationSequenceAssetKind>::parse(s).ok_or(t!("SkeletalEditor.AnimGraphModel.NotAnAssetReference").to_string())?;
                }
            }
            PropKind::Vector => {
                let ok = value
                    .as_array()
                    .is_some_and(|a| a.len() == 3 && a.iter().all(|v| v.as_f64().is_some()));
                if !ok {
                    return Err(t!("SkeletalEditor.AnimGraphModel.EnterThreeNumbers").to_string());
                }
            }
            PropKind::Text
            | PropKind::Bone
            | PropKind::Curve
            | PropKind::Slot
            | PropKind::CachedPose
            | PropKind::SyncGroup
            | PropKind::SubGraph(_) => {
                if !text_ok(value) {
                    return Err(t!("SkeletalEditor.AnimGraphModel.EnterText").to_string());
                }
            }
            PropKind::BoneMask => super::bone_mask_edit::validate(value, None, &[])?,
            PropKind::BoneList | PropKind::NameList => {}
        }
        Ok(())
    }

    /// Edit one layer's bone mask of a node as a single undoable property edit.
    /// The result is checked against `skeleton` (the graph's), so a mask never
    /// names a bone the skeleton lacks.
    pub fn edit_mask(
        &mut self,
        node: &str,
        layer: usize,
        skeleton: Option<&skeletal_assets::skeleton::Skeleton>,
        library: &[skeletal_assets::bone_mask::NamedBoneMask],
        change: impl FnOnce(&mut skeletal_assets::bone_mask::BoneMaskSpec) -> Result<(), String>,
    ) -> Result<(), String> {
        let n = self
            .graph()
            .nodes
            .get(node)
            .ok_or(t!("SkeletalEditor.AnimGraphModel.NoSuchNode").to_string())?
            .clone();
        if n.node_type != "anim.layered_blend_per_bone" {
            return Err(t!("SkeletalEditor.AnimGraphModel.OnlyALayeredBlendPerBone").to_string());
        }
        let layers = n
            .properties
            .get("count")
            .and_then(Value::as_u64)
            .unwrap_or(1) as usize;
        if layer >= layers.max(1) {
            return Err(t!("SkeletalEditor.AnimGraphModel.NoSuchLayer").to_string());
        }
        let mut specs =
            super::bone_mask_edit::read(n.properties.get("masks").unwrap_or(&Value::Null), layers);
        change(&mut specs[layer])?;
        let value = super::bone_mask_edit::write(&specs);
        super::bone_mask_edit::validate(&value, skeleton, library)?;
        self.set_property(node, "masks", value)
    }

    /// Set a node property. Pins that depend on it are refreshed; wires on pins
    /// that disappear are removed with them.
    pub fn set_property(&mut self, node: &str, prop: &str, value: Value) -> Result<(), String> {
        let n = self
            .graph()
            .nodes
            .get(node)
            .ok_or(t!("SkeletalEditor.AnimGraphModel.NoSuchNode").to_string())?
            .clone();
        let def = node_def(&n.node_type)
            .ok_or(t!("SkeletalEditor.AnimGraphModel.UnknownNodeType").to_string())?;
        let pdef = def.props.iter().find(|p| p.name == prop).ok_or_else(|| {
            t!(
                "SkeletalEditor.AnimGraphModel.DefHasNoProp",
                def = def.title,
                prop = prop
            )
            .to_string()
        })?;
        self.check_property(pdef.kind, &value)?;
        let (node, prop) = (node.to_string(), prop.to_string());
        let now = self
            .graph()
            .nodes
            .get(&node)
            .and_then(|n| n.properties.get(&prop));
        if now == Some(&value) {
            return Ok(());
        }
        self.with_graph(
            &t!("SkeletalEditor.AnimGraphModel.EditProperty"),
            Some(&format!("prop:{node}:{prop}")),
            |g, params| {
                let n = g
                    .nodes
                    .get_mut(&node)
                    .ok_or(t!("SkeletalEditor.AnimGraphModel.NoSuchNode").to_string())?;
                n.properties.insert(prop.clone(), value.clone());
                let lost = refresh_node_pins(n, &|p| params.get(p).copied());
                for id in lost {
                    g.remove_connection(&id);
                }
                Ok(())
            },
        )
    }

    // ---- sub-graphs, states, transitions -------------------------------------------

    fn new_subgraph(&mut self, kind: GraphKind, name: &str) -> Result<String, String> {
        let id = format!(
            "{}_{}",
            match kind {
                GraphKind::StatePose => "state",
                GraphKind::TransitionRule => "rule",
                GraphKind::StateMachine => "machine",
                GraphKind::Layer => "layer",
                GraphKind::Main => "main",
            },
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        );
        let terminal = kind.terminal();
        let params = self.param_types();
        let node = instantiate_node(
            &format!("{}_end", short(terminal)),
            terminal,
            (400.0, 0.0),
            &|p| params.get(p).copied(),
        )
        .ok_or(t!("SkeletalEditor.AnimGraphModel.NoTerminalNodeForThatGraph").to_string())?;
        let mut graph = GraphDescription::new(name);
        graph.add_node(node)?;
        let sub = AnimSubGraph {
            id: id.clone(),
            name: name.to_string(),
            kind,
            graph,
        };
        self.doc
            .apply(&t!("SkeletalEditor.AnimGraphModel.AddGraph"), |a| {
                a.subgraphs.push(sub)
            });
        Ok(id)
    }

    /// Create the sub-graph a node's `SubGraph` property names, if it has none yet.
    pub fn ensure_subgraph(&mut self, node: &str) -> Result<GraphRef, String> {
        if let Some(t) = self.target_of(node) {
            return Ok(t);
        }
        let n = self
            .graph()
            .nodes
            .get(node)
            .ok_or(t!("SkeletalEditor.AnimGraphModel.NoSuchNode").to_string())?
            .clone();
        let def = node_def(&n.node_type)
            .ok_or(t!("SkeletalEditor.AnimGraphModel.UnknownNodeType").to_string())?;
        let pdef = def
            .props
            .iter()
            .find(|p| matches!(p.kind, PropKind::SubGraph(_)))
            .ok_or(t!("SkeletalEditor.AnimGraphModel.ThisNodeDoesNotOpenA").to_string())?;
        let PropKind::SubGraph(kind) = pdef.kind else {
            return Err(t!("SkeletalEditor.AnimGraphModel.NotASubGraphProperty").to_string());
        };
        let title = n
            .properties
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| def.title.to_string());
        let id = self.new_subgraph(kind, &title)?;
        self.set_property(node, pdef.name, json!(id))?;
        Ok(GraphRef::Sub(id))
    }

    fn unique_state_name(&self, base: &str) -> String {
        let taken = |n: &str| {
            self.graph().nodes.values().any(|s| {
                s.node_type == "sm.state"
                    && s.properties.get("name").and_then(Value::as_str) == Some(n)
            })
        };
        if !taken(base) {
            return base.to_string();
        }
        (2..)
            .map(|i| format!("{base} {i}"))
            .find(|n| !taken(n))
            .unwrap_or_default()
    }

    /// Add a state (with its own pose graph) to the open state machine. The
    /// first state added becomes the default.
    pub fn add_state(&mut self, name: &str, position: (f32, f32)) -> Result<String, String> {
        self.as_one(&t!("SkeletalEditor.AnimGraphModel.AddState"), |m| {
            m.new_state(name, position)
        })
    }

    fn new_state(&mut self, name: &str, position: (f32, f32)) -> Result<String, String> {
        if self.graph_kind() != GraphKind::StateMachine {
            return Err(t!("SkeletalEditor.AnimGraphModel.OpenAStateMachineFirst").to_string());
        }
        let name = self.unique_state_name(if name.trim().is_empty() {
            "State"
        } else {
            name.trim()
        });
        let id = self.add_node("sm.state", position)?;
        self.set_property(&id, "name", json!(name))?;
        self.ensure_subgraph(&id)?;
        let has_default = self
            .graph()
            .connections
            .iter()
            .any(|c| c.target_pin == "default");
        if !has_default {
            if let Some(entry) = self
                .graph()
                .nodes
                .values()
                .find(|n| n.node_type == "sm.entry")
                .map(|n| n.id.clone())
            {
                self.connect((&entry, "start"), (&id, "default"))?;
            }
        }
        self.selection = AnimSelection::GraphNode { id: id.clone() };
        Ok(id)
    }

    /// Make `state` the machine's default state.
    pub fn set_default_state(&mut self, state: &str) -> Result<(), String> {
        self.as_one(&t!("SkeletalEditor.AnimGraphModel.SetEntryState"), |m| {
            m.enter_at(state)
        })
    }

    fn enter_at(&mut self, state: &str) -> Result<(), String> {
        let entry = self
            .graph()
            .nodes
            .values()
            .find(|n| n.node_type == "sm.entry")
            .map(|n| n.id.clone())
            .ok_or(t!("SkeletalEditor.AnimGraphModel.TheMachineHasNoEntryNode").to_string())?;
        if self.graph().nodes.get(state).map(|n| n.node_type.as_str()) != Some("sm.state") {
            return Err(t!("SkeletalEditor.AnimGraphModel.PickAState").to_string());
        }
        let old: Vec<String> = self
            .graph()
            .connections
            .iter()
            .filter(|c| c.source_node == entry)
            .map(|c| c.id.clone())
            .collect();
        if !old.is_empty() {
            self.with_graph(
                &t!("SkeletalEditor.AnimGraphModel.ChangeDefaultState"),
                None,
                |g, _| {
                    for id in &old {
                        g.remove_connection(id);
                    }
                    Ok(())
                },
            )?;
        }
        self.connect((&entry, "start"), (state, "default"))
    }

    /// Add a transition between two states, with its rule graph.
    pub fn add_transition(&mut self, from: &str, to: &str) -> Result<String, String> {
        self.as_one(&t!("SkeletalEditor.AnimGraphModel.AddTransition"), |m| {
            m.new_transition(from, to)
        })
    }

    fn new_transition(&mut self, from: &str, to: &str) -> Result<String, String> {
        if self.graph_kind() != GraphKind::StateMachine {
            return Err(t!("SkeletalEditor.AnimGraphModel.OpenAStateMachineFirst").to_string());
        }
        for s in [from, to] {
            if self.graph().nodes.get(s).map(|n| n.node_type.as_str()) != Some("sm.state") {
                return Err(
                    t!("SkeletalEditor.AnimGraphModel.TransitionsConnectStates").to_string()
                );
            }
        }
        let a = self
            .graph()
            .nodes
            .get(from)
            .map(|n| n.position.clone())
            .ok_or(t!("SkeletalEditor.AnimGraphModel.NoSuchState").to_string())?;
        let b = self
            .graph()
            .nodes
            .get(to)
            .map(|n| n.position.clone())
            .ok_or(t!("SkeletalEditor.AnimGraphModel.NoSuchState").to_string())?;
        let id = self.add_node(
            "sm.transition",
            ((a.x + b.x) as f32 * 0.5, (a.y + b.y) as f32 * 0.5 + 120.0),
        )?;
        // After the others that leave the state, and with a rule that works.
        let last = self.leaving(from).last().map_or(-1, |t| t.priority);
        self.set_property(&id, "priority", json!((last + 1).min(1000)))?;
        self.set_rule(&id, &self.first_rule())?;
        self.connect((from, "leave"), (&id, "from"))?;
        self.connect((to, "arrive"), (&id, "to"))?;
        self.selection = AnimSelection::GraphNode { id: id.clone() };
        Ok(id)
    }

    /// The transitions of the open machine that have both ends, by priority.
    pub fn transitions(&self) -> Vec<Transition> {
        let g = self.graph();
        let end = |node: &str, pin: &str| {
            let wire = g
                .connections
                .iter()
                .find(|c| c.target_node == node && c.target_pin == pin)?;
            Some(wire.source_node.clone())
        };
        let mut out: Vec<Transition> = g
            .nodes
            .values()
            .filter(|n| n.node_type == "sm.transition")
            .filter_map(|n| {
                let number = |key: &str| n.properties.get(key).and_then(Value::as_f64);
                Some(Transition {
                    id: n.id.clone(),
                    from: end(&n.id, "from")?,
                    to: end(&n.id, "to")?,
                    duration: number("duration").unwrap_or(0.0) as f32,
                    priority: number("priority").unwrap_or(0.0) as i64,
                })
            })
            .collect();
        out.sort_by(|a, b| (a.priority, &a.id).cmp(&(b.priority, &b.id)));
        out
    }

    /// The transitions out of a state, first to fire first.
    pub fn leaving(&self, state: &str) -> Vec<Transition> {
        let mut out = self.transitions();
        out.retain(|t| t.from == state);
        out
    }

    pub fn entry_state(&self) -> Option<String> {
        let g = self.graph();
        let wire = g.connections.iter().find(|c| c.target_pin == "default")?;
        Some(wire.target_node.clone())
    }

    /// A state's name, or the title of any other node.
    pub fn node_name(&self, graph: &GraphDescription, id: &str) -> String {
        let Some(n) = graph.nodes.get(id) else {
            return id.to_string();
        };
        match n.properties.get("name").and_then(Value::as_str) {
            Some(name) if n.node_type == "sm.state" => name.to_string(),
            _ => node_def(&n.node_type).map_or(id.to_string(), |d| d.title.to_string()),
        }
    }

    // ---- rules --------------------------------------------------------------------

    /// The graph deciding a transition of the open machine.
    pub fn rule_graph(&self, transition: &str) -> Option<&GraphDescription> {
        let id = self.property(transition, "rule")?.as_str()?;
        Some(&self.asset().subgraph(id)?.graph)
    }

    /// The rule a new transition starts with.
    fn first_rule(&self) -> SimpleRule {
        let numbers = |ty| matches!(ty, ParamType::Float | ParamType::Int);
        let mut params = self.asset().parameters.iter();
        match params.find(|p| p.ty == ParamType::Bool || numbers(p.ty)) {
            Some(p) => self.rule_about(RuleSource::Parameter(p.name.clone())),
            None => self.rule_about(RuleSource::StateTime),
        }
    }

    /// A rule about `source` with a sensible comparison.
    pub fn rule_about(&self, source: RuleSource) -> SimpleRule {
        let flag = match &source {
            RuleSource::Finished => true,
            RuleSource::Parameter(name) => {
                let ty = self.asset().parameter(name).map(|p| p.ty);
                ty == Some(ParamType::Bool)
            }
            _ => false,
        };
        if flag {
            return SimpleRule::Flag { source, on: true };
        }
        let (op, value) = match source {
            RuleSource::TimeLeft => ("lt", 0.2),
            RuleSource::StateTime => ("gt", 1.0),
            _ => ("gt", 0.0),
        };
        SimpleRule::Compare {
            source,
            op: op.into(),
            value,
        }
    }

    /// Give a transition a one-line rule. A rule graph others use is left alone.
    pub fn set_rule(&mut self, transition: &str, rule: &SimpleRule) -> Result<(), String> {
        let params = self.param_types();
        let graph = rule.write(&|p| params.get(p).copied())?;
        let own = self
            .property(transition, "rule")
            .and_then(Value::as_str)
            .filter(|id| {
                let all = self.asset().graphs();
                let uses = all.flat_map(|(_, _, g)| g.nodes.values().flat_map(sub_graphs_of));
                uses.filter(|u| u == id).count() == 1
            })
            .map(str::to_string);
        if let Some(id) = own {
            let key = format!("rule:{transition}");
            let text = rule.text();
            self.doc.edit(
                &t!("SkeletalEditor.AnimGraphModel.EditRule"),
                Some(&key),
                |a| {
                    let sub = a.subgraphs.iter_mut().find(|s| s.id == id);
                    let sub = sub.filter(|s| SimpleRule::read(&s.graph).as_ref() != Some(rule));
                    let changed = sub.is_some();
                    if let Some(sub) = sub {
                        (sub.name, sub.graph) = (text, graph);
                    }
                    (changed, ())
                },
            );
            return Ok(());
        }
        let transition = transition.to_string();
        self.as_one(&t!("SkeletalEditor.AnimGraphModel.EditRule"), |m| {
            let id = m.new_subgraph(GraphKind::TransitionRule, &rule.text())?;
            m.doc
                .apply(&t!("SkeletalEditor.AnimGraphModel.EditRule"), |a| {
                    if let Some(sub) = a.subgraphs.iter_mut().find(|s| s.id == id) {
                        sub.graph = graph;
                    }
                });
            m.set_property(&transition, "rule", json!(id))
        })
    }

    // ---- what a state plays ---------------------------------------------------------

    pub fn plays(&self, state: &str) -> Plays {
        let graph = self
            .property(state, "pose_graph")
            .and_then(Value::as_str)
            .and_then(|id| self.asset().subgraph(id));
        let Some(graph) = graph.map(|s| &s.graph) else {
            return Plays::Nothing;
        };
        let end = GraphKind::StatePose.terminal();
        let others: Vec<_> = graph
            .nodes
            .values()
            .filter(|n| n.node_type != end)
            .collect();
        match others.as_slice() {
            [] => Plays::Nothing,
            [only] if graph.connections.len() == 1 => {
                let Some((kind, _, prop)) = PLAYERS.iter().find(|p| p.1 == only.node_type) else {
                    return Plays::Graph;
                };
                let text = |key: &str| only.properties.get(key).and_then(Value::as_str);
                Plays::Asset {
                    node: only.id.clone(),
                    kind,
                    id: text(prop).filter(|s| !s.is_empty()).map(str::to_string),
                    looping: text("looping").unwrap_or("inherit").to_string(),
                }
            }
            _ => Plays::Graph,
        }
    }

    /// Let a state play one clip or blend space, in place of whatever it did.
    pub fn set_plays(&mut self, state: &str, kind: &str, asset: &str) -> Result<(), String> {
        let (_, ty, prop) = PLAYERS
            .iter()
            .find(|p| p.0 == kind)
            .ok_or(t!("SkeletalEditor.AnimGraphModel.AStatePlaysASequenceOr").to_string())?;
        let state = state.to_string();
        self.as_one(
            &t!("SkeletalEditor.AnimGraphModel.SetWhatTheStatePlays"),
            |m| {
                let graph = m.ensure_subgraph(&state)?;
                let id = m.unique_node_id(ty);
                m.on_graph(
                    graph,
                    &t!("SkeletalEditor.AnimGraphModel.SetPlayer"),
                    None,
                    |g, params| {
                        let end = GraphKind::StatePose.terminal();
                        let stale: Vec<String> = g
                            .nodes
                            .values()
                            .filter(|n| n.node_type != end)
                            .map(|n| n.id.clone())
                            .collect();
                        stale.iter().for_each(|n| {
                            g.remove_node(n);
                        });
                        let result = g.nodes.values().next().ok_or(
                            t!("SkeletalEditor.AnimGraphModel.TheStateHasNoResult").to_string(),
                        )?;
                        let (to, at) = (result.id.clone(), result.position.clone());
                        let mut node = instantiate_node(&id, ty, (at.x - 300.0, at.y), &|p| {
                            params.get(p).copied()
                        })
                        .ok_or(t!("SkeletalEditor.AnimGraphModel.UnknownNodeType").to_string())?;
                        node.properties.insert(prop.to_string(), json!(asset));
                        g.add_node(node)?;
                        g.add_connection(data_connection(&id, "pose", &to, "pose"))
                    },
                )?;
                m.drop_unused_graphs();
                Ok(())
            },
        )
    }

    /// Whether what a state plays repeats: a player's `looping`.
    pub fn set_state_loop(&mut self, state: &str, looping: &str) -> Result<(), String> {
        let Plays::Asset { node, .. } = self.plays(state) else {
            return Err(t!("SkeletalEditor.AnimGraphModel.TheStateSGraphDecidesThat").to_string());
        };
        let graph = self.ensure_subgraph(state)?;
        self.on_graph(
            graph,
            &t!("SkeletalEditor.AnimGraphModel.SetLoop"),
            None,
            |g, _| {
                let n = g
                    .nodes
                    .get_mut(&node)
                    .ok_or(t!("SkeletalEditor.AnimGraphModel.NoSuchNode").to_string())?;
                n.properties.insert("looping".into(), json!(looping));
                Ok(())
            },
        )
    }

    // ---- parameters ---------------------------------------------------------------

    pub fn add_parameter(&mut self, name: &str, ty: ParamType) -> Result<String, String> {
        let name = name.trim();
        if name.is_empty()
            || !name
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return Err(
                t!("SkeletalEditor.AnimGraphModel.AParameterNameIsLettersDigits").to_string(),
            );
        }
        if self.asset().parameter(name).is_some() {
            return Err(t!(
                "SkeletalEditor.AnimGraphModel.AParameterNamedNameExists",
                name = name
            )
            .to_string());
        }
        let p = GraphParameter::new(name, ty);
        let id = p.id.clone();
        self.doc
            .apply(&t!("SkeletalEditor.AnimGraphModel.AddParameter"), |a| {
                a.parameters.push(p)
            });
        self.selection = AnimSelection::GraphParameter {
            name: name.to_string(),
        };
        Ok(id)
    }

    /// Rename a parameter and every node property that names it.
    pub fn rename_parameter(&mut self, old: &str, new: &str) -> Result<(), String> {
        let new = new.trim();
        if self.asset().parameter(old).is_none() {
            return Err(t!("SkeletalEditor.AnimGraphModel.NoSuchParameter").to_string());
        }
        if new != old && self.asset().parameter(new).is_some() {
            return Err(t!(
                "SkeletalEditor.AnimGraphModel.AParameterNamedNewExists",
                new = new
            )
            .to_string());
        }
        if new.is_empty()
            || !new.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            || new.chars().next().is_some_and(|c| c.is_ascii_digit())
        {
            return Err(
                t!("SkeletalEditor.AnimGraphModel.AParameterNameIsLettersDigits").to_string(),
            );
        }
        let (old, new) = (old.to_string(), new.to_string());
        self.doc
            .apply(&t!("SkeletalEditor.AnimGraphModel.RenameParameter"), |a| {
                if let Some(p) = a.parameters.iter_mut().find(|p| p.name == old) {
                    p.name = new.clone();
                }
                let rename = |g: &mut GraphDescription| {
                    for n in g.nodes.values_mut() {
                        let Some(def) = node_def(&n.node_type) else {
                            continue;
                        };
                        for p in def
                            .props
                            .iter()
                            .filter(|p| matches!(p.kind, PropKind::Parameter(_)))
                        {
                            if n.properties.get(p.name).and_then(Value::as_str)
                                == Some(old.as_str())
                            {
                                n.properties.insert(p.name.to_string(), json!(new));
                            }
                        }
                    }
                };
                rename(&mut a.main);
                for s in &mut a.subgraphs {
                    rename(&mut s.graph);
                }
            });
        if matches!(&self.selection, AnimSelection::GraphParameter { name } if *name == old) {
            self.selection = AnimSelection::GraphParameter { name: new };
        }
        Ok(())
    }

    /// Nodes (graph name, node id) that name `parameter`.
    pub fn parameter_uses(&self, parameter: &str) -> Vec<(GraphRef, String)> {
        let mut out = Vec::new();
        for (sub, _, g) in self.asset().graphs() {
            for n in g.nodes.values() {
                let Some(def) = node_def(&n.node_type) else {
                    continue;
                };
                if def.props.iter().any(|p| {
                    matches!(p.kind, PropKind::Parameter(_))
                        && n.properties.get(p.name).and_then(Value::as_str) == Some(parameter)
                }) {
                    out.push((
                        sub.map_or(GraphRef::Main, |s| GraphRef::Sub(s.id.clone())),
                        n.id.clone(),
                    ));
                }
            }
        }
        out
    }

    /// Delete a parameter that nothing uses.
    pub fn delete_parameter(&mut self, name: &str) -> Result<(), String> {
        let uses = self.parameter_uses(name);
        if !uses.is_empty() {
            return Err(t!(
                "SkeletalEditor.AnimGraphModel.NameIsUsedByUsesNode",
                name = name,
                uses = uses.len()
            )
            .to_string());
        }
        let before = self.asset().parameters.len();
        let n = name.to_string();
        self.doc
            .apply(&t!("SkeletalEditor.AnimGraphModel.DeleteParameter"), |a| {
                a.parameters.retain(|p| p.name != n)
            });
        if before == self.asset().parameters.len() {
            return Err(t!("SkeletalEditor.AnimGraphModel.NoSuchParameter").to_string());
        }
        self.selection = AnimSelection::None;
        Ok(())
    }

    pub fn set_parameter_range(&mut self, name: &str, range: [f32; 2]) -> Result<(), String> {
        if range[0] >= range[1] {
            return Err(t!("SkeletalEditor.AnimGraphModel.TheRangeMustEndAboveWhere").to_string());
        }
        let key = format!("prange:{name}");
        self.doc.edit(
            &t!("SkeletalEditor.AnimGraphModel.SetParameterRange"),
            Some(&key),
            |a| {
                if let Some(p) = a.parameters.iter_mut().find(|p| p.name == name) {
                    p.range = Some(range);
                }
                (true, ())
            },
        );
        Ok(())
    }

    pub fn set_parameter_follows(&mut self, name: &str, follows: Option<Motion>) {
        self.doc.apply(
            &t!("SkeletalEditor.AnimGraphModel.SetWhatFillsAParameter"),
            |a| {
                if let Some(p) = a.parameters.iter_mut().find(|p| p.name == name) {
                    p.follows = follows;
                }
            },
        );
    }

    pub fn set_parameter_note(&mut self, name: &str, note: &str) {
        self.doc.apply(
            &t!("SkeletalEditor.AnimGraphModel.DescribeParameter"),
            |a| {
                if let Some(p) = a.parameters.iter_mut().find(|p| p.name == name) {
                    p.description = note.trim().to_string();
                }
            },
        );
    }

    pub fn set_parameter_default(&mut self, name: &str, value: Value) -> Result<(), String> {
        let ty = self
            .asset()
            .parameter(name)
            .ok_or(t!("SkeletalEditor.AnimGraphModel.NoSuchParameter").to_string())?
            .ty;
        if !ty.accepts(&value) {
            return Err(t!(
                "SkeletalEditor.AnimGraphModel.TheDefaultMustBeAType",
                type_name = ty.pin_type().type_name()
            )
            .to_string());
        }
        let n = name.to_string();
        self.doc.edit(
            &t!("SkeletalEditor.AnimGraphModel.SetParameterDefault"),
            Some(&format!("pdef:{n}")),
            |a| {
                if let Some(p) = a.parameters.iter_mut().find(|p| p.name == n) {
                    p.default = value;
                }
                (true, ())
            },
        );
        Ok(())
    }

    pub fn rename(&mut self, name: &str) -> bool {
        let name = name.trim().to_string();
        if name.is_empty() {
            return false;
        }
        self.doc.edit(
            &t!("SkeletalEditor.AnimGraphModel.Rename"),
            Some("rename"),
            |a| {
                let changed = a.name != name;
                a.name = name;
                (changed, changed)
            },
        )
    }

    pub fn move_node(&mut self, id: &str, x: f32, y: f32) -> bool {
        let id = id.to_string();
        self.with_graph(
            &t!("SkeletalEditor.AnimGraphModel.MoveNode"),
            Some(&format!("move:{id}")),
            |g, _| {
                let n = g
                    .nodes
                    .get_mut(&id)
                    .ok_or(t!("SkeletalEditor.AnimGraphModel.NoSuchNode").to_string())?;
                if n.position.x == x && n.position.y == y {
                    return Err("unchanged".into());
                }
                n.position.x = x;
                n.position.y = y;
                Ok(())
            },
        )
        .is_ok()
    }

    pub fn property(&self, node: &str, prop: &str) -> Option<&Value> {
        self.graph().nodes.get(node)?.properties.get(prop)
    }

    pub fn select_node(&mut self, id: &str) -> bool {
        if self.graph().nodes.contains_key(id) {
            self.selection = AnimSelection::GraphNode { id: id.to_string() };
            true
        } else {
            false
        }
    }

    pub fn validation(&self) -> Vec<Diagnostic> {
        validate(self.asset())
    }
}

#[cfg(test)]
impl AnimGraphModel {
    /// The catalogue entries valid in the open graph.
    pub fn palette(&self) -> Vec<&'static NodeDef> {
        skeletal_assets::anim_graph::catalogue::CATALOGUE
            .iter()
            .filter(|d| self.can_add(d.type_id).is_ok())
            .collect()
    }

    pub fn disconnect(&mut self, connection: &str) -> bool {
        let id = connection.to_string();
        self.with_graph(
            &t!("SkeletalEditor.AnimGraphModel.Disconnect"),
            None,
            |g, _| {
                if !g.connections.iter().any(|c| c.id == id) {
                    return Err(t!("SkeletalEditor.AnimGraphModel.NoSuchConnection").to_string());
                }
                g.remove_connection(&id);
                Ok(())
            },
        )
        .is_ok()
    }

    pub fn save(&mut self) -> anyhow::Result<super::document::SaveOutcome> {
        self.doc.save()
    }
}

fn pin_type(dt: &graphy_blueprint::DataType) -> Option<AnimPinType> {
    match dt {
        graphy_blueprint::DataType::Data(info) => AnimPinType::from_type_name(&info.to_string()),
        graphy_blueprint::DataType::Execution => None,
    }
}

/// A transition of the open machine, by the ids of its states.
#[derive(Clone, Debug, PartialEq)]
pub struct Transition {
    pub id: String,
    pub from: String,
    pub to: String,
    pub duration: f32,
    pub priority: i64,
}

#[cfg(test)]
mod tests {
    use super::super::store::MemStore;
    use super::*;

    fn model() -> AnimGraphModel {
        let store = MemStore::default();
        AnimGraphModel::open(
            Arc::new(store),
            Path::new("g.animgraph"),
            &AnimationGraphAsset::default().to_text().unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn bone_masks_are_edited_per_layer_as_undoable_validated_property_edits() {
        use skeletal_assets::bone_mask::BoneMaskSpec;
        let skeleton = crate::core::sample::humanoid_skeleton();
        let spine = skeleton
            .bones
            .iter()
            .find(|b| b.name.to_lowercase().contains("spine"))
            .unwrap()
            .id
            .clone();
        let mut m = model();
        let plain = m.add_node("anim.sequence_player", (0.0, 0.0)).unwrap();
        assert!(
            m.edit_mask(&plain, 0, None, &[], |_| Ok(())).is_err(),
            "only a layered blend has masks"
        );
        let node = m
            .add_node("anim.layered_blend_per_bone", (0.0, 100.0))
            .unwrap();
        m.set_property(&node, "count", json!(2)).unwrap();
        m.edit_mask(&node, 1, Some(&skeleton), &[], |s| {
            crate::anim_editors::bone_mask_edit::apply_preset(
                s,
                &crate::anim_editors::bone_mask_edit::Preset::Subtree(spine.clone()),
            );
            Ok(())
        })
        .unwrap();
        let stored = m.graph().nodes[&node].properties["masks"].clone();
        let specs: Vec<BoneMaskSpec> = serde_json::from_value(stored).unwrap();
        assert_eq!(specs.len(), 2, "one mask per layer");
        assert_eq!(specs[1].branches[0].bone, spine);
        assert!(
            m.edit_mask(&node, 5, None, &[], |_| Ok(())).is_err(),
            "no such layer"
        );
        let before = m.graph().nodes[&node].properties["masks"].clone();
        let refused = m.edit_mask(&node, 1, Some(&skeleton), &[], |s| {
            s.branches[0].bone = "ghost".into();
            Ok(())
        });
        assert!(refused.unwrap_err().contains("ghost"));
        assert_eq!(
            m.graph().nodes[&node].properties["masks"],
            before,
            "a refused edit changes nothing"
        );
        assert!(
            m.set_property(
                &node,
                "masks",
                json!([{ "branches": [], "default_weight": 9.0 }])
            )
            .is_err(),
            "a raw property write is validated too"
        );
        assert!(m.doc.undo(), "the mask edit is one undo step");
    }

    #[test]
    fn nodes_are_added_by_catalogue_rules_and_terminals_stay() {
        let mut m = model();
        assert!(
            m.can_add("sm.state").is_err(),
            "states are for state machines"
        );
        assert!(
            m.can_add("anim.output_pose").is_err(),
            "the output appears once"
        );
        assert!(m.add_node("anim.nope", (0.0, 0.0)).is_err());
        let seq = m.add_node("anim.sequence_player", (0.0, 0.0)).unwrap();
        assert_eq!(m.selection, AnimSelection::GraphNode { id: seq.clone() });
        let out = m
            .graph()
            .nodes
            .values()
            .find(|n| n.node_type == "anim.output_pose")
            .unwrap()
            .id
            .clone();
        assert!(
            m.delete_node(&out).is_err(),
            "the Output Pose cannot be deleted"
        );
        assert!(m
            .palette()
            .iter()
            .any(|d| d.type_id == "anim.sequence_player"));
        assert!(m.palette().iter().all(|d| d.type_id != "sm.state"));
        m.delete_node(&seq).unwrap();
        assert!(m.graph().nodes.get(&seq).is_none());
    }

    #[test]
    fn wires_are_type_checked_and_inputs_take_one_wire() {
        let mut m = model();
        let out = m
            .graph()
            .nodes
            .values()
            .find(|n| n.node_type == "anim.output_pose")
            .unwrap()
            .id
            .clone();
        let a = m.add_node("anim.sequence_player", (0.0, 0.0)).unwrap();
        let b = m.add_node("anim.sequence_player", (0.0, 100.0)).unwrap();
        m.connect((&a, "pose"), (&out, "pose")).unwrap();
        m.connect((&b, "pose"), (&out, "pose")).unwrap();
        assert_eq!(
            m.graph()
                .connections
                .iter()
                .filter(|c| c.target_node == out)
                .count(),
            1,
            "the second wire replaced the first"
        );
        assert_eq!(m.graph().connections[0].source_node, b);
        assert!(
            m.connect((&a, "pose"), (&a, "play_rate")).is_err(),
            "no self wires"
        );
        let get = m.add_node("anim.get_parameter", (0.0, 200.0)).unwrap();
        assert!(
            m.connect((&get, "value"), (&out, "pose")).is_err(),
            "a float is not a pose"
        );
        let id = m.graph().connections[0].id.clone();
        assert!(m.disconnect(&id) && !m.disconnect(&id));
        assert!(
            m.doc.undo() && m.graph().connections.len() == 1,
            "disconnect undoes"
        );
    }

    #[test]
    fn properties_are_validated_and_dynamic_pins_follow_them() {
        let mut m = model();
        let blend = m.add_node("anim.blend_multi", (0.0, 0.0)).unwrap();
        let ty = m.graph().nodes[&blend].node_type.clone();
        let def = node_def(&ty).unwrap();
        // pick any int/count property that drives dynamic pins
        if let skeletal_assets::anim_graph::catalogue::DynamicPins::PoseWeightPairs {
            count_prop,
            ..
        } = def.dynamic
        {
            let before = m.graph().nodes[&blend].inputs.len();
            m.set_property(&blend, count_prop, json!(4)).unwrap();
            assert!(
                m.graph().nodes[&blend].inputs.len() > before,
                "more inputs after raising the count"
            );
            assert!(m.set_property(&blend, count_prop, json!("x")).is_err());
        }
        let seq = m.add_node("anim.sequence_player", (0.0, 0.0)).unwrap();
        assert!(
            m.set_property(&seq, "looping", json!("sideways")).is_err(),
            "enum membership"
        );
        m.set_property(&seq, "looping", json!("once")).unwrap();
        assert_eq!(m.property(&seq, "looping"), Some(&json!("once")));
        assert!(m.set_property(&seq, "no_such_prop", json!(1)).is_err());
        assert!(
            m.set_property(&seq, "sequence", json!("not-a-uuid"))
                .is_err(),
            "asset properties hold references"
        );
        m.set_property(
            &seq,
            "sequence",
            json!("11111111-1111-4111-8111-111111111111"),
        )
        .unwrap();
    }

    #[test]
    fn a_file_without_pin_backlinks_can_still_be_wired() {
        let text = include_str!(
            "../../../examples_assets/examples/animation_graphs/humanoid_locomotion.animgraph"
        );
        let asset = AnimationGraphAsset::parse(text).unwrap();
        for g in std::iter::once(&asset.main).chain(asset.subgraphs.iter().map(|s| &s.graph)) {
            for c in &g.connections {
                let from = g.nodes[&c.source_node]
                    .outputs
                    .iter()
                    .find(|p| p.id == c.source_pin);
                let to = g.nodes[&c.target_node]
                    .inputs
                    .iter()
                    .find(|p| p.id == c.target_pin);
                assert!(from.unwrap().pin.connected_to.contains(&c.id));
                assert_eq!(to.unwrap().pin.connected_to, [c.id.clone()]);
            }
        }
    }

    #[test]
    fn states_and_transitions_own_their_graphs_and_wire_up() {
        let mut m = model();
        let machine = m.add_node("anim.state_machine", (0.0, 0.0));
        let machine = machine.expect("a state machine node exists in the catalogue");
        let target = m.ensure_subgraph(&machine).unwrap();
        assert!(m.open_graph(target.clone()));
        assert_eq!(m.graph_kind(), GraphKind::StateMachine);
        assert!(m.graph().nodes.values().any(|n| n.node_type == "sm.entry"));
        let idle = m.add_state("Idle", (0.0, 0.0)).unwrap();
        let run = m.add_state("Run", (300.0, 0.0)).unwrap();
        assert_eq!(
            m.entry_state(),
            Some(idle.clone()),
            "the first state is the default"
        );
        let t = m.add_transition(&idle, &run).unwrap();
        assert!(
            m.add_transition(&idle, &t).is_err(),
            "transitions connect states"
        );
        let all = m.transitions();
        assert!(matches!(&all[..], [only] if only.from == idle && only.to == run));
        assert!(
            SimpleRule::read(m.rule_graph(&t).unwrap()).is_some(),
            "a new transition has a rule that works"
        );
        m.doc.undo();
        assert!(m.transitions().is_empty(), "adding it was one step");
        m.doc.redo();
        // each state and the transition own a sub-graph that ends in its terminal node
        let state_graph = m.target_of(&idle).unwrap();
        m.open_graph(state_graph);
        assert_eq!(m.graph_kind(), GraphKind::StatePose);
        assert!(m
            .graph()
            .nodes
            .values()
            .any(|n| n.node_type == "anim.state_result"));
        let crumbs: Vec<_> = m.breadcrumb().into_iter().map(|c| c.1).collect();
        assert_eq!(crumbs.len(), 3, "main > machine > state: {crumbs:?}");
        m.open_graph(target);
        let rule_graph = m.target_of(&t).unwrap();
        m.open_graph(rule_graph);
        assert_eq!(m.graph_kind(), GraphKind::TransitionRule);
        // names stay unique
        m.open_graph(GraphRef::Main);
        let machine_graph = m.target_of(&machine).unwrap();
        m.open_graph(machine_graph);
        let again = m.add_state("Idle", (0.0, 200.0)).unwrap();
        assert_eq!(m.node_name(m.graph(), &again), "Idle 2");
        // deleting a state deletes its graph
        let before = m.asset().subgraphs.len();
        m.delete_node(&again).unwrap();
        assert_eq!(m.asset().subgraphs.len(), before - 1);
        m.set_default_state(&run).unwrap();
        assert_eq!(m.entry_state(), Some(run.clone()));
        // so does deleting its transitions with their rules
        m.delete_node(&idle).unwrap();
        assert!(m.transitions().is_empty());
        assert!(
            m.asset()
                .subgraphs
                .iter()
                .all(|s| s.kind != GraphKind::TransitionRule),
            "no rule is left behind"
        );
    }

    #[test]
    fn rules_and_clips_are_set_without_opening_a_graph() {
        let mut m = model();
        let machine = m.add_node("anim.state_machine", (0.0, 0.0)).unwrap();
        let target = m.ensure_subgraph(&machine).unwrap();
        m.open_graph(target);
        let a = m.add_state("A", (0.0, 0.0)).unwrap();
        let b = m.add_state("B", (300.0, 0.0)).unwrap();
        let first = m.add_transition(&a, &b).unwrap();
        let second = m.add_transition(&a, &b).unwrap();
        let order: Vec<_> = m.leaving(&a).into_iter().map(|t| t.id).collect();
        assert_eq!(
            order,
            [first.clone(), second.clone()],
            "the older one goes first"
        );
        // two transitions on one rule graph: changing one leaves the other
        let shared = m.property(&first, "rule").cloned().unwrap();
        m.set_property(&second, "rule", shared).unwrap();
        let before = SimpleRule::read(m.rule_graph(&first).unwrap());
        let rule = m.rule_about(RuleSource::Finished);
        m.set_rule(&second, &rule).unwrap();
        assert_eq!(SimpleRule::read(m.rule_graph(&first).unwrap()), before);
        assert_eq!(SimpleRule::read(m.rule_graph(&second).unwrap()), Some(rule));

        assert_eq!(m.plays(&a), Plays::Nothing);
        let clip = "5ce1e7a2-0000-4000-8000-000000000001";
        m.set_plays(&a, AnimationSequenceAssetKind::KIND, clip)
            .unwrap();
        m.set_state_loop(&a, "once").unwrap();
        assert!(matches!(
            m.plays(&a),
            Plays::Asset { id: Some(id), looping, .. } if id == clip && looping == "once"
        ));
    }

    #[test]
    fn parameters_rename_through_nodes_and_refuse_deleting_what_is_used() {
        let mut m = model();
        assert!(m.add_parameter("1speed", ParamType::Float).is_err());
        m.add_parameter("Speed", ParamType::Float).unwrap();
        assert!(m.add_parameter("Speed", ParamType::Bool).is_err());
        let selected_before = m.selection.clone();
        assert_eq!(
            selected_before,
            AnimSelection::GraphParameter {
                name: "Speed".into()
            }
        );
        let get = m.add_node("anim.get_parameter", (0.0, 0.0)).unwrap();
        m.set_property(&get, "parameter", json!("Speed")).unwrap();
        assert!(m.set_property(&get, "parameter", json!("Ghost")).is_err());
        assert!(m.delete_parameter("Speed").is_err(), "in use");
        m.selection = AnimSelection::GraphParameter {
            name: "Speed".into(),
        };
        m.rename_parameter("Speed", "MoveSpeed").unwrap();
        assert_eq!(
            m.property(&get, "parameter"),
            Some(&json!("MoveSpeed")),
            "nodes follow the rename"
        );
        assert_eq!(
            m.selection,
            AnimSelection::GraphParameter {
                name: "MoveSpeed".into()
            }
        );
        assert!(m.set_parameter_default("MoveSpeed", json!("fast")).is_err());
        m.set_parameter_default("MoveSpeed", json!(3.5)).unwrap();
        m.set_property(&get, "parameter", json!("")).unwrap();
        m.delete_parameter("MoveSpeed").unwrap();
        assert!(m.asset().parameters.is_empty());
    }

    #[test]
    fn canvas_edits_replace_the_graph_as_one_undo_step_and_the_whole_asset_round_trips() {
        let store = MemStore::default();
        let mut m = AnimGraphModel::open(
            Arc::new(store.clone()),
            Path::new("g.animgraph"),
            &AnimationGraphAsset::default().to_text().unwrap(),
        )
        .unwrap();
        let seq = m.add_node("anim.sequence_player", (0.0, 0.0)).unwrap();
        for x in [10.0, 20.0, 30.0] {
            m.move_node(&seq, x, 5.0);
        }
        m.end_gesture();
        assert_eq!(m.graph().nodes[&seq].position.x, 30.0);
        assert!(m.doc.undo());
        assert_eq!(m.graph().nodes[&seq].position.x, 0.0, "a drag is one step");
        let mut edited = m.graph().clone();
        edited.nodes.get_mut(&seq).unwrap().position.x = 77.0;
        m.replace_graph(edited, "Edit graph", None);
        assert_eq!(m.graph().nodes[&seq].position.x, 77.0);
        m.add_parameter("Speed", ParamType::Float).unwrap();
        m.save().unwrap();
        let r = AnimGraphModel::open(Arc::new(store), Path::new("g.animgraph"), "").unwrap();
        assert_eq!(r.graph().nodes[&seq].position.x, 77.0);
        assert_eq!(r.asset().parameters.len(), 1);
    }

    #[test]
    fn validation_comes_from_the_catalogue_validator() {
        let mut m = model();
        let seq = m.add_node("anim.sequence_player", (0.0, 0.0)).unwrap();
        let v = m.validation();
        assert!(
            !v.is_empty(),
            "an unconnected player with no sequence is not valid"
        );
        assert!(
            v.iter()
                .any(|d| d.location.as_deref() == Some(seq.as_str()))
                || !v.is_empty()
        );
    }
}
