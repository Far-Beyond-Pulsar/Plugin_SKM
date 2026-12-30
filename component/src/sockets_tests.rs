//! Objects held at sockets and bones follow the pose of the tick.

use super::phase3_tests::*;
use super::*;
use crate::sockets::{SocketAttachmentComponent, attach, detach, follow_sockets};
use pulsar_scene_model::components::{Transform, TransformValue};
use pulsar_scene_model::{SceneWorldExt as _, SpawnObject};
use pulsar_scenedb::{Entity, World};
use skeletal_assets::math::{Transform as AssetTransform, Vec3 as AssetVec3};
use skeletal_assets::sockets::Socket;

const TICK: f32 = 0.5;

/// A character at `x` that walks its rig, with a socket `Hand` 1 m above bone
/// `b1`, and an object named `sword`.
fn scene(x: f64) -> (World, Entity, Entity) {
    let mut rig = rig();
    let mut asset = (*rig.skeleton).clone();
    let skeleton = asset.skeleton();
    let socket = Socket {
        id: "hand".into(),
        name: "Hand".into(),
        bone_id: "b1".into(),
        local_transform: AssetTransform {
            translation: AssetVec3::new(0.0, 1.0, 0.0),
            ..AssetTransform::IDENTITY
        },
    };
    asset.sockets.add(&skeleton, socket).unwrap();
    rig.skeleton = Arc::new(asset);
    let graph = walk_graph(&rig, false);
    let mut world = World::new();
    let holder = object(&mut world, "hero", [x, 0.0, 0.0], 1.0);
    let sword = object(&mut world, "sword", [9.0, 9.0, 9.0], 2.0);
    pulsar_world_registry::attach_value(&mut world, holder, component(&rig, &graph)).unwrap();
    (world, holder, sword)
}

fn object(world: &mut World, name: &str, position: [f64; 3], size: f32) -> Entity {
    world
        .spawn_object(SpawnObject {
            transform: TransformValue {
                position,
                scale: [size; 3],
                ..TransformValue::default()
            },
            ..SpawnObject::new(name)
        })
        .unwrap()
}

fn tick(world: &mut World) {
    // A whole frame: an animator steps again once its notifies are out.
    frame(world, &registered_hub(), TICK, &mut Default::default());
    follow_sockets(world, TICK);
}

fn at(world: &World, entity: Entity) -> TransformValue {
    world.get::<Transform>(entity).unwrap().load()
}

fn close(a: [f64; 3], b: [f64; 3]) -> bool {
    a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-4)
}

#[test]
fn a_held_object_is_at_the_socket_of_this_ticks_pose_and_stays_when_let_go() {
    let (mut world, holder, sword) = scene(10.0);
    attach(&mut world, holder, "sword", "Hand").unwrap();
    // b1 slides 4 m along x in 2 s. b0's 8 m along z are root motion,
    // which is left out of the pose by default.
    tick(&mut world);
    let p = at(&world, sword).position;
    assert!(close(p, [11.0, 1.0, 0.0]), "{p:?}");
    tick(&mut world);
    let p = at(&world, sword).position;
    assert!(close(p, [12.0, 1.0, 0.0]), "{p:?}");
    assert_eq!(at(&world, sword).scale, [2.0; 3], "its size is its own");

    // Whoever moves the holder after the pose still takes it along.
    let mut hero = world.get_mut::<Transform>(holder).unwrap();
    let mut moved = hero.load();
    moved.position[0] = 20.0;
    hero.set(moved);
    drop(hero);
    follow_sockets(&mut world, TICK);
    assert!(close(at(&world, sword).position, [22.0, 1.0, 0.0]));

    assert_eq!(detach(&mut world, holder, "sword"), Ok(true));
    tick(&mut world);
    assert!(close(at(&world, sword).position, [22.0, 1.0, 0.0]));
    assert_eq!(detach(&mut world, holder, "sword"), Ok(false));
}

#[test]
fn a_bone_holds_as_a_socket_does_and_an_offset_moves_from_there() {
    let (mut world, holder, sword) = scene(0.0);
    attach(&mut world, holder, "sword", "b1").unwrap();
    let held = pulsar_scene_model::attachments::instances(&world, sword)[0];
    world
        .get_mut::<SocketAttachmentComponent>(held)
        .unwrap()
        .offset_position = [0.0, 0.0, 0.5];
    tick(&mut world);
    let p = at(&world, sword).position;
    assert!(close(p, [1.0, 0.0, 0.5]), "{p:?}");
}

#[test]
fn what_cannot_be_held_is_refused() {
    let (mut world, holder, _) = scene(0.0);
    tick(&mut world);
    assert!(attach(&mut world, holder, "sword", "Tail").is_err());
    assert!(attach(&mut world, holder, "hero", "Hand").is_err());
    assert!(attach(&mut world, holder, "nothing", "Hand").is_err());
}
