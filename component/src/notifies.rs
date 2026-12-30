//! runtime crossings belong to the live player, not its sampled pose.

use std::{
    collections::{HashMap, VecDeque},
    ops::{ControlFlow, Range},
    sync::{Arc, Mutex, PoisonError},
};

use engine_class_derive::{component_events, engine_class};
use skeletal_assets::{
    assets::AnimSeqAsset,
    notify_schema::AnimationNotifyState,
    runtime::{
        anim_instance::{TimeStep, UpdateMode},
        graph::{StateEvent, StateEventKind},
        montage::{CompiledMontage, MontageEvent, MontageEventKind, MontageResult},
        playback::{EndReason, NotifyItem, NotifyOccurrence, NotifyOwner, NotifyTracker},
        pose::RootMotion,
    },
};

use super::{AnimationComponent, RootMotionMove, SharedPoses, ShownPose};
use crate::course;
use helio_component::skinning::{OwnPose, SharedPose, SkinnedMeshAccess};
use pulsar_events::{
    EventCategory, EventHub, entity_channel,
    gamma::{DynEvent, DynValue, EventDescriptor, FieldType},
};
use pulsar_scenedb::{Entity, World};
use pulsar_world_registry::pulsar_scene_model::motion::{Drawn, Mirrored};
use rayon::prelude::*;
use skeletal_assets::notifies::{AnimationNotify, NotifyField, NotifyTarget, NotifyValue};
use skeletal_assets::runtime::trajectory::Stand;
use smallvec::SmallVec;

pub(crate) fn load_sequence_for_events(path: &std::path::Path) -> Result<AnimSeqAsset, String> {
    let text = skeletal_assets::assets::read_text(path).map_err(|e| e.to_string())?;
    let sequence = AnimSeqAsset::parse(&text)?;
    if !sequence.features.notifies.is_empty() && AnimSeqAsset::peek_id(&text).is_none() {
        return Err(format!(
            "Save {} once to give its notifies a stable sequence identity",
            path.display()
        ));
    }
    Ok(sequence)
}

