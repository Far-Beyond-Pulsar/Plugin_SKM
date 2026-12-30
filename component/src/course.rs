//! Where characters are and where they are taken, for the pose searches that
//! look for motion that goes there.

use glam::{DVec3, Vec3};
use pulsar_scenedb::{Entity, World};
use pulsar_world_registry::pulsar_scene_model::hierarchy_transform::world_matrix_of;
use pulsar_world_registry::pulsar_scene_model::motion::{Course, Posture, Stance};
use pulsar_world_registry::pulsar_scene_model::{ComponentOwner, Parent};
use skeletal_assets::runtime::anim_instance::Held;
use skeletal_assets::runtime::trajectory::{Heading, Stand};

use crate::component::AnimationComponent;

/// Objects from the mesh up to whoever moves it, at most.
const LEVELS: usize = 8;

/// Tell every player that searches poses where it is after `seconds`, and
/// where whoever moves it says it goes: the nearest object above it, or
/// itself, that has been told.
pub(crate) fn follow(world: &mut World, seconds: f32) {
    profiling::profile_scope!("Animation::Courses");
    let searching: Vec<(Entity, Entity)> = world
        .query_mut::<(&mut AnimationComponent, &ComponentOwner)>()
        .filter_map(|(instance, (player, link))| {
            player.track_mut().map(|_| (instance, link.entity()))
        })
        .collect();
    if searching.is_empty() {
        return;
    }
    let mut asked = Vec::new();
    for (instance, owner) in searching {
        let Some(stand) = stand(world, owner) else {
            continue;
        };
        let heading = heading(world, owner, &mut asked);
        if let Some(mut player) = world.get_mut::<AnimationComponent>(instance)
            && let Some(track) = player.track_mut()
        {
            track.note(stand, seconds);
            track.heading = heading;
        }
    }
    for (_, course) in world.query_mut::<&mut Course>() {
        course.heard();
    }
    for object in asked {
        world.insert(object, Course::default());
    }
}

/// Where the object that shows a character is.
pub(crate) fn stand(world: &World, object: Entity) -> Option<Stand> {
    let (_, rotation, at) = world_matrix_of(world, object)?.to_scale_rotation_translation();
    Some(Stand { at, rotation })
}

/// How whoever moves the object says it holds itself: the nearest object above
/// it, or itself, that says.
pub(crate) fn held(world: &World, object: Entity) -> Held {
    let up = |&object: &Entity| world.get::<Parent>(object).map(|parent| parent.0);
    std::iter::successors(Some(object), up)
        .take(LEVELS)
        .find_map(|object| world.get::<Posture>(object))
        .map(|posture| Held {
            crouching: posture.crouching,
            swimming: posture.swimming,
            falling: posture.falling,
        })
        .unwrap_or_default()
}

/// Where the object is taken. Those that nobody was asked about yet are left
/// in `asked`.
fn heading(world: &World, object: Entity, asked: &mut Vec<Entity>) -> Option<Heading> {
    let up = |&object: &Entity| world.get::<Parent>(object).map(|parent| parent.0);
    for object in std::iter::successors(Some(object), up).take(LEVELS) {
        match world.get::<Course>(object) {
            Some(course) if course.is_said() => {
                return Some(Heading {
                    way: course.way.clone(),
                    speed: course.speed,
                    acceleration: course.acceleration,
                    // Objects look along -z.
                    front: (stand(world, object)?.rotation * DVec3::NEG_Z).as_vec3(),
                    faces: course.faces,
                    up: Stance::of(world, object) * Vec3::Y,
                });
            }
            Some(_) => {}
            None if !asked.contains(&object) => asked.push(object),
            None => {}
        }
    }
    None
}
