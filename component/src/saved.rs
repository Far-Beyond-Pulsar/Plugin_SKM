//! What a saved game keeps of a running animator: the graph parameters that
//! were written to it, the state each state machine was in and where its
//! single sequence was. The rest of the runtime (the time in a state, a
//! transition under way, machines inside a state, Montages, the physics blend)
//! is not kept.
//!
//! It is a serialized field of the component, so it travels with the
//! component's data like every other. Parameters are written into it as they
//! are set; the time is copied into it right before a save
//! ([`keep_playback`]). A component decoded with it applies it in its first
//! animation phase that has what it plays.

use std::collections::BTreeMap;

use pulsar_scenedb::{Entity, World};
use serde::{Deserialize, Serialize};
use skeletal_assets::runtime::graph::Value as AnimValue;

use super::AnimationComponent;

/// A graph parameter's value as it is saved.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(super) enum SavedValue {
    Float(f32),
    Bool(bool),
    Int(i32),
    Vector([f32; 3]),
}

impl SavedValue {
    fn of(value: &AnimValue) -> Option<Self> {
        match value {
            AnimValue::Float(v) => Some(Self::Float(*v)),
            AnimValue::Bool(v) => Some(Self::Bool(*v)),
            AnimValue::Int(v) => Some(Self::Int(*v)),
            AnimValue::Vector(v) => Some(Self::Vector(v.to_array())),
            AnimValue::Transform(_) => None,
        }
    }

    fn value(self) -> AnimValue {
        match self {
            Self::Float(v) => AnimValue::Float(v),
            Self::Bool(v) => AnimValue::Bool(v),
            Self::Int(v) => AnimValue::Int(v),
            Self::Vector(v) => AnimValue::vector(v),
        }
    }
}

/// The saved part of an animator's runtime.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct SavedPlayback {
    /// The parameters written to the graph, by name.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    parameters: BTreeMap<String, SavedValue>,
    /// The state of each state machine, by the id of its node.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    machines: BTreeMap<String, String>,
    /// Seconds into the single sequence.
    #[serde(skip_serializing_if = "Option::is_none")]
    time: Option<f32>,
}

impl AnimationComponent {
    /// Remember a parameter that was written to the graph.
    pub(super) fn note_parameter(&mut self, name: &str, value: &AnimValue) {
        let Some(value) = SavedValue::of(value) else {
            return;
        };
        let saved = self.saved_playback.get_or_insert_default();
        match saved.parameters.get_mut(name) {
            Some(held) => *held = value,
            None => {
                saved.parameters.insert(name.to_string(), value);
            }
        }
    }

    /// Remember the time a script put the single sequence at.
    pub(super) fn note_sequence_time(&mut self, seconds: f32) {
        self.saved_playback.get_or_insert_default().time = Some(seconds);
    }

    /// Another sequence plays: the remembered time was the old one's.
    pub(super) fn forget_sequence_time(&mut self) {
        if let Some(saved) = &mut self.saved_playback {
            saved.time = None;
        }
    }

    /// Put what was decoded with the component into the running instance,
    /// once what it plays is there.
    pub(super) fn restore_playback(&mut self) {
        if !self.restore_playback {
            return;
        }
        self.reconcile_notify_playback();
        let ready = match &self.anim.instance {
            None => false,
            Some(instance) if self.animation_graph.is_some() => instance.graph().is_some(),
            Some(_) => {
                self.legacy_animation.is_none()
                    || (self.loaded_animation.is_some() && !self.sequence_loading())
            }
        };
        if !ready {
            return;
        }
        self.restore_playback = false;
        let Some(saved) = self.saved_playback.clone() else {
            return;
        };
        if let Some(instance) = &mut self.anim.instance {
            for (name, value) in saved.parameters {
                // The graph may have changed since the game was saved.
                if let Err(error) = instance.set_parameter(&name, value.value()) {
                    tracing::warn!(?error, name, "saved animation parameter left out");
                }
            }
        }
        if let Some(instance) = &mut self.anim.instance {
            instance.start_machines(&saved.machines);
        }
        if let (None, Some(time)) = (&self.loaded_graph, saved.time) {
            if let Err(error) = self.seek_animation(f64::from(time)) {
                tracing::warn!(%error, "saved animation time left out");
            }
        }
    }

    /// The states to save, when they differ from the ones held.
    fn states_to_keep(&self) -> Option<BTreeMap<String, String>> {
        // Ones not applied yet are still the truth.
        if self.restore_playback {
            return None;
        }
        let now = self.anim.instance.as_ref()?.machine_states();
        let held = self.saved_playback.as_ref().map(|saved| &saved.machines);
        // A machine that never ran tells nothing: what is held stays.
        (!now.is_empty() && held != Some(&now)).then_some(now)
    }

    /// The time to save, when it differs from the one held.
    fn time_to_keep(&self) -> Option<f32> {
        let plays_sequence = self.loaded_graph.is_none()
            && self.legacy_animation.is_some()
            && self.anim.instance.is_some()
            && !self.sequence_loading();
        // One not applied yet is still the truth.
        if !plays_sequence || self.restore_playback {
            return None;
        }
        let held = self.saved_playback.as_ref().and_then(|saved| saved.time);
        let now = self.elapsed_seconds;
        (held != Some(now) && (held.is_some() || now != 0.0)).then_some(now)
    }
}

/// Write each animator's sequence time and the states of its state machines
/// into its component, right before the game is saved.
pub fn keep_playback(world: &mut World) {
    let moved: Vec<(Entity, f32)> = world
        .query::<&AnimationComponent>()
        .filter_map(|(instance, animator)| Some((instance, animator.time_to_keep()?)))
        .collect();
    for (instance, time) in moved {
        if let Some(mut animator) = world.get_mut::<AnimationComponent>(instance) {
            animator.note_sequence_time(time);
        }
    }
    let states: Vec<(Entity, BTreeMap<String, String>)> = world
        .query::<&AnimationComponent>()
        .filter_map(|(instance, animator)| Some((instance, animator.states_to_keep()?)))
        .collect();
    for (instance, states) in states {
        if let Some(mut animator) = world.get_mut::<AnimationComponent>(instance) {
            animator.saved_playback.get_or_insert_default().machines = states;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a saved game does to a component: its data, decoded again.
    fn reloaded(component: &AnimationComponent) -> AnimationComponent {
        let data = serde_json::to_value(component).unwrap();
        super::super::decode_animation_component(&data).unwrap()
    }

    #[test]
    fn an_animator_nothing_was_written_to_saves_nothing_extra() {
        let data = serde_json::to_value(AnimationComponent::default()).unwrap();
        assert!(data.get("saved_playback").is_none(), "{data}");
    }

    #[test]
    fn parameters_and_time_survive_the_components_data() {
        let mut component = AnimationComponent::default();
        component.note_parameter("open", &AnimValue::Bool(true));
        component.note_parameter("stance", &AnimValue::Int(2));
        component.note_parameter("aim", &AnimValue::vector([1.0, 2.0, 3.0]));
        component.note_sequence_time(0.75);
        let loaded = reloaded(&component);
        assert_eq!(loaded.saved_playback, component.saved_playback);
        assert!(loaded.restore_playback, "to be applied once it can play");
    }
}