/// asset sources use the same canonical path as the skeletal asset ledger.
pub fn animation_source_for_file(path: &std::path::Path) -> String {
    engine_fs::virtual_fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

/// Fields every notify/state/Montage-notify event carries before its authored
/// payload. `sequence_id` names the source asset whatever its kind (kept under
/// that name for compatibility); `source_kind` says which kind it is.
fn item_descriptor(
    namespace: &str,
    source_id: &str,
    item_id: &str,
    payload: &[NotifyField],
) -> EventDescriptor {
    let mut fields = vec![
        ("entity".to_owned(), FieldType::U64),
        ("source".into(), FieldType::U64),
        ("sequence_id".into(), FieldType::Str),
        ("notify_id".into(), FieldType::Str),
        ("notify_name".into(), FieldType::Str),
        ("clip_time".into(), FieldType::F64),
        ("playback_time".into(), FieldType::F64),
        ("cycle".into(), FieldType::I64),
        ("generation".into(), FieldType::I64),
        ("playback_instance".into(), FieldType::I64),
        ("notify_phase".into(), FieldType::Str),
        ("tick_delta".into(), FieldType::F64),
        ("end_reason".into(), FieldType::Str),
        ("source_kind".into(), FieldType::Str),
    ];
    fields.extend(payload.iter().map(|f| {
        (
            f.name.clone(),
            match f.value {
                NotifyValue::Bool(_) => FieldType::Bool,
                NotifyValue::Int(_) => FieldType::I64,
                NotifyValue::Float(_) => FieldType::F64,
                NotifyValue::String(_) => FieldType::Str,
            },
        )
    }));
    EventDescriptor::dynamic_in(namespace, format!("{source_id}.{item_id}"), fields)
        .expect("animation namespaces are valid")
}

/// canonical binding keys use asset identities; labels are free to change.
pub fn animation_notify_descriptor(
    sequence: &AnimSeqAsset,
    notify: &AnimationNotify,
) -> EventDescriptor {
    item_descriptor(
        "animseq",
        &sequence.id.to_string(),
        &notify.id,
        &notify.fields,
    )
}

/// A Sequence-owned notify state raises Begin, Tick and End under one canonical
/// descriptor, told apart by its `notify_phase` field.
pub fn animation_notify_state_descriptor(
    sequence: &AnimSeqAsset,
    state: &AnimationNotifyState,
) -> EventDescriptor {
    item_descriptor(
        "animseq",
        &sequence.id.to_string(),
        &state.id,
        &state.fields,
    )
}

/// Notifies a Montage itself owns live in the `montage` namespace.
pub fn montage_notify_descriptor(montage_id: &str, notify: &AnimationNotify) -> EventDescriptor {
    item_descriptor("montage", montage_id, &notify.id, &notify.fields)
}

pub fn montage_notify_state_descriptor(
    montage_id: &str,
    state: &AnimationNotifyState,
) -> EventDescriptor {
    item_descriptor("montage", montage_id, &state.id, &state.fields)
}

/// The Montage lifecycle kinds, in the order they can happen to one instance.
pub const MONTAGE_LIFECYCLE_KINDS: [&str; 6] = [
    "started",
    "blended_in",
    "section_changed",
    "blending_out",
    "ended",
    "interrupted",
];

/// Canonical descriptor of one lifecycle event of one Montage asset
/// (`montage::<montage id>.lifecycle_<kind>`). Blueprint nodes filter by the
/// Montage by naming it here; the same occurrence is also raised as the
/// generic component event `AnimationComponent.montage_<kind>`.
pub fn montage_lifecycle_descriptor(montage_id: &str, kind: &str) -> EventDescriptor {
    let fields = vec![
        ("entity".to_owned(), FieldType::U64),
        ("source".into(), FieldType::U64),
        ("montage_id".into(), FieldType::Str),
        ("instance".into(), FieldType::I64),
        ("section_from".into(), FieldType::Str),
        ("section_to".into(), FieldType::Str),
        ("result".into(), FieldType::Str),
        ("interrupted_by".into(), FieldType::I64),
        ("generation".into(), FieldType::I64),
    ];
    EventDescriptor::dynamic_in("montage", format!("{montage_id}.lifecycle_{kind}"), fields)
        .expect("montage is a valid namespace")
}

/// Canonical descriptor of one state machine event of one Animation Graph asset
/// (`animgraph::<graph id>.state_<kind>`). Events of machines in linked graphs carry the id of
/// the graph the component plays; `machine` names the machine. Also raised as the generic
/// component events `AnimationComponent.anim_state_entered` and friends. Never global.
pub fn anim_state_descriptor(graph_id: &str, kind: StateEventKind) -> EventDescriptor {
    let fields = vec![
        ("entity".to_owned(), FieldType::U64),
        ("source".into(), FieldType::U64),
        ("graph_id".into(), FieldType::Str),
        ("machine".into(), FieldType::Str),
        ("state".into(), FieldType::Str),
        ("from_state".into(), FieldType::Str),
        ("to_state".into(), FieldType::Str),
        ("transition".into(), FieldType::Str),
        ("generation".into(), FieldType::I64),
    ];
    EventDescriptor::dynamic_in(
        "animgraph",
        format!("{graph_id}.state_{}", kind.name()),
        fields,
    )
    .expect("animgraph is a valid namespace")
}

pub fn register_animation_notifies(sequence: &AnimSeqAsset, hub: &EventHub) -> Result<(), String> {
    sequence.features.validate(sequence.clip.duration)?;
    let category = || EventCategory::Custom("Animation".into());
    for notify in &sequence.features.notifies {
        hub.register(animation_notify_descriptor(sequence, notify), category())
            .map_err(|e| e.to_string())?;
    }
    for state in &sequence.features.notify_states {
        hub.register(
            animation_notify_state_descriptor(sequence, state),
            category(),
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Register everything a Montage can raise: its own notifies and states and its
/// lifecycle events.
pub fn register_montage_events(montage: &CompiledMontage, hub: &EventHub) -> Result<(), String> {
    let category = || EventCategory::Custom("Animation".into());
    for notify in &montage.notifies {
        hub.register(montage_notify_descriptor(&montage.id, notify), category())
            .map_err(|e| e.to_string())?;
    }
    for state in &montage.notify_states {
        hub.register(
            montage_notify_state_descriptor(&montage.id, state),
            category(),
        )
        .map_err(|e| e.to_string())?;
    }
    for kind in MONTAGE_LIFECYCLE_KINDS {
        hub.register(montage_lifecycle_descriptor(&montage.id, kind), category())
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Saved events that can be offered independently of broken project assets.
#[derive(Debug, Default)]
pub struct AnimationNotifyCatalog {
    pub events: Vec<(String, EventDescriptor)>,
    pub diagnostics: Vec<AnimationNotifyDiagnostic>,
}

#[derive(Debug)]
pub struct AnimationNotifyDiagnostic {
    pub path: std::path::PathBuf,
    pub error: String,
}

/// Refresh from saved assets when the palette or compiler requests its catalog.
/// Failures are local to a file/directory or a conflicting canonical identity.
/// No session handle or gameplay publication is kept on the process host bus.
pub fn project_animation_notify_events(root: &std::path::Path) -> AnimationNotifyCatalog {
    let mut catalog = AnimationNotifyCatalog::default();
    let mut paths = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        let entries = match engine_fs::virtual_fs::list_dir(&dir) {
            Ok(entries) => entries,
            Err(error) => {
                catalog.diagnostics.push(AnimationNotifyDiagnostic {
                    path: dir,
                    error: error.to_string(),
                });
                continue;
            }
        };
        for entry in entries {
            let path = dir.join(&entry.name);
            if entry.is_dir && depth < 16 {
                if !entry.name.starts_with('.')
                    && !matches!(
                        entry.name.as_str(),
                        "target" | "node_modules" | "build" | "dist"
                    )
                {
                    stack.push((path, depth + 1));
                }
            } else if !entry.is_dir
                && path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("animseq"))
            {
                paths.push(path);
            }
        }
    }
    paths.sort();
    let items = paths
        .into_iter()
        .map(|path| {
            let loaded = load_sequence_for_events(&path);
            (path, loaded)
        })
        .collect();
    catalog_from(items, catalog)
}

/// Canonical event descriptors of the given parsed sequences. Conflicting
/// identities are quarantined as a set, independent of input order.
fn catalog_from(
    items: Vec<(std::path::PathBuf, Result<AnimSeqAsset, String>)>,
    mut catalog: AnimationNotifyCatalog,
) -> AnimationNotifyCatalog {
    use std::collections::{BTreeMap, BTreeSet};
    let hub = EventHub::new();
    let mut events = BTreeMap::new();
    let mut origins: BTreeMap<_, Vec<_>> = BTreeMap::new();
    let mut conflicts: BTreeMap<_, BTreeSet<_>> = BTreeMap::new();
    let key = |d: &EventDescriptor| (d.namespace.clone(), d.name.clone());
    for (path, loaded) in items {
        let sequence = match loaded {
            Ok(sequence) => sequence,
            Err(error) => {
                catalog
                    .diagnostics
                    .push(AnimationNotifyDiagnostic { path, error });
                continue;
            }
        };
        let items = sequence
            .features
            .notifies
            .iter()
            .map(|n| {
                (
                    n.name.as_str(),
                    n.id.as_str(),
                    animation_notify_descriptor(&sequence, n),
                )
            })
            .chain(sequence.features.notify_states.iter().map(|s| {
                (
                    s.name.as_str(),
                    s.id.as_str(),
                    animation_notify_state_descriptor(&sequence, s),
                )
            }));
        for (item_name, item_id, descriptor) in items {
            let identity = key(&descriptor);
            origins
                .entry(identity.clone())
                .or_default()
                .push(path.clone());
            // Gamma detects canonical-name/schema and numeric-ID conflicts.
            // Record both claimants before filtering: a later matching copy
            // must never restore an identity already found to be ambiguous.
            if let Err(error) = hub.register(
                descriptor.clone(),
                EventCategory::Custom("Animation".into()),
            ) {
                let error = error.to_string();
                conflicts
                    .entry(identity.clone())
                    .or_default()
                    .insert(error.clone());
                if let Some(existing) = hub.descriptor(descriptor.id) {
                    conflicts.entry(key(&existing)).or_default().insert(error);
                }
            }
            events.entry(identity).or_insert((
                format!(
                    "{}.{} [{}]",
                    sequence.clip.name,
                    item_name,
                    item_id.chars().take(8).collect::<String>()
                ),
                descriptor,
            ));
        }
    }
    // Filter only after the complete scan, so filesystem ordering cannot pick
    // a winning schema. Keep other notifies even in the same sequence.
    for (identity, errors) in conflicts {
        events.remove(&identity);
        let files = &origins[&identity];
        let error = format!(
            "Quarantined {}::{}: {}; claimed by {}",
            identity.0.as_deref().unwrap_or("main"),
            identity.1,
            errors.into_iter().collect::<Vec<_>>().join("; "),
            files
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", "),
        );
        for path in files {
            catalog.diagnostics.push(AnimationNotifyDiagnostic {
                path: path.clone(),
                error: error.clone(),
            });
        }
    }
    catalog.events = events.into_values().collect();
    catalog.events.sort_by_key(|(_, descriptor)| descriptor.id);
    catalog
        .diagnostics
        .sort_by(|a, b| a.path.cmp(&b.path).then(a.error.cmp(&b.error)));
    catalog
}

/// Notify descriptors for the animation assets a skeletal mesh component names,
/// found through the project's asset index and the assets' own references: no
/// directory walk and nothing published on a bus. `assets` holds the ids of the
/// component's Animation Graph and/or its single sequence. For a graph the
/// closure is every sequence the graph can play: its Sequence Players, the samples
/// of its Blend Spaces, the sources of its Pose Databases, linked graphs, and the
/// sequences of Montages that have a track on one of the graph's Slots (their
/// sequence notifies fire while the Montage plays).
pub fn component_animation_notify_events(
    root: &std::path::Path,
    assets: &std::collections::HashSet<String>,
) -> AnimationNotifyCatalog {
    use crate::anim_source::ProjectAnimSource;
    use pulsar_reflection::{AnimationGraphAssetKind, AnimationMontageAssetKind, AssetKind};
    use skeletal_assets::runtime::graph::compile::AssetSource;
    use std::collections::BTreeSet;

    let source = ProjectAnimSource::at(root.to_path_buf());
    let mut catalog = AnimationNotifyCatalog::default();
    let mut sequences: BTreeSet<String> = BTreeSet::new();
    let mut slots: BTreeSet<(String, String)> = BTreeSet::new();
    let mut montages: Vec<Arc<skeletal_assets::montage::AnimationMontageAsset>> = Vec::new();
    let mut graphs_seen: BTreeSet<String> = BTreeSet::new();
    let mut graph_stack: Vec<String> = Vec::new();
    let index = engine_fs::open_project_file_index(root).ok().flatten();
    let kind_of = |id: &str| -> Option<&'static str> {
        let index = index.as_ref()?;
        [
            AnimationGraphAssetKind::KIND,
            pulsar_reflection::AnimationSequenceAssetKind::KIND,
        ]
        .into_iter()
        .find(|kind| {
            index
                .path_for_asset_id_kind(kind, id)
                .ok()
                .flatten()
                .is_some()
        })
    };
    for id in assets {
        match kind_of(id) {
            Some(k) if k == AnimationGraphAssetKind::KIND => graph_stack.push(id.clone()),
            Some(_) => {
                sequences.insert(id.clone());
            }
            None => catalog.diagnostics.push(AnimationNotifyDiagnostic {
                path: std::path::PathBuf::from(id),
                error: "the animation asset is not in this project's asset index".into(),
            }),
        }
    }
    while let Some(id) = graph_stack.pop() {
        if !graphs_seen.insert(id.clone()) {
            continue;
        }
        let Some(graph) = source.graph(&id) else {
            catalog.diagnostics.push(AnimationNotifyDiagnostic {
                path: std::path::PathBuf::from(&id),
                error: "the animation graph could not be loaded".into(),
            });
            continue;
        };
        for (_, _, g) in graph.graphs() {
            for node in g.nodes.values().filter(|n| n.node_type == "anim.slot") {
                let text = |k: &str| {
                    node.properties
                        .get(k)
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                };
                if let Some(slot) = text("slot") {
                    slots.insert((slot, text("group").unwrap_or_else(|| "DefaultGroup".into())));
                }
            }
        }
        for r in skeletal_assets::anim_graph::validate::asset_references(&graph) {
            match r.kind {
                k if k == pulsar_reflection::AnimationSequenceAssetKind::KIND => {
                    sequences.insert(r.id);
                }
                k if k == pulsar_reflection::BlendSpaceAssetKind::KIND => {
                    if let Some(space) = source.blend_space(&r.id) {
                        sequences.extend(
                            space.samples.iter().filter_map(|s| {
                                s.sequence.as_ref().map(|s| s.as_str().to_string())
                            }),
                        );
                    }
                }
                k if k == pulsar_reflection::PoseDatabaseAssetKind::KIND => {
                    if let Some(db) = source.pose_db(&r.id) {
                        for s in db.sources.iter().filter(|s| s.enabled) {
                            match &s.source {
                                skeletal_assets::pose_db::PoseSource::Sequence { sequence } => {
                                    sequences.insert(sequence.as_str().to_string());
                                }
                                skeletal_assets::pose_db::PoseSource::BlendSpace {
                                    blend_space,
                                } => {
                                    if let Some(space) = source.blend_space(blend_space.as_str()) {
                                        sequences.extend(space.samples.iter().filter_map(|s| {
                                            s.sequence.as_ref().map(|s| s.as_str().to_string())
                                        }));
                                    }
                                }
                            }
                        }
                    }
                }
                k if k == AnimationGraphAssetKind::KIND => graph_stack.push(r.id),
                _ => {}
            }
        }
    }
    if !slots.is_empty() {
        if let Some(index) = &index {
            for (id, _) in index
                .assets_of_kind(AnimationMontageAssetKind::KIND)
                .unwrap_or_default()
            {
                let Some(montage) = source.montage(&id) else {
                    continue;
                };
                if montage
                    .tracks
                    .iter()
                    .any(|t| slots.contains(&(t.slot.clone(), t.group.clone())))
                {
                    sequences.extend(
                        montage
                            .segments()
                            .filter_map(|s| s.sequence.as_ref().map(|s| s.as_str().to_string())),
                    );
                    montages.push(montage);
                }
            }
        }
    }
    let items = sequences
        .into_iter()
        .map(|id| {
            let origin = index
                .as_ref()
                .and_then(|i| {
                    i.path_for_asset_id_kind(
                        pulsar_reflection::AnimationSequenceAssetKind::KIND,
                        &id,
                    )
                    .ok()
                    .flatten()
                })
                .map(|p| root.join(p))
                .unwrap_or_else(|| std::path::PathBuf::from(&id));
            let loaded = match source.sequence(&id) {
                Some(seq) => Ok((*seq).clone()),
                None => Err("the sequence could not be loaded".to_string()),
            };
            (origin, loaded)
        })
        .collect();
    let mut catalog = catalog_from(items, catalog);
    // what the Montages own: their notifies and states, and their lifecycle events
    for montage in &montages {
        let id = montage.id.as_str();
        let name = if montage.name.is_empty() {
            id.chars().take(8).collect::<String>()
        } else {
            montage.name.clone()
        };
        let short = |item: &str| item.chars().take(8).collect::<String>();
        for notify in &montage.notifies {
            catalog.events.push((
                format!("{name}.{} [{}]", notify.name, short(&notify.id)),
                montage_notify_descriptor(id, notify),
            ));
        }
        for state in &montage.notify_states {
            catalog.events.push((
                format!("{name}.{} [{}]", state.name, short(&state.id)),
                montage_notify_state_descriptor(id, state),
            ));
        }
        for kind in MONTAGE_LIFECYCLE_KINDS {
            catalog.events.push((
                format!("{name} {}", kind.replace('_', " ")),
                montage_lifecycle_descriptor(id, kind),
            ));
        }
    }
    // the state machine events of every graph the component plays
    for id in &graphs_seen {
        if !assets.contains(id) {
            continue;
        }
        let Some(graph) = source.graph(id) else {
            continue;
        };
        if !graph.graphs().any(|(_, kind, _)| {
            kind == skeletal_assets::anim_graph::catalogue::GraphKind::StateMachine
        }) {
            continue;
        }
        let name = if graph.name.is_empty() {
            id.chars().take(8).collect::<String>()
        } else {
            graph.name.clone()
        };
        for kind in StateEventKind::ALL {
            catalog.events.push((
                format!("{name} state {}", kind.name().replace('_', " ")),
                anim_state_descriptor(id, kind),
            ));
        }
    }
    catalog.events.sort_by_key(|(_, descriptor)| descriptor.id);
    catalog
}

/// Something an animator raised, as its step left it. What a listener is told of it is
/// made when there is one: most of what a crowd raises is heard by nobody.
#[derive(Debug)]
enum Raised {
    /// A notify, or a phase of a notify state, from a playback instance.
    Played(NotifyOccurrence),
    /// `kind` is one of [`MONTAGE_LIFECYCLE_KINDS`]: `interrupted` is the extra event
    /// raised after `ended` when the result is an interruption.
    Montage {
        event: MontageEvent,
        kind: &'static str,
    },
    /// A state machine event of the graph the component plays.
    State { event: StateEvent, graph_id: String },
}

/// One occurrence waiting for delivery through the component's event channel.
#[derive(Debug)]
struct PendingNotify {
    raised: Raised,
    generation: i64,
    generic_accepted: bool,
}

fn payload_values(fields: &[NotifyField]) -> impl Iterator<Item = DynValue> + '_ {
    fields.iter().map(|field| match &field.value {
        NotifyValue::Bool(v) => DynValue::Bool(*v),
        NotifyValue::Int(v) => DynValue::I64(*v),
        NotifyValue::Float(v) => DynValue::F64(*v),
        NotifyValue::String(v) => DynValue::Str(v.clone()),
    })
}

impl PendingNotify {
    fn new(raised: Raised, generation: i64) -> Self {
        Self {
            raised,
            generation,
            generic_accepted: false,
        }
    }

    /// The event of `AnimationComponent` that shows this occurrence, whatever raised it.
    fn generic_name(&self) -> &'static str {
        match &self.raised {
            Raised::Played(_) => "AnimationComponent.animation_notify",
            Raised::Montage { kind, .. } => match *kind {
                "started" => "AnimationComponent.montage_started",
                "blended_in" => "AnimationComponent.montage_blended_in",
                "section_changed" => "AnimationComponent.montage_section_changed",
                "blending_out" => "AnimationComponent.montage_blending_out",
                "ended" => "AnimationComponent.montage_ended",
                _ => "AnimationComponent.montage_interrupted",
            },
            Raised::State { event, .. } => match event.kind {
                StateEventKind::Entered => "AnimationComponent.anim_state_entered",
                StateEventKind::Exited => "AnimationComponent.anim_state_exited",
                StateEventKind::TransitionStarted => "AnimationComponent.anim_transition_started",
                StateEventKind::TransitionCompleted => {
                    "AnimationComponent.anim_transition_completed"
                }
            },
        }
    }

    fn publish_generic(
        &self,
        events: &pulsar_world_registry::ComponentEventWriter<'_>,
    ) -> Result<(), String> {
        match &self.raised {
            Raised::Played(occurrence) => {
                events.animation_notify(notify_event(occurrence, self.generation))
            }
            Raised::Montage { event, kind } => {
                let event = lifecycle_event(event, kind, self.generation);
                match *kind {
                    "started" => events.montage_started(event),
                    "blended_in" => events.montage_blended_in(event),
                    "section_changed" => events.montage_section_changed(event),
                    "blending_out" => events.montage_blending_out(event),
                    "ended" => events.montage_ended(event),
                    _ => events.montage_interrupted(event),
                }
            }
            Raised::State { event, graph_id } => {
                let data = state_event(event, graph_id, self.generation);
                match event.kind {
                    StateEventKind::Entered => events.anim_state_entered(data),
                    StateEventKind::Exited => events.anim_state_exited(data),
                    StateEventKind::TransitionStarted => events.anim_transition_started(data),
                    StateEventKind::TransitionCompleted => events.anim_transition_completed(data),
                }
            }
        }
    }

    /// Whom the asset's own event is for.
    fn target(&self) -> &NotifyTarget {
        match &self.raised {
            Raised::Played(occurrence) => occurrence.target(),
            Raised::Montage { .. } | Raised::State { .. } => &NotifyTarget::Self_,
        }
    }

    /// The asset's own event `id`, as raised by `source` for `target`.
    fn authored(&self, id: u64, target: Entity, source: Entity) -> DynEvent {
        let mut fields = vec![DynValue::U64(target.bits()), DynValue::U64(source.bits())];
        match &self.raised {
            Raised::Played(occurrence) => {
                let event = notify_event(occurrence, self.generation);
                fields.extend([
                    DynValue::Str(event.sequence_id),
                    DynValue::Str(event.notify_id),
                    DynValue::Str(event.notify_name),
                    DynValue::F64(event.clip_time),
                    DynValue::F64(event.playback_time),
                    DynValue::I64(event.cycle),
                    DynValue::I64(event.generation),
                    DynValue::I64(event.playback_instance),
                    DynValue::Str(event.notify_phase),
                    DynValue::F64(event.tick_delta),
                    DynValue::Str(event.end_reason),
                    DynValue::Str(event.source_kind),
                ]);
                fields.extend(payload_values(occurrence.fields()));
            }
            Raised::Montage { event, kind } => {
                let data = lifecycle_event(event, kind, self.generation);
                fields.extend([
                    DynValue::Str(data.montage_id),
                    DynValue::I64(data.instance),
                    DynValue::Str(data.section_from),
                    DynValue::Str(data.section_to),
                    DynValue::Str(data.result),
                    DynValue::I64(data.interrupted_by),
                    DynValue::I64(data.generation),
                ]);
            }
            Raised::State { event, graph_id } => {
                let data = state_event(event, graph_id, self.generation);
                fields.extend([
                    DynValue::Str(data.graph_id),
                    DynValue::Str(data.machine),
                    DynValue::Str(data.state),
                    DynValue::Str(data.from_state),
                    DynValue::Str(data.to_state),
                    DynValue::Str(data.transition),
                    DynValue::I64(data.generation),
                ]);
            }
        }
        DynEvent::new(id, fields)
    }
}

