//! Objects held by a skeleton: a weapon in a hand, a hat on a head.
//!
//! [`SocketAttachmentComponent`] sits on the held object and names the
//! character and the socket (or bone). [`follow_sockets`] places the object
//! there once the game's systems and scripts are through, so it has where the
//! character went and the pose it shows in the same tick.

use engine_class_derive::{engine_class, world_component};
use glam::{DMat4, Mat4};
use pulsar_scenedb::{Entity, World};
use pulsar_world_registry::pulsar_scene_model::SceneWorldExt as _;
use pulsar_world_registry::pulsar_scene_model::attachments::{self, ComponentOwner};
use pulsar_world_registry::pulsar_scene_model::components::TransformValue;
use pulsar_world_registry::pulsar_scene_model::hierarchy_transform::{
    from_matrix, set_world_transform, to_matrix, world_matrix_of, world_transform_of,
};
use pulsar_world_registry::pulsar_scene_model::motion::ensure_can_move;
use pulsar_world_registry::pulsar_scene_model::object_ref::NamedObject;

use crate::component::{ANIMATION_COMPONENT, AnimationComponent};

/// The holding component's class name.
pub const SOCKET_ATTACHMENT_COMPONENT: &str = "SocketAttachmentComponent";

/// What the text in `target` last led to. A copy starts over.
#[derive(Debug, Default)]
struct Found(NamedObject);

impl Clone for Found {
    fn clone(&self) -> Self {
        Self::default()
    }
}

/// Holds the object it is on at a socket or bone of an animated character.
/// While it does, the object's position and rotation are the socket's (plus the
/// offset); its scale stays its own.
#[engine_class(category = "Animation", default, clone, debug, serialize, deserialize)]
pub struct SocketAttachmentComponent {
    /// The animated object that holds this one, by name or id.
    #[serde(default)]
    #[property]
    pub target: String,
    /// A socket of its skeleton, or else a bone, by name or id.
    #[serde(default)]
    #[property]
    pub socket: String,
    /// Where the object sits, as seen from the socket.
    #[serde(default)]
    #[property]
    pub offset_position: [f32; 3],
    /// How it is turned from the socket, degrees.
    #[serde(default)]
    #[property]
    pub offset_rotation: [f32; 3],
    #[serde(skip)]
    found: Found,
}

/// A `World` class; the plugin's root crate registers it.
#[world_component]
impl SocketAttachmentComponent {}

/// Where `socket` is in the model space of `animator`'s skeleton, as it is
/// shown now. `None`: no such socket or bone, or no pose yet.
fn socket_pose(animator: &AnimationComponent, socket: &str) -> Option<Mat4> {
    let skeleton = &animator.loaded_skeleton.as_ref()?;
    let held = (skeleton.sockets.iter())
        .find(|s| s.name == socket)
        .or_else(|| skeleton.sockets.get(socket));
    let bone = match held {
        Some(held) => held.bone_id.as_str(),
        None => {
            let named = skeleton.bones.iter().find(|b| b.name == socket);
            named.map_or(socket, |b| b.id.as_str())
        }
    };
    let index = animator.bone_ids.iter().position(|id| id == bone)?;
    let pose = Mat4::from_cols_array_2d(animator.shown_pose().get(index)?);
    Some(match held {
        Some(held) => pose * Mat4::from_cols_array(&held.local_transform.to_matrix().0),
        None => pose,
    })
}

/// The world matrix of `socket` on the first animator of `target` that has it.
fn socket_in_world(world: &World, target: Entity, socket: &str) -> Option<DMat4> {
    let local = attachments::instances(world, target)
        .into_iter()
        .filter_map(|instance| world.get::<AnimationComponent>(instance))
        .find_map(|animator| socket_pose(animator, socket))?;
    Some(world_matrix_of(world, target)? * local.as_dmat4())
}

/// Whether an object written at `now` needs no write to be at `wanted`.
fn is_there(now: &TransformValue, wanted: &TransformValue) -> bool {
    let near = |a: f32, b: f32| (a - b).abs() < 1e-3;
    (0..3).all(|i| (now.position[i] - wanted.position[i]).abs() < 1e-5)
        && (0..3).all(|i| near(now.rotation[i], wanted.rotation[i]))
}

