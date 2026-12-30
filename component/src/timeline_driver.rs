//! The animation driver of `pulsar_timeline`: an `.animseq` clip on a track
//! bound to an object poses that object's animator ([`AnimationComponent`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use pulsar_scenedb::{Entity, World};
use pulsar_timeline::{ClipKey, ClipSample, TimelineDriver};
use pulsar_world_registry::pulsar_scene_model::ComponentOwner;
use skeletal_assets::assets::AnimSeqAsset;

use crate::component::{self, AnimationComponent};

/// A sequence file, as far as it has been read.
#[derive(Clone)]
enum Slot {
    Loading,
    Ready(Arc<AnimSeqAsset>),
    Failed,
}

/// Every sequence a timeline has asked for, by file.
static SEQUENCES: LazyLock<Mutex<HashMap<PathBuf, Slot>>> = LazyLock::new(Default::default);

fn sequences() -> std::sync::MutexGuard<'static, HashMap<PathBuf, Slot>> {
    SEQUENCES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where the project keeps `asset`.
fn file_of(asset: &str) -> Option<PathBuf> {
    let path = Path::new(asset);
    if path.is_absolute() {
        return Some(path.to_path_buf());
    }
    Some(Path::new(&engine_state::get_project_path()?).join(path))
}

/// Puts what became of reading `file` where it is asked for. Reading that panics has failed too:
/// nobody waits for it any longer.
struct Reading {
    file: PathBuf,
    slot: Slot,
}

impl Drop for Reading {
    fn drop(&mut self) {
        // Unless the file changed meanwhile, which asks for another read.
        if let Some(entry) = sequences().get_mut(&self.file) {
            *entry = self.slot.clone();
        }
    }
}

/// The sequence, once read. The first ask starts reading it off this thread.
fn sequence(asset: &str) -> Option<Arc<AnimSeqAsset>> {
    let file = file_of(asset)?;
    match sequences().entry(file.clone()) {
        std::collections::hash_map::Entry::Occupied(slot) => {
            return match slot.get() {
                Slot::Ready(sequence) => Some(sequence.clone()),
                Slot::Loading | Slot::Failed => None,
            };
        }
        std::collections::hash_map::Entry::Vacant(slot) => slot.insert(Slot::Loading),
    };
    rayon::spawn(move || {
        let slot = Slot::Failed;
        let mut reading = Reading { file, slot };
        match component::load_sequence_for_events(&reading.file) {
            Ok(sequence) => reading.slot = Slot::Ready(Arc::new(sequence)),
            Err(error) => {
                let file = reading.file.display();
                tracing::warn!(%error, %file, "could not read a timeline sequence");
            }
        }
    });
    None
}

/// `changed` was written: read it again when next asked for.
pub(crate) fn forget(changed: &Path) {
    let changed = component::animation_source_for_file(changed);
    sequences().retain(|file, _| component::animation_source_for_file(file) != changed);
}

/// Which animator each live clip of a world is on.
#[derive(Default)]
struct Live(Mutex<HashMap<ClipKey, Entity>>);

/// The animator of `object`, when it takes part.
fn animator(world: &World, object: Entity) -> Option<Entity> {
    let instance = component::player_instance(world, object).ok()?;
    let enabled = world
        .get::<ComponentOwner>(instance)
        .is_none_or(|owner| owner.is_enabled());
    enabled.then_some(instance)
}

fn apply(
    world: &mut World,
    instance: Entity,
    samples: &[(ClipSample<'_>, Arc<AnimSeqAsset>)],
    released: &[ClipKey],
) {
    component::follow_driven_mesh(world, instance);
    let Some(mut player) = world.get_mut::<AnimationComponent>(instance) else {
        return;
    };
    player.apply_timeline(samples, released);
    drop(player);
    component::show_pose(world, instance);
}

/// Poses animators from a sequence's clips.
pub struct AnimationTimelineDriver;

impl TimelineDriver for AnimationTimelineDriver {
    fn evaluate(&self, world: &mut World, samples: &[ClipSample<'_>]) {
        let mut by_animator: Vec<(Entity, Vec<(ClipSample<'_>, Arc<AnimSeqAsset>)>)> = Vec::new();
        let mut moved: Vec<(Entity, ClipKey)> = Vec::new();
        for sample in samples {
            let Some(instance) = sample.object.and_then(|object| animator(world, object)) else {
                continue;
            };
            let Some(sequence) = sequence(sample.asset) else {
                continue;
            };
            let live = world.extension::<Live>();
            let mut live = live.0.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(before) = live.insert(sample.key, instance)
                && before != instance
            {
                moved.push((before, sample.key));
            }
            match by_animator.iter_mut().find(|(at, _)| *at == instance) {
                Some((_, clips)) => clips.push((*sample, sequence)),
                None => by_animator.push((instance, vec![(*sample, sequence)])),
            }
        }
        for (instance, key) in moved {
            apply(world, instance, &[], &[key]);
        }
        for (instance, clips) in by_animator {
            apply(world, instance, &clips, &[]);
        }
    }

    fn release(&self, world: &mut World, keys: &[ClipKey]) {
        let mut by_animator: Vec<(Entity, Vec<ClipKey>)> = Vec::new();
        {
            let live = world.extension::<Live>();
            let mut live = live.0.lock().unwrap_or_else(PoisonError::into_inner);
            for key in keys {
                let Some(instance) = live.remove(key) else {
                    continue;
                };
                match by_animator.iter_mut().find(|(at, _)| *at == instance) {
                    Some((_, keys)) => keys.push(*key),
                    None => by_animator.push((instance, vec![*key])),
                }
            }
        }
        for (instance, keys) in by_animator {
            apply(world, instance, &[], &keys);
        }
    }

    fn length(&self, asset: &str) -> Option<f64> {
        sequence(asset).map(|sequence| f64::from(sequence.clip.duration))
    }

    fn ready(&self, asset: &str) -> bool {
        sequence(asset).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sequence_whose_reading_panics_has_failed() {
        let file = PathBuf::from("a_sequence_whose_reading_panics.animseq");
        sequences().insert(file.clone(), Slot::Loading);
        let reading = Reading {
            file: file.clone(),
            slot: Slot::Failed,
        };
        let job = std::thread::spawn(move || {
            let _reading = reading;
            panic!("a broken file");
        });
        assert!(job.join().is_err());
        let slot = sequences().remove(&file);
        assert!(matches!(slot, Some(Slot::Failed)), "nobody waits for it");
    }
}