fn notify_event(occurrence: &NotifyOccurrence, generation: i64) -> AnimationNotifyEvent {
    AnimationNotifyEvent {
        sequence_id: occurrence.owner.id(),
        notify_id: occurrence.id().to_owned(),
        notify_name: occurrence.name().to_owned(),
        clip_time: occurrence.asset_time() as f64,
        playback_time: occurrence.position,
        cycle: occurrence.cycle,
        generation,
        playback_instance: occurrence.instance as i64,
        notify_phase: occurrence.phase.name().to_owned(),
        tick_delta: occurrence.delta as f64,
        end_reason: occurrence.end_reason.map_or("", EndReason::name).to_owned(),
        source_kind: occurrence.owner.kind().to_owned(),
    }
}

fn lifecycle_event(event: &MontageEvent, kind: &str, generation: i64) -> MontageLifecycleEvent {
    let mut data = MontageLifecycleEvent {
        montage_id: event.montage.clone(),
        instance: event.handle.0 as i64,
        generation,
        ..Default::default()
    };
    match &event.kind {
        MontageEventKind::SectionChanged { from, to } => {
            data.section_from = from.clone().unwrap_or_default();
            data.section_to = to.clone();
        }
        MontageEventKind::Ended(result) => {
            data.result = montage_result_name(*result).to_owned();
            if let MontageResult::Interrupted { by } = result {
                data.interrupted_by = by.0 as i64;
            }
        }
        _ => {}
    }
    if kind == "interrupted" {
        data.result = "interrupted".to_owned();
    }
    data
}

fn state_event(event: &StateEvent, graph_id: &str, generation: i64) -> AnimStateEvent {
    AnimStateEvent {
        graph_id: graph_id.to_owned(),
        machine: event.machine.clone(),
        state: event.state.clone(),
        from_state: event.from_state.clone(),
        to_state: event.to_state.clone(),
        transition: event.transition.clone(),
        generation,
    }
}

/// The ids of the assets' own events raised in one flush, each made and registered on
/// the session's hub once however many animators raised it.
#[derive(Default)]
struct RaisedIds {
    /// By the address of the asset, held so it stays its own, and the item in it.
    played: HashMap<(usize, NotifyItem), (NotifyOwner, u64)>,
    /// By asset id, then kind of event.
    named: HashMap<String, Vec<(&'static str, u64)>>,
}

impl RaisedIds {
    fn of(&mut self, raised: &Raised, hub: &EventHub) -> u64 {
        match raised {
            Raised::Played(occurrence) => {
                let key = (occurrence.owner.address(), occurrence.item);
                let (_, id) = self.played.entry(key).or_insert_with(|| {
                    let id = register(hub, occurrence_descriptor(occurrence));
                    (occurrence.owner.clone(), id)
                });
                *id
            }
            Raised::Montage { event, kind } => self.named(&event.montage, kind, || {
                register(hub, montage_lifecycle_descriptor(&event.montage, kind))
            }),
            Raised::State { event, graph_id } => self.named(graph_id, event.kind.name(), || {
                register(hub, anim_state_descriptor(graph_id, event.kind))
            }),
        }
    }

    fn named(&mut self, asset: &str, kind: &'static str, id: impl FnOnce() -> u64) -> u64 {
        if !self.named.contains_key(asset) {
            self.named.insert(asset.to_owned(), Vec::new());
        }
        let kinds = self.named.get_mut(asset).expect("inserted above");
        if let Some((_, id)) = kinds.iter().find(|(known, _)| *known == kind) {
            return *id;
        }
        let id = id();
        kinds.push((kind, id));
        id
    }
}

fn occurrence_descriptor(occurrence: &NotifyOccurrence) -> EventDescriptor {
    match (&occurrence.owner, occurrence.item) {
        (NotifyOwner::Sequence(s), NotifyItem::Notify(i)) => {
            animation_notify_descriptor(s, &s.features.notifies[i])
        }
        (NotifyOwner::Sequence(s), NotifyItem::State(i)) => {
            animation_notify_state_descriptor(s, &s.features.notify_states[i])
        }
        (NotifyOwner::Montage(m), NotifyItem::Notify(i)) => {
            montage_notify_descriptor(&m.id, &m.notifies[i])
        }
        (NotifyOwner::Montage(m), NotifyItem::State(i)) => {
            montage_notify_state_descriptor(&m.id, &m.notify_states[i])
        }
    }
}

/// Put `descriptor` on the hub, where a script may look for it, and give its id. One
/// that conflicts with the session's keeps its id: publishing it is what fails.
fn register(hub: &EventHub, descriptor: EventDescriptor) -> u64 {
    let id = descriptor.id;
    if let Err(error) = hub.register(descriptor, EventCategory::Custom("Animation".into())) {
        tracing::warn!(%error, "animation notify schema conflicts with the running session");
    }
    id
}

fn montage_result_name(result: MontageResult) -> &'static str {
    match result {
        MontageResult::Completed => "completed",
        MontageResult::Interrupted { .. } => "interrupted",
        MontageResult::Stopped => "stopped",
        MontageResult::Cancelled => "cancelled",
    }
}

/// What the animation phase read of one animator before it steps.
struct Prepared {
    instance: Entity,
    owner: Option<Entity>,
    live: bool,
    driven: Arc<Driven>,
    /// The leader's mesh and skeleton, where the animator has not followed it.
    binding: Option<helio_component::skinning::SkinBinding>,
    /// How much of the view its largest mesh spans.
    span: Option<f32>,
    /// Where it is, for one whose graph follows how it moves.
    stand: Option<Stand>,
    held: skeletal_assets::runtime::anim_instance::Held,
}

/// What one animator's step leaves for the world.
struct Stepped {
    moved: Option<RootMotion>,
    shown: Option<Shown>,
}

enum Shown {
    Own(ShownPose),
    Shared(Arc<SharedPose>),
}

/// Which meshes animators drove in the last phase, as one number.
#[derive(Default)]
struct DrivenBefore(std::sync::atomic::AtomicU64);

/// Animators that take their step in one piece: under a millisecond. Every
/// piece wakes the cores again, so more and smaller ones cost the tick.
const PIECE: usize = 4096;

/// The animation phase of `delta_seconds` in one go: every piece of an
/// [`AnimationPhase`].
pub fn run_animation_phase(world: &mut World, delta_seconds: f32) {
    let mut phase = AnimationPhase::new(delta_seconds);
    while phase.go_on(world).is_continue() {}
}

/// One animation phase: advance every live animator, show its pose on the
/// skinned mesh it drives and move its owner by the root motion the
/// component's mode selects. The engine tick runs it **before** the ECS
/// schedule, so physics reads this frame's evaluated pose and owner transform;
/// gameplay and script writes to graph parameters made later in the frame
/// apply next frame.
///
/// Characters too small to tell apart show one pose together (`share.rs`).
/// Everything runs on every core but the few things that change what the world
/// holds, and several animators on one object, which move it in their order.
///
/// It is done in pieces ([`go_on`](Self::go_on)), between which others may
/// have the world. What can be seen changes in the last piece alone, for
/// everyone at once: nobody has moved and still shows the pose of before.
pub struct AnimationPhase {
    seconds: f32,
    next: Piece,
    prepared: Vec<Prepared>,
    /// How many of `prepared` have had their turn to step.
    turns: usize,
    /// What their steps left, a list of each piece, by their place in
    /// `prepared`: kept as the cores wrote them.
    stepped: Vec<Vec<(usize, Stepped)>>,
    threshold: f32,
}

enum Piece {
    Prepare,
    Settle,
    Steps,
    Show,
}

impl AnimationPhase {
    pub fn new(seconds: f32) -> Self {
        Self {
            seconds,
            next: Piece::Prepare,
            prepared: Vec::new(),
            turns: 0,
            stepped: Vec::new(),
            threshold: 0.0,
        }
    }

    /// Do the next piece. `Break`: it was the last. An animator that is gone
    /// since the piece before is passed over.
    pub fn go_on(&mut self, world: &mut World) -> ControlFlow<()> {
        profiling::profile_scope!("Animation::phase");
        self.next = match self.next {
            Piece::Prepare => {
                self.prepare(world);
                Piece::Settle
            }
            Piece::Settle => {
                self.settle(world);
                Piece::Steps
            }
            Piece::Steps => {
                self.step_some(world);
                if self.turns < self.prepared.len() {
                    Piece::Steps
                } else {
                    Piece::Show
                }
            }
            Piece::Show => {
                self.show(world);
                return ControlFlow::Break(());
            }
        };
        ControlFlow::Continue(())
    }

    fn prepare(&mut self, world: &World) {
        profiling::profile_scope!("Animation::prepare");
        let meshes = helio_component::skinning::skinned_mesh_access();
        let seconds = self.seconds;
        world.extension::<SharedPoses>().begin();
        let players: Vec<(Entity, Option<Arc<Driven>>)> = world
            .query::<&AnimationComponent>()
            .map(|(entity, player)| (entity, player.anim.driven.clone()))
            .collect();
        self.prepared = players
            .into_par_iter()
            .map(|(instance, known)| prepare(world, meshes, instance, known, seconds))
            .collect();
    }

    /// What concerns all of them together, before anyone's step.
    fn settle(&mut self, world: &mut World) {
        profiling::profile_scope!("Animation::settle");
        for prepared in &self.prepared {
            // A change the world hears of: its assets load by it.
            if let Some(binding) = &prepared.binding
                && let Some(mut player) = world.get_mut::<AnimationComponent>(prepared.instance)
            {
                player.follow_mesh(Some(binding.clone()));
            }
        }
        self.threshold = super::share::threshold(self.prepared.iter().filter_map(|p| p.span));
        for (turn, player) in players_of(world, &self.prepared, 0..self.prepared.len()) {
            player.anim.steps = self.prepared[turn].live;
        }
        course::follow(world, self.seconds);
        say_and_follow_montages(world, &self.prepared, self.seconds);
    }

    fn step_some(&mut self, world: &mut World) {
        profiling::profile_scope!("Animation::steps");
        let shared = world.extension::<SharedPoses>();
        let turns = self.turns..self.prepared.len().min(self.turns + PIECE);
        self.turns = turns.end;
        let (prepared, threshold, seconds) = (&self.prepared, self.threshold, self.seconds);
        let stepped = players_of(world, prepared, turns)
            .into_par_iter()
            .map(|(turn, player)| {
                let prepared = &prepared[turn];
                let stepped = player.phase(turn as u32, prepared, threshold, &shared, seconds);
                (turn, stepped)
            })
            .collect();
        self.stepped.push(stepped);
    }

    fn show(&mut self, world: &mut World) {
        move_owners(world, &self.prepared, &self.stepped);
        profiling::profile_scope!("Animation::show");
        let mut own = Vec::new();
        let mut together = Vec::new();
        for (turn, stepped) in self.stepped.drain(..).flatten() {
            let driven = &self.prepared[turn].driven.set.meshes;
            match stepped.shown {
                Some(Shown::Own(pose)) => own.extend(own_poses(driven, pose)),
                Some(Shown::Shared(pose)) => {
                    together.extend(driven.iter().map(|mesh| (*mesh, pose.clone())));
                }
                None => {}
            }
        }
        // The meshes any animator drives: the others hold their own pose.
        if let Some(access) = helio_component::skinning::skinned_mesh_access() {
            (access.show_poses)(world, own);
            (access.show_shared)(world, &together);
            let driven = self.prepared.iter().flat_map(|p| &p.driven.set.meshes);
            let all = driven.clone().fold(1u64, |sum, mesh| {
                sum.wrapping_add((mesh.bits() + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15))
            });
            let before = world.extension::<DrivenBefore>();
            if before.0.swap(all, std::sync::atomic::Ordering::Relaxed) != all {
                (access.set_animated)(world, &driven.copied().collect());
            }
        }
    }
}

/// A multiplayer server says what its animators play; a player's machine
/// does as it says.
fn say_and_follow_montages(world: &mut World, prepared: &[Prepared], seconds: f32) {
    let authority = pulsar_class::replication::has_authority(world);
    for (turn, player) in players_of(world, prepared, 0..prepared.len()) {
        if !prepared[turn].live {
            continue;
        }
        if authority {
            player.say_montages(seconds);
        } else {
            player.follow_montages(seconds);
        }
    }
}

/// The animators of `prepared[range]` that are still there, in its order, each
/// with its place in it.
fn players_of<'w>(
    world: &'w mut World,
    prepared: &[Prepared],
    range: Range<usize>,
) -> Vec<(usize, &'w mut AnimationComponent)> {
    let asked = prepared[range.clone()].iter().map(|p| p.instance);
    let in_place = world
        .query::<&AnimationComponent>()
        .skip(range.start)
        .take(range.len())
        .map(|(instance, _)| instance)
        .eq(asked.clone());
    let players = world.query_mut::<&mut AnimationComponent>();
    if in_place {
        return range
            .clone()
            .zip(players.skip(range.start).map(|(_, player)| player))
            .collect();
    }
    // The world changed since they were prepared: one is gone, or something was
    // added to a player's own object.
    let places: HashMap<Entity, usize> = asked.zip(range).collect();
    let mut players: Vec<_> = players
        .filter_map(|(instance, player)| Some((*places.get(&instance)?, player)))
        .collect();
    players.sort_by_key(|(turn, _)| *turn);
    players
}

