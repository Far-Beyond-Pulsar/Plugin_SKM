//! A component saved before the graph runtime names one sequence under the
//! `animation` key, which no property reflects. Its notifies are still offered
//! to scripts (Pulsar-Native#2019).

#![expect(clippy::disallowed_methods)]

mod common;

// The plugin as a game links it: its root, with every registration.
use skeletal_animation_plugin as _;

use animation_component::{AnimationComponent, ANIMATION_COMPONENT};
use common::{open_project, sequence_text, PROJECT};
use engine_backend::{component_events, ComponentData};
use pulsar_reflection::AssetRef;
use serde_json::json;
use skeletal_assets::assets::SkeletonAsset;

#[test]
fn a_single_sequence_animator_offers_its_sequence_notifies() {
    let _guard = PROJECT.lock().unwrap_or_else(|e| e.into_inner());
    let project = open_project();
    let skeleton =
        SkeletonAsset::parse(&std::fs::read_to_string(project.root.join("body.skeleton")).unwrap())
            .unwrap();
    let (_, text) = sequence_text(&skeleton, Some(&project.sequence_id), 4.0);
    let mut sequence: serde_json::Value = serde_json::from_str(&text).unwrap();
    sequence["notifies"] = json!([{ "id": "step", "name": "Footstep", "time": 0.5 }]);
    std::fs::write(&project.sequence_path, sequence.to_string()).unwrap();

    // What a prefab stores for such a component.
    let mut animator = AnimationComponent::default();
    animator.play_sequence(AssetRef::parse(&project.sequence_id), true);
    let data = serde_json::to_value(&animator).unwrap();
    assert_eq!(data["animation"], json!(project.sequence_id));

    let sets = component_events(
        &project.root,
        &[ComponentData {
            slot_id: "slot-1",
            class_name: ANIMATION_COMPONENT,
            enabled: true,
            data: &data,
        }],
    );
    assert_eq!(sets.len(), 1);
    assert_eq!(sets[0].used.property, "animation");
    assert_eq!(sets[0].used.kind, "animseq");
    let events = &sets[0].catalog.events;
    assert!(
        events.iter().any(|e| e.label.contains("Footstep")),
        "{:?}",
        sets[0].catalog.diagnostics
    );
}
