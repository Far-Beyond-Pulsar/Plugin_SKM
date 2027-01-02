//! What a saved game keeps of a running animator: the graph parameters that
//! were written to it, the state each state machine was in (also of machines
//! inside that state) and for how long, where the graph's Sequence Players or
//! the single sequence were, and the Montages that were playing. A transition
//! under way and the physics blend are not kept.
//!
//! It is a serialized field of the component, so it travels with the
//! component's data like every other. Parameters are written into it as they
//! are set; the rest is copied into it right before a save
//! ([`keep_playback`]). A component decoded with it applies it in its first
//! animation phase that has what it plays.

use std::collections::BTreeMap;

use pulsar_scenedb::{Entity, World};
use serde::{Deserialize, Serialize};
use skeletal_assets::runtime::graph::Value as AnimValue;
use skeletal_assets::runtime::graph::instance::GraphPlace;
use skeletal_assets::runtime::montage::{MontageInstance, Phase};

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

/// A Montage that was playing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct SavedMontage {
    montage: String,
    position: f64,
    rate: f32,
    #[serde(default)]
    paused: bool,
    /// The section links that were changed for this playback.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    next: Vec<(String, String)>,
}

impl SavedMontage {
    fn of(playing: &MontageInstance) -> Self {
        Self {
            montage: playing.montage.id.clone(),
            position: playing.position,
            rate: playing.rate,
            paused: playing.paused,
            next: playing
                .next_overrides()
                .map(|(section, next)| (section.to_owned(), next.to_owned()))
                .collect(),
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
    /// Seconds each of those machines had been in its state.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    state_times: BTreeMap<String, f32>,
    /// Where each Sequence Player of the graph was, by its path.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    players: BTreeMap<String, f64>,
    /// The Montages that were playing and not blending out, oldest first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    montages: Vec<SavedMontage>,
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
        // A Montage poses a skeleton: it waits for the mesh.
        let montages_wait = self.loaded_skeleton.is_none()
            && (self.saved_playback.as_ref()).is_some_and(|saved| !saved.montages.is_empty());
        if !ready || montages_wait {
            return;
        }
        self.restore_playback = false;
        let Some(saved) = self.saved_playback.clone() else {
            return;
        };
        if let Some(instance) = &mut self.anim.instance {
            for (name, value) in &saved.parameters {
                // The graph may have changed since the game was saved.
                if let Err(error) = instance.set_parameter(name, value.value()) {
                    tracing::warn!(?error, name, "saved animation parameter left out");
                }
            }
            instance.resume_graph(saved.place());
        }
        if let (None, Some(time)) = (&self.loaded_graph, saved.time) {
            if let Err(error) = self.seek_animation(f64::from(time)) {
                tracing::warn!(%error, "saved animation time left out");
            }
        }
        for montage in &saved.montages {
            self.resume_montage(montage);
        }
    }

    /// Play a saved Montage from where it was.
    fn resume_montage(&mut self, saved: &SavedMontage) {
        let Some(skeleton) = self.anim.skeleton.clone() else {
            return;
        };
        let played = self
            .compiled_montage(&saved.montage, &skeleton)
            .and_then(|compiled| {
                self.play_compiled_montage(compiled, saved.rate, None)
                    .map_err(|error| format!("{error:?}"))
            });
        let handle = match played {
            Ok(handle) => handle,
            Err(error) => {
                tracing::warn!(montage = %saved.montage, %error, "saved Montage left out");
                return;
            }
        };
        if let Some(instance) = &mut self.anim.instance {
            instance.montages.seek(handle, saved.position);
            instance.montages.finish_blend_in(handle);
        }
        for (section, next) in &saved.next {
            if let Err(error) = self.set_montage_next_section(handle, section, next) {
                tracing::warn!(?error, section, next, "saved section link left out");
            }
        }
        if saved.paused {
            self.pause_montage(handle, true);
        }
    }

    /// What plays now, when it differs from what is held.
    fn playing_to_keep(&self) -> Option<SavedPlayback> {
        // Nothing applied yet is still the truth.
        if self.restore_playback {
            return None;
        }
        let instance = self.anim.instance.as_ref()?;
        let held = self.saved_playback.clone().unwrap_or_default();
        let mut now = held.clone();
        if self.loaded_graph.is_some() {
            let place = instance.graph_place();
            // A graph that never ran tells nothing: what is held stays.
            if !place.machines.is_empty() || !place.players.is_empty() {
                now.set_place(place);
            }
        }
        now.montages = (instance.montages.instances().iter())
            .filter(|playing| playing.phase != Phase::BlendingOut)
            .map(SavedMontage::of)
            .collect();
        (now != held).then_some(now)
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

/// Write what each animator is playing into its component, right before the
/// game is saved.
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
    let playing: Vec<(Entity, SavedPlayback)> = world
        .query::<&AnimationComponent>()
        .filter_map(|(instance, animator)| Some((instance, animator.playing_to_keep()?)))
        .collect();
    for (instance, playing) in playing {
        if let Some(mut animator) = world.get_mut::<AnimationComponent>(instance) {
            animator.saved_playback = Some(playing);
        }
    }
}

impl SavedPlayback {
    fn place(&self) -> GraphPlace {
        GraphPlace {
            machines: (self.machines.iter())
                .map(|(key, state)| {
                    let time = self.state_times.get(key).copied().unwrap_or(0.0);
                    (key.clone(), (state.clone(), time))
                })
                .collect(),
            players: self.players.clone(),
        }
    }

    fn set_place(&mut self, place: GraphPlace) {
        self.state_times = (place.machines.iter())
            .map(|(key, (_, time))| (key.clone(), *time))
            .collect();
        self.machines = (place.machines.into_iter())
            .map(|(key, (state, _))| (key, state))
            .collect();
        self.players = place.players;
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

    #[test]
    fn where_the_graph_and_montages_were_survives_the_components_data() {
        let mut component = AnimationComponent::default();
        let mut saved = SavedPlayback::default();
        let mut place = GraphPlace::default();
        place.machines.insert("door".into(), ("Open".into(), 1.25));
        place.players.insert("door/Open/clip".into(), 0.5);
        saved.set_place(place.clone());
        saved.montages.push(SavedMontage {
            montage: "montages/wave.montage".into(),
            position: 0.75,
            rate: 2.0,
            paused: true,
            next: vec![("Intro".into(), "Loop".into())],
        });
        component.saved_playback = Some(saved);
        let loaded = reloaded(&component);
        assert_eq!(loaded.saved_playback, component.saved_playback);
        assert_eq!(loaded.saved_playback.unwrap().place(), place);
    }

    #[test]
    fn a_save_from_before_state_times_enters_its_states_from_the_start() {
        let data = serde_json::json!({ "machines": { "door": "Open" } });
        let saved: SavedPlayback = serde_json::from_value(data).unwrap();
        assert_eq!(saved.place().machines["door"], ("Open".to_owned(), 0.0));
    }
}