/// Move the objects of the animators whose motion moves them.
fn move_owners(world: &mut World, prepared: &[Prepared], stepped: &[Vec<(usize, Stepped)>]) {
    profiling::profile_scope!("Animation::move");
    let shared: &World = world;
    let moves = |(turn, stepped): &(usize, Stepped)| {
        let (Some(delta), Some(owner)) = (&stepped.moved, prepared[*turn].owner) else {
            return None;
        };
        apply_root_motion(shared, owner, delta).map(|by| (owner, by))
    };
    let alone = |turn: usize| !prepared[turn].driven.set.together;
    let mut drawn: Vec<_> = (stepped.par_iter().flatten())
        .filter(|(turn, _)| alone(*turn))
        .filter_map(moves)
        .collect();
    // Several on one object move it one after the other, in their order.
    drawn.extend(
        (stepped.iter().flatten())
            .filter(|(turn, _)| !alone(*turn))
            .filter_map(moves),
    );
    for (owner, by) in drawn {
        if let Some(mut waiting) = world.get_mut::<Drawn>(owner) {
            waiting.add(by);
        }
    }
}

/// Read what animator `instance` drives, its last answer being `known`, for a
/// phase of `seconds`.
fn prepare(
    world: &World,
    meshes: Option<&SkinnedMeshAccess>,
    instance: Entity,
    known: Option<Arc<Driven>>,
    seconds: f32,
) -> Prepared {
    let link = world
        .get::<pulsar_world_registry::pulsar_scene_model::ComponentOwner>(instance)
        .map(|link| (link.is_enabled(), link.entity()));
    let live = link.is_some_and(|(enabled, owner)| enabled && world.is_alive(owner));
    let driven = match (meshes, known) {
        (Some(access), Some(known)) if known.holds(world, access) => known,
        (Some(access), _) => Arc::new(Driven::find(world, access, instance)),
        (None, _) => Arc::default(),
    };
    let player = world.get::<AnimationComponent>(instance);
    // follow the mesh it drives; with none (or no meshes) it keeps what
    // it plays on
    let binding =
        meshes
            .zip(driven.set.leader)
            .zip(player)
            .and_then(|((access, leader), player)| {
                let followed = player.anim.driven.as_ref();
                if followed.is_some_and(|before| Arc::ptr_eq(before, &driven)) {
                    return None;
                }
                let binding = (access.binding)(world, leader)?;
                let skeleton = player.skeleton.as_ref().map(|s| s.as_str());
                (player.mesh != binding.mesh || skeleton != binding.skeleton.as_deref())
                    .then_some(binding)
            });
    let span = meshes.and_then(|access| {
        let spans = driven.set.meshes.iter();
        spans
            .filter_map(|mesh| (access.span)(world, *mesh))
            .reduce(f32::max)
    });
    let follows = live && player.is_some_and(|player| player.asks_where_it_is(seconds));
    let stand = link
        .filter(|_| follows)
        .and_then(|(_, owner)| course::stand(world, owner));
    let held = link
        .filter(|_| follows)
        .map(|(_, owner)| course::held(world, owner))
        .unwrap_or_default();
    Prepared {
        instance,
        owner: link.map(|(_, owner)| owner),
        live,
        driven,
        binding,
        span,
        stand,
        held,
    }
}

impl AnimationComponent {
    /// Its part of the animation phase, on any core.
    fn phase(
        &mut self,
        turn: u32,
        prepared: &Prepared,
        threshold: f32,
        shared: &SharedPoses,
        seconds: f32,
    ) -> Stepped {
        self.anim.turn = turn;
        if !prepared.live && self.anim.started {
            self.animation_phase_stopped();
        }
        let before = self.anim.driven.as_ref();
        if before.is_none_or(|before| !Arc::ptr_eq(before, &prepared.driven)) {
            self.anim.driven = Some(prepared.driven.clone());
            self.note_driven_meshes(&prepared.driven.set.meshes);
        }
        let mut moved = None;
        if prepared.live {
            self.plan_share(prepared.span, threshold);
            if let Some(seconds) = self.clocks_due(seconds) {
                self.follow_motion(prepared.stand, prepared.held, seconds);
                // a failed suffix is retried in the next AfterScripts publication phase.
                self.animation_phase_step(seconds);
                self.find_shared(shared);
                moved = self.take_root_motion();
            }
        }
        let own = self.take_shown_pose();
        let shown = own
            .map(Shown::Own)
            .or_else(|| self.take_shared().map(Shown::Shared));
        Stepped { moved, shown }
    }
}

/// What an animator drives and what that was read from, so that it is looked
/// up again only when one of those changed.
#[derive(Clone, Debug, Default)]
pub(crate) struct Driven {
    set: DrivenMeshes,
    owner: Option<Entity>,
    /// The components of its owner.
    attached: SmallVec<[Entity; 4]>,
    /// Its owner's skinned meshes and what each is bound to.
    bound: SmallVec<[(Entity, Option<u64>); 1]>,
}

impl Driven {
    fn find(world: &World, access: &SkinnedMeshAccess, instance: Entity) -> Self {
        use pulsar_world_registry::pulsar_scene_model::attachments;
        let owner = attachments::owner_of(world, instance);
        let attached = owner.map_or_else(Vec::new, |owner| attachments::instances(world, owner));
        let attached = SmallVec::from_vec(attached);
        let bound = attached
            .iter()
            .map(|mesh| (*mesh, (access.bound)(world, *mesh)))
            .filter(|(_, bound)| bound.is_some())
            .collect();
        Self {
            set: driven_meshes(world, access, instance),
            owner,
            attached,
            bound,
        }
    }

    /// Whether it would be found the same again.
    fn holds(&self, world: &World, access: &SkinnedMeshAccess) -> bool {
        use pulsar_world_registry::pulsar_scene_model::attachments::ComponentAttachments;
        let Some(owner) = self.owner else {
            return false;
        };
        world
            .get::<ComponentAttachments>(owner)
            .is_some_and(|list| list.0[..] == self.attached[..])
            && self
                .bound
                .iter()
                .all(|(mesh, bound)| (access.bound)(world, *mesh) == *bound)
    }
}

/// The skinned meshes one animator drives.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct DrivenMeshes {
    /// The mesh whose skeleton the animator plays on.
    leader: Option<Entity>,
    /// Every mesh that shows the animator's pose (the leader included).
    meshes: SmallVec<[Entity; 1]>,
    /// Its object has other animators too.
    together: bool,
}

/// Which of an owner's skinned meshes (by ordinal, `None` for one with no
/// skeleton) animator number `animator` of `animators` drives. The animator's
/// leader is the mesh at its own ordinal (else the first skinned mesh); every
/// other mesh bound to the leader's skeleton shows the pose too (a modular
/// character: body, head and gear on one skeleton). A mesh at another
/// animator's ordinal stays that animator's; the remaining meshes go to the
/// lowest animator on their skeleton, so no mesh has two animators.
fn assign_meshes(
    skeletons: &[Option<&str>],
    animator: usize,
    animators: usize,
) -> (Option<usize>, Vec<usize>) {
    let leader = match skeletons.get(animator) {
        Some(Some(_)) => Some(animator),
        _ => skeletons.iter().position(Option::is_some),
    };
    let Some(leader) = leader else {
        return (None, Vec::new());
    };
    let skeleton = skeletons[leader];
    let lowest_on_skeleton = (0..animators.min(skeletons.len()))
        .find(|&k| skeletons[k] == skeleton)
        .unwrap_or(animator);
    let mut driven = vec![leader];
    for (index, other) in skeletons.iter().enumerate() {
        if index == leader || other.is_none() || *other != skeleton {
            continue;
        }
        let claimed = index < animators;
        if !claimed && animator == lowest_on_skeleton {
            driven.push(index);
        }
    }
    driven.sort_unstable();
    (Some(leader), driven)
}

/// A guard on the ordinal walk of an owner's meshes.
const MAX_DRIVEN_MESHES: usize = 256;

/// The skinned meshes animator `instance` drives (see [`assign_meshes`]), or the
/// mesh on `instance` itself.
fn driven_meshes(
    world: &World,
    access: &helio_component::skinning::SkinnedMeshAccess,
    instance: Entity,
) -> DrivenMeshes {
    use pulsar_world_registry::pulsar_scene_model::attachments;
    let Some(owner) = attachments::owner_of(world, instance) else {
        return match (access.instance)(world, instance, 0) {
            Some(mesh) => DrivenMeshes {
                leader: Some(mesh),
                meshes: SmallVec::from_buf([mesh]),
                together: false,
            },
            None => DrivenMeshes::default(),
        };
    };
    let animators: Vec<Entity> = attachments::instances(world, owner)
        .into_iter()
        .filter(|other| {
            attachments::meta(world, *other)
                .is_some_and(|meta| meta.class_name == super::ANIMATION_COMPONENT)
        })
        .collect();
    let Some(ordinal) = animators.iter().position(|other| *other == instance) else {
        return DrivenMeshes::default();
    };
    // every skinned mesh of the owner, in ordinal order
    let mut entities = Vec::new();
    let mut bindings = Vec::new();
    while entities.len() < MAX_DRIVEN_MESHES {
        let Some(mesh) = (access.instance)(world, owner, entities.len() as u32) else {
            break;
        };
        entities.push(mesh);
        bindings.push((access.binding)(world, mesh).and_then(|b| b.skeleton));
    }
    let skeletons: Vec<Option<&str>> = bindings.iter().map(|s| s.as_deref()).collect();
    let (leader, driven) = assign_meshes(&skeletons, ordinal, animators.len());
    DrivenMeshes {
        leader: leader.map(|i| entities[i]),
        meshes: driven.into_iter().map(|i| entities[i]).collect(),
        together: animators.len() > 1,
    }
}

/// Bring animator `instance` onto the skeleton of the mesh it drives, as the
/// animation phase does: a sequence poses it where no phase runs.
pub(crate) fn follow_driven_mesh(world: &mut World, instance: Entity) {
    let Some(access) = helio_component::skinning::skinned_mesh_access() else {
        return;
    };
    let Some(leader) = driven_meshes(world, access, instance).leader else {
        return;
    };
    if let Some(binding) = (access.binding)(world, leader)
        && let Some(mut player) = world.get_mut::<AnimationComponent>(instance)
    {
        player.follow_mesh(Some(binding));
    }
}

/// Show animator `instance`'s pose on every mesh it drives now, if it changed (a
/// physics rig drove or released bones after the animation phase).
pub fn show_pose(world: &mut World, instance: Entity) {
    let Some(access) = helio_component::skinning::skinned_mesh_access() else {
        return;
    };
    let driven = driven_meshes(world, access, instance);
    if driven.meshes.is_empty() {
        return;
    }
    let shown = world
        .get_mut::<AnimationComponent>(instance)
        .and_then(|mut player| {
            player.note_driven_meshes(&driven.meshes);
            player.take_shown_pose()
        });
    if let Some(pose) = shown {
        (access.show_poses)(world, own_poses(&driven.meshes, pose));
    }
}

/// One pose on each of `meshes`.
fn own_poses(meshes: &[Entity], shown: ShownPose) -> Vec<OwnPose> {
    let ShownPose {
        bones,
        pose,
        curves,
    } = shown;
    let one = |instance: Entity, pose| OwnPose {
        instance,
        bones: bones.clone(),
        pose,
        curves: curves.clone(),
    };
    let Some((last, others)) = meshes.split_last() else {
        return Vec::new();
    };
    let mut shown: Vec<OwnPose> = others.iter().map(|m| one(*m, pose.clone())).collect();
    shown.push(one(*last, pose));
    shown
}

/// Move `owner` by a root-motion delta in its own local frame. What is left
/// for its movement steps to walk is returned, in the world's axes. Moving is
/// subject to the same gates as script moves (`Static` objects stay put); a
/// refused move drops the delta.
///
/// Over a network the server decides where things are. What it moves here
/// ([`Mirrored`]) is not moved by its animation too. A character a player
/// controls is turned here, but how far it goes is left in [`Drawn`] for the
/// steps that move it on both machines.
///
/// [`Mirrored`]: pulsar_world_registry::pulsar_scene_model::motion::Mirrored
/// [`Drawn`]: pulsar_world_registry::pulsar_scene_model::motion::Drawn
fn apply_root_motion(
    world: &World,
    owner: Entity,
    delta: &skeletal_assets::runtime::pose::RootMotion,
) -> Option<[f32; 3]> {
    use pulsar_world_registry::pulsar_scene_model::components::{Transform, TransformValue};
    if let Err(reason) =
        pulsar_world_registry::pulsar_scene_model::motion::ensure_can_move(world, owner)
    {
        tracing::debug!(%reason, "root motion not applied");
        return None;
    }
    if world.get::<Mirrored>(owner).is_some() {
        return None;
    }
    let Ok(current) = world.shared_view().read::<Transform>(owner) else {
        return None;
    };
    let (position, rotation) = skeletal_assets::runtime::rootmotion::advance_transform(
        current.position,
        current.rotation,
        current.scale,
        delta,
    );
    let mut position = position;
    let mut drawn = None;
    if world.get::<Drawn>(owner).is_some() {
        drawn = Some(std::array::from_fn(|i| {
            (position[i] - current.position[i]) as f32
        }));
        position = current.position;
    }
    if position != current.position || rotation != current.rotation {
        let moved = |value: &mut TransformValue| {
            value.position = position;
            value.rotation = rotation;
        };
        // It was there a moment ago, and nothing removes it meanwhile.
        let _ = world.shared_view().update::<Transform>(owner, moved);
    }
    drawn
}

/// The assets the animators of a world play that can raise events, by address,
/// each with the first descriptor the session's hub has of it.
#[derive(Default)]
struct RegisteredEvents(Mutex<HashMap<usize, Registered>>);

struct Registered {
    /// Held, so its address stays its own.
    _asset: PlayedAsset,
    descriptor: Option<Arc<EventDescriptor>>,
}