/// Put every held object where its socket is.
pub fn follow_sockets(world: &mut World, seconds: f32) {
    profiling::profile_scope!("Animation::sockets");
    let holding: Vec<(Entity, Entity)> = world
        .query::<(&SocketAttachmentComponent, &ComponentOwner)>()
        .filter(|(_, (_, link))| link.is_enabled())
        .map(|(instance, (_, link))| (instance, link.entity()))
        .collect();
    for (instance, object) in holding {
        let Some(held) = world.get::<SocketAttachmentComponent>(instance) else {
            continue;
        };
        let (target, socket) = (held.target.clone(), held.socket.clone());
        let offset = TransformValue {
            position: held.offset_position.map(f64::from),
            rotation: held.offset_rotation,
            scale: [1.0; 3],
        };
        let mut found = std::mem::take(
            &mut match world.get_mut::<SocketAttachmentComponent>(instance) {
                Some(held) => held,
                None => continue,
            }
            .found
            .0,
        );
        let target = found.find(world, &target, seconds);
        if let Some(mut held) = world.get_mut::<SocketAttachmentComponent>(instance) {
            held.found.0 = found;
        }
        let Some(target) = target.filter(|target| *target != object) else {
            continue;
        };
        let Some(socket) = socket_in_world(world, target, &socket) else {
            continue;
        };
        let Some(now) = world_transform_of(world, object) else {
            continue;
        };
        if ensure_can_move(world, object).is_err() {
            continue;
        }
        let placed = from_matrix(socket * to_matrix(&offset));
        let wanted = TransformValue {
            scale: now.scale,
            ..placed
        };
        if !is_there(&now, &wanted) {
            set_world_transform(world, object, wanted);
        }
    }
}

/// The object `text` names, by id or else by name.
fn object_named(world: &World, text: &str) -> Result<Entity, String> {
    NamedObject::default()
        .find(world, text, 0.0)
        .ok_or_else(|| format!("no object `{}`", text.trim()))
}

/// The attachment on `object`.
fn attachment_of(world: &World, object: Entity) -> Option<Entity> {
    attachments::instances(world, object)
        .into_iter()
        .find(|instance| world.get::<SocketAttachmentComponent>(*instance).is_some())
}

/// Have the character `holder` hold the object `object` at `socket`, taking it
/// from whoever held it.
pub(crate) fn attach(
    world: &mut World,
    holder: Entity,
    object: &str,
    socket: &str,
) -> Result<(), String> {
    let object = object_named(world, object)?;
    let above = std::iter::successors(Some(holder), |&at| world.parent_of(at));
    if above.take(64).any(|at| at == object) {
        return Err("an object cannot hold itself or what it is part of".into());
    }
    ensure_can_move(world, object).map_err(|e| e.to_string())?;
    let animators = attachments::instances(world, holder);
    let mut loaded = animators
        .iter()
        .filter_map(|i| world.get::<AnimationComponent>(*i))
        .filter(|animator| animator.loaded_skeleton.is_some() && !animator.bone_ids.is_empty())
        .peekable();
    if loaded.peek().is_some() && !loaded.any(|a| socket_pose(a, socket).is_some()) {
        return Err(format!("the skeleton has no socket or bone `{socket}`"));
    }
    let target = world
        .stable_id_of(holder)
        .ok_or("the holding object has no id")?
        .to_owned();
    let instance = match attachment_of(world, object) {
        Some(instance) => instance,
        None => pulsar_world_registry::instances::attach_value(
            world,
            object,
            SocketAttachmentComponent::default(),
        )
        .map_err(|e| e.to_string())?,
    };
    let mut held = world
        .get_mut::<SocketAttachmentComponent>(instance)
        .ok_or("the attachment was not added")?;
    held.target = target;
    held.socket = socket.to_owned();
    Ok(())
}

/// Let go of `object` where it is. False: `holder` was not holding it.
pub(crate) fn detach(world: &mut World, holder: Entity, object: &str) -> Result<bool, String> {
    let object = object_named(world, object)?;
    let Some(instance) = attachment_of(world, object) else {
        return Ok(false);
    };
    let Some(target) = world
        .get::<SocketAttachmentComponent>(instance)
        .map(|held| held.target.clone())
    else {
        return Ok(false);
    };
    if object_named(world, &target) != Ok(holder) {
        return Ok(false);
    }
    Ok(attachments::detach(world, instance))
}

/// The object an animator's script call is about: its owner.
pub(crate) fn holder_of(world: &World, entity: Entity) -> Result<Entity, String> {
    let instance = crate::component::player_instance(world, entity)?;
    attachments::owner_of(world, instance)
        .ok_or_else(|| format!("the {ANIMATION_COMPONENT} is on no object, so it can hold nothing"))
}