/// An asset whose events scripts may subscribe to before the first is raised.
enum PlayedAsset {
    Sequence(Arc<AnimSeqAsset>),
    Montage(Arc<CompiledMontage>),
}

impl PlayedAsset {
    fn address(&self) -> usize {
        match self {
            Self::Sequence(sequence) => Arc::as_ptr(sequence) as usize,
            Self::Montage(montage) => Arc::as_ptr(montage) as usize,
        }
    }

    fn register(&self, hub: &EventHub) -> Result<(), String> {
        match self {
            Self::Sequence(sequence) => register_animation_notifies(sequence, hub),
            Self::Montage(montage) => register_montage_events(montage, hub),
        }
    }

    /// One descriptor it registers: none when it raises nothing.
    fn first_descriptor(&self) -> Option<u64> {
        match self {
            Self::Sequence(sequence) => {
                let features = &sequence.features;
                let notify = features.notifies.first();
                notify
                    .map(animation_notify_descriptor_id(sequence))
                    .or_else(|| {
                        let state = features.notify_states.first()?;
                        Some(animation_notify_state_descriptor(sequence, state).id)
                    })
            }
            Self::Montage(montage) => {
                let kind = MONTAGE_LIFECYCLE_KINDS.first()?;
                Some(montage_lifecycle_descriptor(&montage.id, kind).id)
            }
        }
    }
}

/// Make the events of what the live animators play known to the session, before
/// its scripts run. An asset is registered once per session however many
/// animators play it.
pub fn register_notify_events(world: &World, hub: &EventHub) {
    profiling::profile_scope!("Animation::register_notify_events");
    let mut played: HashMap<usize, PlayedAsset> = HashMap::new();
    for (_, player) in world.query::<&AnimationComponent>() {
        if !player.anim.steps {
            continue;
        }
        let sequence = player.loaded_animation.iter().cloned();
        let instance = player.anim.instance.iter();
        let montages = instance.flat_map(|instance| instance.montages.instances());
        played.extend(
            sequence
                .map(PlayedAsset::Sequence)
                .chain(montages.map(|montage| PlayedAsset::Montage(montage.montage.clone())))
                .map(|asset| (asset.address(), asset)),
        );
    }
    let registered = world.extension::<RegisteredEvents>();
    let mut registered = registered.0.lock().unwrap_or_else(PoisonError::into_inner);
    registered.retain(|address, _| played.contains_key(address));
    for (address, asset) in played {
        // A world can outlive a session: the hub must still have what it was given.
        let known = registered.get(&address).is_some_and(|before| {
            before.descriptor.as_ref().is_none_or(|old| {
                hub.descriptor(old.id)
                    .is_some_and(|current| Arc::ptr_eq(old, &current))
            })
        });
        if known {
            continue;
        }
        if let Err(error) = asset.register(hub) {
            tracing::warn!(%error, "could not register animation notifies");
        }
        let descriptor = asset.first_descriptor().and_then(|id| hub.descriptor(id));
        registered.insert(
            address,
            Registered {
                _asset: asset,
                descriptor,
            },
        );
    }
}

/// called after scripts release World, immediately before the AfterScripts flush.
/// object references are resolved from the source owner's current script instance.
/// A component that was disabled keeps the events its teardown produced (state
/// ends, cancelled Montages) as long as its owner lives.
pub fn flush_animation_notifies(
    world: &mut World,
    hub: &EventHub,
    resolve: impl Fn(Entity, &str) -> Option<Entity>,
) {
    let players: Vec<_> = world
        .query::<&AnimationComponent>()
        .filter(|(_, player)| player.notify_playback.has_pending())
        .map(|(entity, _)| entity)
        .collect();
    let mut ids = RaisedIds::default();
    let mut targets = Vec::new();
    for instance in players {
        let Some(link) =
            world.get::<pulsar_world_registry::pulsar_scene_model::ComponentOwner>(instance)
        else {
            continue;
        };
        let owner = link.entity();
        let enabled = link.is_enabled();
        let alive = world.is_alive(owner);
        let mut player = world.get_mut::<AnimationComponent>(instance).unwrap();
        if !alive {
            player.notify_playback.pending.clear();
            continue;
        }
        if enabled {
            player.reconcile_notify_playback();
        }
        drop(player);
        let player = world.get::<AnimationComponent>(instance).unwrap();
        targets.clear();
        targets.extend(player.notify_playback.pending.iter().map(|pending| {
            let target = match pending.target() {
                NotifyTarget::Self_ => Some(owner),
                NotifyTarget::ClassVariable(name) => resolve(owner, name),
            };
            target.filter(|&target| world.is_alive(target))
        }));
        let context = pulsar_world_registry::ComponentContext::for_instance(instance, owner, hub);
        let mut player = world.get_mut::<AnimationComponent>(instance).unwrap();
        if let Err(error) =
            player.publish_directed_notifies(&context.events, hub, &mut ids, owner, &targets)
        {
            tracing::warn!(%error, "could not queue animation notify; retaining it");
        }
    }
}

/// an owned occurrence, transported with the existing versioned event codec.
///
/// One type for instant notifies and for the phases of a notify state; `sequence_id`
/// names the owning asset whatever its kind (`source_kind` is `animseq` or
/// `montage`). `notify_phase` is `notify`, `begin`, `tick` or `end`; `end_reason` is
/// set on ends; `playback_instance` identifies the playback (a Sequence Player,
/// a Blend Space sample, a Montage segment, a Montage timeline) so a state's
/// begin/tick/end can be matched up.
#[engine_class(no_register)]
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AnimationNotifyEvent {
    #[property]
    pub sequence_id: String,
    #[property]
    pub notify_id: String,
    #[property]
    pub notify_name: String,
    #[property]
    pub clip_time: f64,
    #[property]
    pub playback_time: f64,
    #[property]
    pub cycle: i64,
    #[property]
    pub generation: i64,
    #[property]
    pub playback_instance: i64,
    #[property]
    pub notify_phase: String,
    #[property]
    pub tick_delta: f64,
    #[property]
    pub end_reason: String,
    #[property]
    pub source_kind: String,
}

/// A lifecycle event of one Montage instance on this component.
#[engine_class(no_register)]
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MontageLifecycleEvent {
    #[property]
    pub montage_id: String,
    /// The Montage instance (a handle, unique per component).
    #[property]
    pub instance: i64,
    #[property]
    pub section_from: String,
    #[property]
    pub section_to: String,
    /// On `ended`/`interrupted`: `completed`, `interrupted`, `stopped` or `cancelled`.
    #[property]
    pub result: String,
    /// The instance that interrupted this one, or -1.
    #[property]
    pub interrupted_by: i64,
    #[property]
    pub generation: i64,
}

/// A state machine event of the Animation Graph this component plays.
#[engine_class(no_register)]
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AnimStateEvent {
    #[property]
    pub graph_id: String,
    #[property]
    pub machine: String,
    /// The state entered or exited; for transitions, the state transitioned from.
    #[property]
    pub state: String,
    #[property]
    pub from_state: String,
    #[property]
    pub to_state: String,
    /// Id of the transition, blank when the machine starts.
    #[property]
    pub transition: String,
    #[property]
    pub generation: i64,
}

#[component_events(class = "AnimationComponent")]
pub trait SkeletalAnimationEvents {
    #[bp_event]
    fn animation_notify() -> AnimationNotifyEvent {}
    #[bp_event]
    fn montage_started() -> MontageLifecycleEvent {}
    #[bp_event]
    fn montage_blended_in() -> MontageLifecycleEvent {}
    #[bp_event]
    fn montage_section_changed() -> MontageLifecycleEvent {}
    #[bp_event]
    fn montage_blending_out() -> MontageLifecycleEvent {}
    #[bp_event]
    fn montage_ended() -> MontageLifecycleEvent {}
    #[bp_event]
    fn montage_interrupted() -> MontageLifecycleEvent {}
    #[bp_event]
    fn anim_state_entered() -> AnimStateEvent {}
    #[bp_event]
    fn anim_state_exited() -> AnimStateEvent {}
    #[bp_event]
    fn anim_transition_started() -> AnimStateEvent {}
    #[bp_event]
    fn anim_transition_completed() -> AnimStateEvent {}
}

/// Notify bookkeeping of one component. It owns no clock: the component's
/// animation instance is the only thing that advances time, and every span of
/// playback it reports goes through the tracker, which knows each playback
/// (Sequence Player, Blend Space sample, Montage segment, Montage timeline) and
/// the notify states active in it.
#[derive(Debug, Default)]
pub(super) struct NotifyPlayback {
    generation: i64,
    pending: VecDeque<PendingNotify>,
    tracker: NotifyTracker,
}

impl NotifyPlayback {
    pub(super) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub(super) fn clear_pending(&mut self) {
        self.pending.clear();
    }

    pub(super) fn next_generation(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }

    /// Everything one advance reported, in delivery order: the lifecycle events
    /// that precede the playback (started, blended in, section changed), the
    /// notifies and notify-state phases in playback order per playback, then the
    /// ones that follow it (blending out, ended).
    fn collect_report(
        &mut self,
        report: &skeletal_assets::runtime::anim_instance::UpdateReport,
        montage_events: &[MontageEvent],
        graph_id: &str,
    ) -> Result<(), String> {
        let generation = self.generation;
        self.pending.extend(report.state_events.iter().map(|event| {
            let raised = Raised::State {
                event: event.clone(),
                graph_id: graph_id.to_owned(),
            };
            PendingNotify::new(raised, generation)
        }));
        let mut occurrences = Vec::new();
        let result = self.tracker.observe_report(report, &mut occurrences);
        self.push_lifecycle(
            montage_events.iter().filter(|e| is_early(&e.kind)),
            generation,
        );
        self.pending.extend(
            occurrences
                .into_iter()
                .map(|played| PendingNotify::new(Raised::Played(played), generation)),
        );
        self.push_lifecycle(
            montage_events.iter().filter(|e| !is_early(&e.kind)),
            generation,
        );
        result
    }

    /// Queue what the timeline's clips raised. Where nothing delivers (an
    /// editor preview) the oldest go.
    pub(super) fn push_played(&mut self, occurrences: Vec<NotifyOccurrence>) {
        const MOST_WAITING: usize = 1024;
        let generation = self.generation;
        self.pending.extend(
            occurrences
                .into_iter()
                .map(|played| PendingNotify::new(Raised::Played(played), generation)),
        );
        let over = self.pending.len().saturating_sub(MOST_WAITING);
        self.pending.drain(..over);
    }

    pub(super) fn push_lifecycle_events(&mut self, events: &[MontageEvent]) {
        let generation = self.generation;
        self.push_lifecycle(events.iter(), generation);
    }

    fn push_lifecycle<'a>(
        &mut self,
        events: impl Iterator<Item = &'a MontageEvent>,
        generation: i64,
    ) {
        for event in events {
            let kind = match &event.kind {
                MontageEventKind::Started => "started",
                MontageEventKind::BlendedIn => "blended_in",
                MontageEventKind::SectionChanged { .. } => "section_changed",
                MontageEventKind::BlendingOut => "blending_out",
                MontageEventKind::Ended(_) => "ended",
            };
            let raised = |kind| Raised::Montage {
                event: event.clone(),
                kind,
            };
            self.pending
                .push_back(PendingNotify::new(raised(kind), generation));
            if matches!(
                event.kind,
                MontageEventKind::Ended(MontageResult::Interrupted { .. })
            ) {
                self.pending
                    .push_back(PendingNotify::new(raised("interrupted"), generation));
            }
        }
    }

    /// End every active notify state now (the component seeked, reloaded or is
    /// going away) and queue the ends.
    pub(super) fn end_all(&mut self, reason: EndReason) {
        let mut occurrences = Vec::new();
        self.tracker.end_all(reason, &mut occurrences);
        let generation = self.generation;
        self.pending.extend(
            occurrences
                .into_iter()
                .map(|played| PendingNotify::new(Raised::Played(played), generation)),
        );
    }

    /// Occurrences not yet delivered.
    #[cfg(test)]
    pub(super) fn waiting(&self) -> usize {
        self.pending.len()
    }

    /// Notify states currently active across all playbacks.
    #[cfg(test)]
    pub(super) fn active_states(&self) -> usize {
        self.tracker.active_states()
    }
}

fn is_early(kind: &MontageEventKind) -> bool {
    matches!(
        kind,
        MontageEventKind::Started
            | MontageEventKind::BlendedIn
            | MontageEventKind::SectionChanged { .. }
    )
}

impl Clone for NotifyPlayback {
    fn clone(&self) -> Self {
        // a duplicated component must not inherit another instance's outbox.
        Self::default()
    }
}

impl AnimationComponent {
    pub(super) fn begin_notify_playback(&mut self) {
        self.reconcile_notify_playback();
        self.notify_playback.pending.clear();
        self.notify_playback.generation = self.notify_playback.generation.wrapping_add(1);
    }

    /// Bring the animation runtime in line with the loaded assets. Replacing the
    /// sequence or graph starts a fresh playback and discards unaccepted events;
    /// notify states that were active end with the reason `reload`.
    pub(super) fn reconcile_notify_playback(&mut self) {
        if self.ensure_runtime() {
            // `ensure_runtime` already discarded the old playback's unaccepted events
            self.notify_playback.end_all(EndReason::Reload);
        }
    }

    /// Seek the single-sequence player without crossings, discarding occurrences
    /// not yet accepted by Gamma. Active notify states end with the reason `seek`
    /// (a seek is gameplay-visible only through those ends). Already queued
    /// engine events keep their original sequence and generation.
    pub fn seek_animation(&mut self, seconds: f64) -> Result<(), String> {
        if !seconds.is_finite() || seconds < 0.0 || seconds > f32::MAX as f64 {
            return Err("Animation seek time must be finite and nonnegative".into());
        }
        if self.sequence_loading() {
            // applied when the sequence has loaded; what shows now is the old one
            self.pending_seek = Some(seconds);
            return Ok(());
        }
        self.reconcile_notify_playback();
        let looping = self.internal_looping();
        let duration = self
            .loaded_animation
            .as_ref()
            .map(|a| a.clip.duration as f64);
        let phase = match duration {
            Some(duration) if !duration.is_finite() || duration < 0.0 => {
                return Err("Clip duration must be finite and nonnegative".into());
            }
            Some(duration) if looping && duration > 0.0 => seconds % duration,
            Some(duration) => seconds.min(duration),
            None => seconds,
        } as f32;
        if let Some(sequence) = &self.loaded_animation {
            sequence.features.validate(sequence.clip.duration)?;
        }
        let clock = if looping { seconds } else { phase as f64 };
        if let Some(instance) = self.anim.instance.as_mut() {
            if !instance.seek_single_sequence(clock)
                && self.loaded_graph.is_none()
                && self.loaded_animation.is_some()
            {
                return Err("The animation runtime has no sequence player to seek".into());
            }
        }
        self.notify_playback.generation = self.notify_playback.generation.wrapping_add(1);
        self.notify_playback.pending.clear();
        self.notify_playback.end_all(EndReason::Seek);
        self.elapsed_seconds = phase;
        if let Some(instance) = self.anim.instance.as_mut() {
            instance.refresh();
        }
        self.refresh_pose();
        Ok(())
    }

    pub fn restart_animation(&mut self) -> Result<(), String> {
        self.seek_animation(0.0)?;
        self.playing = true;
        Ok(())
    }

    pub fn stop_animation(&mut self) {
        self.playing = false;
        let _ = self.seek_animation(0.0);
    }

    /// Advance the instance and queue what it raised. Time scales by the size of
    /// `playback_rate`; its sign only selects the direction of the internal
    /// single-sequence player (graph nodes and Montages carry their own rates).
    pub(super) fn advance_notifies(&mut self, delta_seconds: f32) -> Result<(), String> {
        self.reconcile_notify_playback();
        if !self.playing || delta_seconds <= 0.0 {
            return Ok(());
        }
        if !delta_seconds.is_finite() || !self.playback_rate.is_finite() {
            return Err("Animation delta and playback rate must be finite".into());
        }
        let scaled = delta_seconds * self.playback_rate.abs();
        if scaled <= 0.0 {
            return Ok(());
        }
        let looping = self.internal_looping();
        let reverse = self.playback_rate < 0.0;
        let policy = self.root_motion_policy();
        let Some(instance) = self.anim.instance.as_mut() else {
            return Ok(());
        };
        instance.set_root_motion_mode(policy.mode);
        instance.set_search_turn(self.anim.turn);
        instance.advance(scaled, TimeStep::Variable, UpdateMode::Play);
        let position = instance.single_sequence_position();
        if position.is_some_and(|p| !p.is_finite() || p.abs() > f32::MAX as f64) {
            return Err("Animation playback time overflowed".into());
        }
        let events = std::mem::take(&mut instance.report.montage_events);
        self.anim.montage_events.extend(events.iter().cloned());
        let collected = self.notify_playback.collect_report(
            &instance.report,
            &events,
            self.loaded_graph.as_ref().map_or("", |g| g.id.as_str()),
        );
        let delta = policy.delta(
            &instance.report.root_motion,
            &instance.report.montage_root_motion,
        );
        if self.root_motion_authority.logs_moves() {
            let montage_delta = policy.delta(
                &instance.report.montage_root_motion,
                &instance.report.montage_root_motion,
            );
            let montage = instance
                .montages
                .instances()
                .iter()
                .find(|m| {
                    !matches!(
                        m.montage.root_motion,
                        skeletal_assets::montage::MontageRootMotion::Ignore
                    )
                })
                .map(|m| (m.montage.id.clone(), m.position as f32));
            self.root_motion_sequence += 1;
            self.root_motion_moves.push(RootMotionMove {
                sequence: self.root_motion_sequence,
                delta_seconds: instance.report.advanced,
                delta: delta.clone(),
                montage_delta,
                montage,
            });
        }
        // a simulated proxy's owner is moved by replication, never by its animation
        self.pending_root_motion = self.root_motion_authority.moves_owner().then_some(delta);
        if let (Some(position), Some(sequence)) = (position, self.loaded_animation.as_ref()) {
            let duration = sequence.clip.duration as f64;
            self.elapsed_seconds = if looping && duration > 0.0 {
                position.rem_euclid(duration) as f32
            } else {
                position.clamp(0.0, duration) as f32
            };
            // a one-shot (or zero-length) sequence stops at its end (its start, reversed)
            let finished = if reverse {
                position <= 0.0
            } else {
                position >= duration
            };
            if (!looping || duration == 0.0) && finished {
                self.playing = false;
            }
        }
        self.refresh_pose();
        collected
    }

    /// Tell whoever listens what was raised: on the component's own events, and on the
    /// asset's event for its target. An occurrence nobody hears is dropped here, before
    /// anything is made of it.
    fn publish_directed_notifies(
        &mut self,
        events: &pulsar_world_registry::ComponentEventWriter<'_>,
        hub: &EventHub,
        ids: &mut RaisedIds,
        owner: Entity,
        targets: &[Option<Entity>],
    ) -> Result<(), String> {
        for target in targets {
            let Some(pending) = self.notify_playback.pending.front_mut() else {
                break;
            };
            // the generic bridge keeps its established owner/component compatibility.
            if !pending.generic_accepted {
                if events.hears(pending.generic_name()) {
                    pending.publish_generic(events)?;
                }
                pending.generic_accepted = true;
            }
            // Known to the hub even unheard: a script may look for it later.
            let id = ids.of(&pending.raised, hub);
            if let Some(target) = target {
                let channel = entity_channel(target.bits());
                if hub.hears(id, channel) {
                    hub.publish_dyn(channel, pending.authored(id, *target, owner))
                        .map_err(|e| e.to_string())?;
                }
            }
            self.notify_playback.pending.pop_front();
        }
        Ok(())
    }
}

fn animation_notify_descriptor_id(
    sequence: &AnimSeqAsset,
) -> impl Fn(&AnimationNotify) -> u64 + '_ {
    move |notify| animation_notify_descriptor(sequence, notify).id
}

#[cfg(test)]
mod tests {
    use super::*;
    use pulsar_events::{
        EventHub, FlushPoint,
        gamma::{Channel, DynValue, SubscribeOptions},
    };
    use pulsar_scenedb::{Entity, World};
    use pulsar_world_registry::{ComponentContext, ComponentRuntimeState};
    use std::sync::Mutex;

    const EVENT: &str = "AnimationComponent.animation_notify";

    #[test]
    fn one_animator_drives_every_mesh_on_its_skeleton() {
        // a modular character: body, head, gear on one skeleton, a prop on none
        let skins = [Some("hero"), Some("hero"), None, Some("hero")];
        assert_eq!(assign_meshes(&skins, 0, 1), (Some(0), vec![0, 1, 3]));
        // a mesh on another skeleton is left alone
        let mixed = [Some("hero"), Some("horse"), Some("hero")];
        assert_eq!(assign_meshes(&mixed, 0, 1), (Some(0), vec![0, 2]));
        // no skinned mesh, nothing to drive
        assert_eq!(assign_meshes(&[None, None], 0, 1), (None, vec![]));
        assert_eq!(assign_meshes(&[], 0, 1), (None, vec![]));
    }

    #[test]
    fn two_animators_never_share_a_mesh() {
        // hero and horse each have an animator; the saddle (hero) and the
        // mane (horse) are unclaimed and go to the animator on their skeleton
        let meshes = [Some("hero"), Some("horse"), Some("hero"), Some("horse")];
        let first = assign_meshes(&meshes, 0, 2);
        let second = assign_meshes(&meshes, 1, 2);
        assert_eq!(first, (Some(0), vec![0, 2]));
        assert_eq!(second, (Some(1), vec![1, 3]));
        // two animators on one skeleton: each keeps its own mesh, the rest
        // go to the first one only
        let same = [Some("hero"), Some("hero"), Some("hero")];
        assert_eq!(assign_meshes(&same, 0, 2), (Some(0), vec![0, 2]));
        assert_eq!(assign_meshes(&same, 1, 2), (Some(1), vec![1]));
        // an animator past the last mesh leads with the first skinned one
        assert_eq!(assign_meshes(&[Some("hero")], 3, 4).0, Some(0));
    }

    #[test]
    fn a_new_mesh_gets_the_pose_that_was_already_shown() {
        let mut p = player();
        let mut world = World::new();
        let (a, b) = (world.spawn(), world.spawn());
        p.note_driven_meshes(&[a]);
        p.take_shown_pose();
        assert!(p.take_shown_pose().is_none(), "shown once per change");
        p.note_driven_meshes(&[a]);
        assert!(p.take_shown_pose().is_none(), "same set: nothing to repeat");
        p.note_driven_meshes(&[a, b]);
        assert!(
            p.take_shown_pose().is_some(),
            "the added mesh needs the pose"
        );
    }

    fn player() -> AnimationComponent {
        let sequence = serde_json::from_value(serde_json::json!({
            "version": 2, "name": "Walk", "duration": 1.0, "fps": 30.0, "tracks": [],
            "notifies": [
                {"id": "zero", "name": "Zero", "time": 0.0},
                {"id": "a", "name": "Step", "time": 0.5},
                {"id": "b", "name": "Step", "time": 0.5},
                {"id": "end", "name": "End", "time": 1.0}
            ]
        }))
        .unwrap();
        let mut player = AnimationComponent::default();
        player.loaded_animation = Some(Arc::new(sequence));
        player.legacy_looping = true;
        player.playing = true;
        player.playback_rate = 1.0;
        player
    }

    fn listen(
        hub: &EventHub,
        entity: Entity,
    ) -> (
        Arc<Mutex<Vec<AnimationNotifyEvent>>>,
        pulsar_events::gamma::SyncSubscription,
    ) {
        let got = Arc::new(Mutex::new(Vec::new()));
        let output = got.clone();
        let id = hub.descriptor_by_name(EVENT).unwrap().id;
        let subscription = hub.bus().subscribe_dyn(
            id,
            SubscribeOptions::channel(Channel::Entity(entity.bits())),
            move |event| {
                let DynValue::Bytes(bytes) = &event.fields[0] else {
                    panic!("payload must use the event codec")
                };
                let value = pulsar_world_registry::pulsar_script_vm::TypeRegistry::global()
                    .decode_event_value("AnimationNotifyEvent", bytes)
                    .unwrap();
                output.lock().unwrap().push(
                    value
                        .downcast_ref::<AnimationNotifyEvent>()
                        .unwrap()
                        .clone(),
                );
            },
        );
        (got, subscription)
    }

    /// What a listener would be told of a pending notify.
    fn raised(pending: &PendingNotify) -> AnimationNotifyEvent {
        match &pending.raised {
            Raised::Played(played) => notify_event(played, pending.generation),
            other => panic!("not a notify: {other:?}"),
        }
    }

    fn step(
        p: &mut AnimationComponent,
        context: &mut ComponentContext,
        dt: f32,
        hub: &EventHub,
        owner: Entity,
    ) {
        p.animation_phase_step(dt);
        let targets = vec![Some(owner); p.notify_playback.pending.len()];
        let mut ids = RaisedIds::default();
        let _ = p.publish_directed_notifies(&context.events, hub, &mut ids, owner, &targets);
    }

    /// One engine frame's animation and component phases.
    fn frame(world: &mut World, hub: &EventHub, dt: f32, state: &mut ComponentRuntimeState) {
        run_animation_phase(world, dt);
        pulsar_world_registry::tick_live_components(world, hub, dt, 1, state);
        register_notify_events(world, hub);
    }

    fn registered_hub() -> EventHub {
        let hub = EventHub::new();
        pulsar_world_registry::register_component_events(&hub).unwrap();
        hub
    }

    #[test]
    fn live_tick_publishes_distinct_crossings_before_wrapping_and_sampling_is_silent() {
        let hub = registered_hub();
        let mut world = World::new();
        let owner = world.spawn();
        let instance = pulsar_world_registry::attach_value(&mut world, owner, player()).unwrap();
        let (got, _subscription) = listen(&hub, instance);
        let (owner_got, _owner_subscription) = listen(&hub, owner);
        let mut state = ComponentRuntimeState::default();
        frame(&mut world, &hub, 2.25, &mut state);
        assert!(got.lock().unwrap().is_empty());
        assert_eq!(
            world
                .get::<AnimationComponent>(instance)
                .unwrap()
                .elapsed_seconds,
            0.25
        );
        flush_animation_notifies(&mut world, &hub, |_, _| None);
        hub.flush(FlushPoint::AfterScripts);
        let occurrences = got.lock().unwrap().clone();
        let ids: Vec<_> = occurrences
            .iter()
            .map(|e| (e.notify_id.as_str(), e.cycle, e.playback_time))
            .collect();
        assert_eq!(
            ids,
            [
                ("a", 0, 0.5),
                ("b", 0, 0.5),
                ("end", 0, 1.0),
                ("zero", 1, 1.0),
                ("a", 1, 1.5),
                ("b", 1, 1.5),
                ("end", 1, 2.0),
                ("zero", 2, 2.0)
            ]
        );
        assert_eq!(*owner_got.lock().unwrap(), occurrences);
        for _ in 0..3 {
            world
                .get_mut::<AnimationComponent>(instance)
                .unwrap()
                .refresh_pose();
            frame(&mut world, &hub, 0.0, &mut state);
            flush_animation_notifies(&mut world, &hub, |_, _| None);
            hub.flush(FlushPoint::AfterScripts);
        }
        assert_eq!(got.lock().unwrap().len(), 8);
        frame(&mut world, &hub, 0.25, &mut state);
        flush_animation_notifies(&mut world, &hub, |_, _| None);
        hub.flush(FlushPoint::AfterScripts);
        assert_eq!(got.lock().unwrap()[8].cycle, 2);
        assert_eq!(got.lock().unwrap()[8].playback_time, 2.5);
        drop(_subscription);
        assert_eq!(
            hub.subscriber_count(
                hub.descriptor_by_name(EVENT).unwrap().id,
                Channel::Entity(instance.bits())
            ),
            0
        );
    }

    #[test]
    fn pause_seek_speed_restart_stop_and_replacement_keep_one_cursor() {
        let hub = registered_hub();
        let mut world = World::new();
        let entity = world.spawn();
        let (got, _subscription) = listen(&hub, entity);
        let mut context = ComponentContext::new(entity, &hub);
        let mut p = player();
        step(&mut p, &mut context, 0.5, &hub, entity);
        p.playing = false;
        step(&mut p, &mut context, 4.0, &hub, entity);
        p.seek_animation(20.25).unwrap();
        step(&mut p, &mut context, 4.0, &hub, entity);
        flush_animation_notifies(&mut world, &hub, |_, _| None);
        hub.flush(FlushPoint::AfterScripts);
        assert_eq!(got.lock().unwrap().len(), 2);
        p.playing = true;
        p.playback_rate = 2.0;
        step(&mut p, &mut context, 0.125, &hub, entity);
        flush_animation_notifies(&mut world, &hub, |_, _| None);
        hub.flush(FlushPoint::AfterScripts);
        assert_eq!(got.lock().unwrap()[2].playback_time, 20.5);
        assert_eq!(got.lock().unwrap()[2].cycle, 20);
        // a negative rate plays the single sequence backwards: 10 s of a 1 s loop with
        // four notifies per cycle
        p.playback_rate = -1.0;
        step(&mut p, &mut context, 10.0, &hub, entity);
        flush_animation_notifies(&mut world, &hub, |_, _| None);
        hub.flush(FlushPoint::AfterScripts);
        assert_eq!(got.lock().unwrap().len(), 44);
        p.restart_animation().unwrap();
        p.playback_rate = 1.0;
        step(&mut p, &mut context, 0.5, &hub, entity);
        flush_animation_notifies(&mut world, &hub, |_, _| None);
        hub.flush(FlushPoint::AfterScripts);
        assert_eq!(got.lock().unwrap()[44].playback_time, 0.5);
        {
            let events = got.lock().unwrap();
            assert_ne!(events[44].generation, events[2].generation);
        }
        p.stop_animation();
        step(&mut p, &mut context, 1.0, &hub, entity);
        assert_eq!(p.elapsed_seconds, 0.0);
        let old_id = got.lock().unwrap()[0].sequence_id.clone();
        p.loaded_animation = player().loaded_animation;
        p.restart_animation().unwrap();
        step(&mut p, &mut context, 0.5, &hub, entity);
        flush_animation_notifies(&mut world, &hub, |_, _| None);
        hub.flush(FlushPoint::AfterScripts);
        assert_ne!(got.lock().unwrap()[46].sequence_id, old_id);
        assert_eq!(got.lock().unwrap().len(), 48);
    }

    #[test]
    fn publication_failure_retries_without_repeating_accepted_crossings() {
        let hub = EventHub::new();
        let mut world = World::new();
        let entity = world.spawn();
        let mut context = ComponentContext::new(entity, &hub);
        let mut p = player();
        step(&mut p, &mut context, 0.5, &hub, entity);
        assert_eq!(p.elapsed_seconds, 0.5);
        assert_eq!(p.notify_playback.pending.len(), 2);
        step(&mut p, &mut context, 0.5, &hub, entity);
        assert_eq!(
            p.elapsed_seconds, 0.5,
            "retry failure cannot advance beyond the retained events"
        );
        assert_eq!(hub.queued_len(), 0);
        pulsar_world_registry::register_component_events(&hub).unwrap();
        let (got, _subscription) = listen(&hub, entity);
        step(&mut p, &mut context, 0.5, &hub, entity);
        flush_animation_notifies(&mut world, &hub, |_, _| None);
        hub.flush(FlushPoint::AfterScripts);
        step(&mut p, &mut context, 0.5, &hub, entity);
        hub.flush(FlushPoint::AfterScripts);
        let ids: Vec<_> = got
            .lock()
            .unwrap()
            .iter()
            .map(|e| e.notify_id.clone())
            .collect();
        assert_eq!(ids, ["a", "b", "end", "zero"]);
        assert!(p.notify_playback.pending.is_empty());
        step(&mut p, &mut context, 0.0, &hub, entity);
        flush_animation_notifies(&mut world, &hub, |_, _| None);
        hub.flush(FlushPoint::AfterScripts);
        assert_eq!(got.lock().unwrap().len(), 4);
    }

    #[test]
    fn shared_sequence_instances_are_independent_and_queued_payloads_outlive_the_emitter() {
        let hub = registered_hub();
        let mut world = World::new();
        let owner = world.spawn();
        let a = player();
        let mut b = a.clone();
        b.playback_rate = 2.0;
        assert!(Arc::ptr_eq(
            a.loaded_animation.as_ref().unwrap(),
            b.loaded_animation.as_ref().unwrap()
        ));
        let a = pulsar_world_registry::attach_value(&mut world, owner, a).unwrap();
        let b = pulsar_world_registry::attach_value(&mut world, owner, b).unwrap();
        let (got_a, sub_a) = listen(&hub, a);
        let (got_b, _sub_b) = listen(&hub, b);
        let mut state = ComponentRuntimeState::default();
        frame(&mut world, &hub, 0.25, &mut state);
        flush_animation_notifies(&mut world, &hub, |_, _| None);
        world.despawn(b);
        pulsar_world_registry::process_component_removals(&world, &hub, &mut state);
        flush_animation_notifies(&mut world, &hub, |_, _| None);
        hub.flush(FlushPoint::AfterScripts);
        assert!(got_a.lock().unwrap().is_empty());
        assert_eq!(
            got_b.lock().unwrap().len(),
            2,
            "Gamma owns accepted payloads until delivery"
        );
        frame(&mut world, &hub, 0.25, &mut state);
        flush_animation_notifies(&mut world, &hub, |_, _| None);
        hub.flush(FlushPoint::AfterScripts);
        assert_eq!(got_a.lock().unwrap().len(), 2);
        assert_eq!(got_b.lock().unwrap().len(), 2);
        drop(sub_a);
        world.despawn(a);
        state.end_all(&hub);
    }

    #[test]
    fn unaccepted_events_are_discarded_on_seek_replacement_and_clone() {
        let mut p = player();
        p.advance(0.5);
        assert_eq!(p.notify_playback.pending.len(), 2);
        assert!(p.clone().notify_playback.pending.is_empty());
        p.seek_animation(0.25).unwrap();
        assert!(p.notify_playback.pending.is_empty());
        p.advance(0.25);
        p.loaded_animation = player().loaded_animation;
        p.reconcile_notify_playback();
        assert!(p.notify_playback.pending.is_empty());
        p.legacy_looping = false;
        p.restart_animation().unwrap();
        p.advance(3.0);
        assert!(!p.playing);
        assert_eq!(p.elapsed_seconds, 1.0);
        let ids: Vec<_> = p
            .notify_playback
            .pending
            .iter()
            .map(|e| raised(e).notify_id)
            .collect();
        assert_eq!(ids, ["a", "b", "end"]);
    }
    #[test]
    fn dispatch_uses_gamma_priority_order_and_queues_reentrant_publications() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let hub = registered_hub();
        let mut world = World::new();
        let entity = world.spawn();
        let id = hub.descriptor_by_name(EVENT).unwrap().id;
        let log = Arc::new(Mutex::new(Vec::new()));
        let once = Arc::new(AtomicBool::new(false));
        let (received, _received) = listen(&hub, entity);
        let high_log = log.clone();
        let _high = hub.bus().subscribe_dyn(
            id,
            SubscribeOptions::channel(Channel::Entity(entity.bits())).priority(10),
            move |_| high_log.lock().unwrap().push("high"),
        );
        let low_log = log.clone();
        let reentrant_hub = hub.clone();
        let _low = hub.bus().subscribe_dyn(
            id,
            SubscribeOptions::channel(Channel::Entity(entity.bits())),
            move |event| {
                low_log.lock().unwrap().push("low");
                if !once.swap(true, Ordering::Relaxed) {
                    reentrant_hub
                        .publish_dyn(Channel::Entity(entity.bits()), event.clone())
                        .unwrap();
                }
            },
        );
        let mut p = player();
        step(
            &mut p,
            &mut ComponentContext::new(entity, &hub),
            0.5,
            &hub,
            entity,
        );
        assert!(log.lock().unwrap().is_empty());
        flush_animation_notifies(&mut world, &hub, |_, _| None);
        let report = hub.flush(FlushPoint::AfterScripts);
        assert!(!report.hit_round_limit);
        assert_eq!(
            *log.lock().unwrap(),
            ["high", "low", "high", "low", "high", "low"]
        );
        let events = received.lock().unwrap();
        let ids: Vec<_> = events.iter().map(|e| e.notify_id.as_str()).collect();
        assert_eq!(ids, ["a", "b", "a"]);
    }

    #[test]
    fn runtime_clock_keeps_large_cycle_offsets_and_zero_duration_is_silent() {
        let mut p = player();
        p.seek_animation(1_099_511_627_776.25).unwrap();
        p.reconcile_notify_playback();
        p.advance(0.25);
        assert_eq!(p.notify_playback.pending.len(), 2);
        assert_eq!(
            raised(&p.notify_playback.pending[0]).cycle,
            1_099_511_627_776
        );
        assert_eq!(
            raised(&p.notify_playback.pending[0]).playback_time,
            1_099_511_627_776.5
        );
        assert_eq!(p.elapsed_seconds, 0.5);
        assert!(p.seek_animation(f64::NAN).is_err());
        assert_eq!(p.notify_playback.pending.len(), 2);
        p.stop_animation();
        assert!(p.notify_playback.pending.is_empty());
        let sequence = Arc::make_mut(p.loaded_animation.as_mut().unwrap());
        sequence.clip.duration = 0.0;
        sequence.features.notifies.retain(|n| n.time == 0.0);
        p.restart_animation().unwrap();
        p.advance(10.0);
        assert!(!p.playing);
        assert!(p.notify_playback.pending.is_empty());
        let saved = serde_json::to_value(&p).unwrap();
        assert!(saved.get("notify_playback").is_none());
        assert!(saved.get("elapsed_seconds").is_none());
    }
    #[test]
    fn seeking_and_playback_keep_working_while_physics_owns_the_pose() {
        let mut p = player();
        p.physics_pose = Some(vec![glam::Mat4::IDENTITY]);
        p.seek_animation(0.25).unwrap();
        assert_eq!(p.elapsed_seconds, 0.25);
        p.advance(0.5);
        assert!(
            p.elapsed_seconds > 0.25,
            "the clock moved: {}",
            p.elapsed_seconds
        );
        assert!(
            p.physics_pose.is_some(),
            "ownership is the rig's to give back"
        );
    }
    #[test]
    fn descriptors_keep_identity_across_labels_and_refuse_live_schema_conflicts() {
        let hub = registered_hub();
        let p = player();
        let sequence = p.loaded_animation.as_ref().unwrap();
        register_animation_notifies(sequence, &hub).unwrap();
        register_animation_notifies(sequence, &hub).unwrap();
        let a = animation_notify_descriptor(sequence, &sequence.features.notifies[1]);
        let b = animation_notify_descriptor(sequence, &sequence.features.notifies[2]);
        assert_ne!(a.id, b.id, "equal notify labels must not share a binding");
        let mut renamed = (**sequence).clone();
        renamed.clip.name = "Renamed clip".into();
        renamed.features.notifies[1].name = "Renamed notify".into();
        let renamed_descriptor =
            animation_notify_descriptor(&renamed, &renamed.features.notifies[1]);
        assert_eq!(a, renamed_descriptor);
        register_animation_notifies(&renamed, &hub).unwrap();
        renamed.features.notifies[1]
            .fields
            .push(skeletal_assets::notifies::NotifyField {
                name: "strength".into(),
                value: NotifyValue::Float(1.0),
            });
        assert!(register_animation_notifies(&renamed, &hub).is_err());
        assert_eq!(*hub.descriptor(a.id).unwrap(), a);
        let new_session = registered_hub();
        register_animation_notifies(&renamed, &new_session).unwrap();
    }

    #[test]
    fn authored_notifies_are_directed_once_and_foreign_subscriptions_drop_cleanly() {
        use pulsar_events::gamma::{SubscribeOptions, ffi::ForeignBus};
        let hub = registered_hub();
        let mut world = World::new();
        let owner = world.spawn();
        let target = world.spawn();
        let unrelated = world.spawn();
        let mut p = player();
        let sequence = Arc::make_mut(p.loaded_animation.as_mut().unwrap());
        sequence.features.notifies.truncate(2);
        sequence.features.notifies[1].target = NotifyTarget::ClassVariable("target".into());
        sequence.features.notifies[1]
            .fields
            .push(skeletal_assets::notifies::NotifyField {
                name: "strength".into(),
                value: NotifyValue::Float(2.5),
            });
        let descriptor = animation_notify_descriptor(sequence, &sequence.features.notifies[1]);
        let instance = pulsar_world_registry::attach_value(&mut world, owner, p).unwrap();
        let mut state = ComponentRuntimeState::default();
        frame(&mut world, &hub, 0.5, &mut state);
        let foreign = unsafe { ForeignBus::from_raw(hub.export_raw()) }.unwrap();
        foreign.register_descriptor(&descriptor).unwrap();
        let received = Arc::new(Mutex::new(Vec::new()));
        let got = received.clone();
        let sub = foreign.subscribe_dyn(
            descriptor.id,
            SubscribeOptions::channel(entity_channel(target.bits())),
            move |event| got.lock().unwrap().push(event.clone()),
        );
        let wrong = Arc::new(Mutex::new(0));
        let mut unrelated_subs = Vec::new();
        for channel in [
            entity_channel(owner.bits()),
            entity_channel(instance.bits()),
            entity_channel(unrelated.bits()),
            Channel::Global,
        ] {
            let wrong = wrong.clone();
            unrelated_subs.push(hub.bus().subscribe_dyn(
                descriptor.id,
                SubscribeOptions::channel(channel),
                move |_| *wrong.lock().unwrap() += 1,
            ));
        }
        hub.flush(FlushPoint::AfterSystems);
        assert!(received.lock().unwrap().is_empty());
        flush_animation_notifies(&mut world, &hub, |source, variable| {
            assert_eq!(source, owner);
            assert_eq!(variable, "target");
            Some(target)
        });
        assert!(received.lock().unwrap().is_empty());
        hub.flush(FlushPoint::AfterScripts);
        let events = received.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].fields[0], DynValue::U64(target.bits()));
        assert_eq!(events[0].fields[1], DynValue::U64(owner.bits()));
        assert_eq!(events[0].fields.last(), Some(&DynValue::F64(2.5)));
        drop(events);
        assert_eq!(*wrong.lock().unwrap(), 0);

        // an old reference cannot address a recycled slot's listener.
        world.despawn(target);
        let recycled = world.spawn();
        assert_eq!(target.index(), recycled.index());
        assert_ne!(target.generation(), recycled.generation());
        let stale = wrong.clone();
        let _recycled = hub.bus().subscribe_dyn(
            descriptor.id,
            SubscribeOptions::channel(entity_channel(recycled.bits())),
            move |_| *stale.lock().unwrap() += 1,
        );
        frame(&mut world, &hub, 1.0, &mut state);
        flush_animation_notifies(&mut world, &hub, |_, _| Some(target));
        hub.flush(FlushPoint::AfterScripts);
        assert_eq!(received.lock().unwrap().len(), 1);
        assert_eq!(*wrong.lock().unwrap(), 0);
        // a live target with no listener, or an unresolved variable, is harmless.
        drop(sub);
        let no_listener = world.spawn();
        for resolved in [Some(no_listener), None] {
            frame(&mut world, &hub, 1.0, &mut state);
            flush_animation_notifies(&mut world, &hub, |_, _| resolved);
            hub.flush(FlushPoint::AfterScripts);
        }
        assert_eq!(
            hub.subscriber_count(descriptor.id, entity_channel(target.bits())),
            0
        );
        drop(unrelated_subs);
        drop(_recycled);
        drop(foreign);
        state.end_all(&hub);
        hub.drain_queued();
    }

    #[test]
    fn project_catalog_retains_valid_events_beside_invalid_assets() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        let p = player();
        let sequence = p.loaded_animation.as_ref().unwrap();
        std::fs::write(dir.join("valid.animseq"), sequence.to_text()).unwrap();
        std::fs::write(dir.join("broken.animseq"), "{broken").unwrap();
        std::fs::write(dir.join("unreadable.animseq"), [0xff, 0xfe]).unwrap();
        let mut record = serde_json::to_value(&**sequence).unwrap();
        record["version"] = serde_json::json!(999);
        std::fs::write(dir.join("future.animseq"), record.to_string()).unwrap();
        record = serde_json::to_value(&**sequence).unwrap();
        record.as_object_mut().unwrap().remove("id");
        std::fs::write(dir.join("idless.animseq"), record.to_string()).unwrap();
        let catalog = project_animation_notify_events(&dir);
        let events = catalog.events;
        assert_eq!(events.len(), 4);
        assert_eq!(catalog.diagnostics.len(), 4);
        for file in [
            "broken.animseq",
            "unreadable.animseq",
            "future.animseq",
            "idless.animseq",
        ] {
            let diagnostic = catalog
                .diagnostics
                .iter()
                .find(|d| d.path == dir.join(file))
                .unwrap();
            assert!(!diagnostic.error.is_empty());
        }
        let hub = EventHub::new();
        for (_, descriptor) in events {
            hub.register(descriptor, EventCategory::Custom("Animation".into()))
                .unwrap();
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn project_catalog_quarantines_conflicts_but_keeps_unrelated_identities() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        let p = player();
        let mut sequence = (**p.loaded_animation.as_ref().unwrap()).clone();
        std::fs::write(dir.join("a.animseq"), sequence.to_text()).unwrap();
        sequence.features.notifies[0]
            .fields
            .push(skeletal_assets::notifies::NotifyField {
                name: "strength".into(),
                value: NotifyValue::Float(1.0),
            });
        let conflicting = animation_notify_descriptor(&sequence, &sequence.features.notifies[0]);
        std::fs::write(dir.join("b.animseq"), sequence.to_text()).unwrap();
        // A third claimant matches the first: it must not restore the quarantined identity.
        sequence.features.notifies[0].fields.clear();
        std::fs::write(dir.join("c.animseq"), sequence.to_text()).unwrap();
        let original = animation_notify_descriptor(&sequence, &sequence.features.notifies[0]);
        let catalog = project_animation_notify_events(&dir);
        let events = catalog.events;
        assert_eq!(events.len(), 3);
        assert_eq!(catalog.diagnostics.len(), 3);
        for file in ["a.animseq", "b.animseq", "c.animseq"] {
            let diagnostic = catalog
                .diagnostics
                .iter()
                .find(|d| d.path == dir.join(file))
                .unwrap();
            assert!(diagnostic.error.contains("Quarantined animseq::"));
            assert!(
                diagnostic.error.contains("a.animseq") && diagnostic.error.contains("b.animseq")
            );
        }
        assert!(
            events
                .iter()
                .all(|(_, d)| d.id != original.id && d.id != conflicting.id)
        );
        let hub = EventHub::new();
        for (_, descriptor) in events {
            hub.register(descriptor, EventCategory::Custom("Animation".into()))
                .unwrap();
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn project_catalog_reports_an_unreadable_directory() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("missing");
        let catalog = project_animation_notify_events(&path);
        assert!(catalog.events.is_empty());
        assert_eq!(catalog.diagnostics.len(), 1);
        assert_eq!(catalog.diagnostics[0].path, path);
        assert!(!catalog.diagnostics[0].error.is_empty());
    }

    #[test]
    fn project_catalog_refreshes_saved_labels_schema_and_removals() {
        let dir = std::env::temp_dir().join(format!(
            "animation-catalog-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("walk.animseq");
        let p = player();
        let mut sequence = (**p.loaded_animation.as_ref().unwrap()).clone();
        skeletal_assets::assets::save_animseq_asset(&file, &sequence).unwrap();
        let original = project_animation_notify_events(&dir).events;
        assert_eq!(original.len(), 4);
        sequence.clip.name = "Renamed".into();
        sequence.features.notifies[0].name = "New zero".into();
        skeletal_assets::assets::save_animseq_asset(&file, &sequence).unwrap();
        let renamed = project_animation_notify_events(&dir).events;
        assert_eq!(
            original.iter().map(|(_, d)| d.id).collect::<Vec<_>>(),
            renamed.iter().map(|(_, d)| d.id).collect::<Vec<_>>()
        );
        assert_ne!(
            original.iter().map(|(label, _)| label).collect::<Vec<_>>(),
            renamed.iter().map(|(label, _)| label).collect::<Vec<_>>()
        );
        std::fs::remove_file(file).unwrap();
        assert!(project_animation_notify_events(&dir).events.is_empty());
        // legacy sequences remain readable, but event bindings need a saved asset id.
        let idless = dir.join("idless.animseq");
        let mut record = serde_json::to_value(&sequence).unwrap();
        record.as_object_mut().unwrap().remove("id");
        std::fs::write(&idless, record.to_string()).unwrap();
        let catalog = project_animation_notify_events(&dir);
        assert!(catalog.events.is_empty());
        assert_eq!(catalog.diagnostics.len(), 1);
        assert_eq!(catalog.diagnostics[0].path, idless);
        assert!(
            catalog.diagnostics[0]
                .error
                .contains("stable sequence identity")
        );
        std::fs::remove_file(idless).unwrap();

        std::fs::remove_dir(dir).unwrap();
    }
    #[test]
    fn authored_self_events_keep_shared_clip_instances_independent() {
        let hub = registered_hub();
        let mut world = World::new();
        let owner_a = world.spawn();
        let owner_b = world.spawn();
        let a = player();
        let mut b = a.clone();
        b.playback_rate = 2.0;
        let sequence = a.loaded_animation.as_ref().unwrap();
        let descriptor = animation_notify_descriptor(sequence, &sequence.features.notifies[1]);
        let a_count = Arc::new(Mutex::new(0));
        let b_count = Arc::new(Mutex::new(0));
        let mut subscriptions = Vec::new();
        for (owner, count) in [(owner_a, a_count.clone()), (owner_b, b_count.clone())] {
            subscriptions.push(hub.bus().subscribe_dyn(
                descriptor.id,
                SubscribeOptions::channel(entity_channel(owner.bits())),
                move |_| *count.lock().unwrap() += 1,
            ));
        }
        pulsar_world_registry::attach_value(&mut world, owner_a, a).unwrap();
        pulsar_world_registry::attach_value(&mut world, owner_b, b).unwrap();
        let mut state = ComponentRuntimeState::default();
        frame(&mut world, &hub, 0.25, &mut state);
        flush_animation_notifies(&mut world, &hub, |_, _| None);
        hub.flush(FlushPoint::AfterScripts);
        assert_eq!((*a_count.lock().unwrap(), *b_count.lock().unwrap()), (0, 1));
        frame(&mut world, &hub, 0.25, &mut state);
        flush_animation_notifies(&mut world, &hub, |_, _| None);
        hub.flush(FlushPoint::AfterScripts);
        assert_eq!((*a_count.lock().unwrap(), *b_count.lock().unwrap()), (1, 1));
        state.end_all(&hub);
    }

    #[test]
    fn an_authored_publication_failure_keeps_only_the_unaccepted_suffix() {
        let hub = registered_hub();
        let mut world = World::new();
        let owner = world.spawn();
        let mut p = player();
        let sequence = p.loaded_animation.as_ref().unwrap();
        let a = animation_notify_descriptor(sequence, &sequence.features.notifies[1]);
        let b = animation_notify_descriptor(sequence, &sequence.features.notifies[2]);
        hub.register(a.clone(), EventCategory::Gameplay).unwrap();
        let (generic, _generic) = listen(&hub, owner);
        let delivered = Arc::new(Mutex::new(Vec::new()));
        let mut subscriptions = Vec::new();
        for descriptor in [&a, &b] {
            let got = delivered.clone();
            let id = descriptor.id;
            subscriptions.push(hub.bus().subscribe_dyn(
                id,
                SubscribeOptions::channel(entity_channel(owner.bits())),
                move |_| got.lock().unwrap().push(id),
            ));
        }
        p.advance(0.5);
        let writer = pulsar_world_registry::ComponentEventWriter::new(owner, &hub);
        let mut ids = RaisedIds::default();
        // The second is taken for registered, and is not.
        let Raised::Played(second) = &p.notify_playback.pending[1].raised else {
            panic!("a notify of the clip");
        };
        let key = (second.owner.address(), second.item);
        ids.played.insert(key, (second.owner.clone(), b.id));
        let targets = [Some(owner); 2];
        assert!(
            p.publish_directed_notifies(&writer, &hub, &mut ids, owner, &targets)
                .is_err()
        );
        assert_eq!(p.notify_playback.pending.len(), 1);
        assert!(p.notify_playback.pending[0].generic_accepted);
        hub.flush(FlushPoint::AfterScripts);
        assert_eq!(*delivered.lock().unwrap(), [a.id]);
        assert_eq!(generic.lock().unwrap().len(), 2);
        register_animation_notifies(p.loaded_animation.as_ref().unwrap(), &hub).unwrap();
        p.publish_directed_notifies(&writer, &hub, &mut ids, owner, &targets[..1])
            .unwrap();
        hub.flush(FlushPoint::AfterScripts);
        assert_eq!(*delivered.lock().unwrap(), [a.id, b.id]);
        assert_eq!(
            generic.lock().unwrap().len(),
            2,
            "retry must not duplicate the accepted generic bridge"
        );
        assert!(p.notify_playback.pending.is_empty());
    }
}
