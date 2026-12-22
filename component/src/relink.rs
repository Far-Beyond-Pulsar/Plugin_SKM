//! Animators whose asset links resolve to something else since they attached:
//! a graph, sequence or skeleton renamed, or indexed after the animator.

use std::collections::HashMap;

use pulsar_reflection::{AssetKind, AssetRef};
use pulsar_scenedb::{AssetId, Entity, World};

use super::{asset_id_for_ref, AnimationComponent};

/// Ids by (kind, reference), for one pass: many animators share their links.
type Resolved = HashMap<(&'static str, String), AssetId>;

fn resolve<K: AssetKind>(resolved: &mut Resolved, reference: Option<&AssetRef<K>>) -> AssetId {
    let Some(named) = reference else {
        return AssetId::ZERO;
    };
    *resolved
        .entry((K::KIND, named.as_str().to_string()))
        .or_insert_with(|| asset_id_for_ref(reference))
}

/// Attach again every animator with a link that now resolves to another file.
///
/// A link that stopped resolving (its file removed, or gone for the moment of a
/// rename) keeps what it resolved to, so a playing animator keeps what it has
/// loaded until the link is written or the level loads again.
pub fn relink_animators(world: &mut World) -> usize {
    let mut resolved = Resolved::new();
    let mut moved: Vec<Entity> = Vec::new();
    for (entity, animator) in world.query::<&AnimationComponent>() {
        let links = [
            (
                resolve(&mut resolved, animator.skeleton.as_ref()),
                animator.skeleton_asset_id,
            ),
            (
                resolve(&mut resolved, animator.legacy_animation.as_ref()),
                animator.animation_asset_id,
            ),
            (
                resolve(&mut resolved, animator.animation_graph.as_ref()),
                animator.animation_graph_id,
            ),
        ];
        if links
            .iter()
            .any(|(now, held)| !now.is_zero() && now != held)
        {
            moved.push(entity);
        }
    }
    for &entity in &moved {
        if let Some(mut animator) = world.get_mut::<AnimationComponent>(entity) {
            animator.attach_assets();
        }
    }
    moved.len()
}

#[cfg(test)]
mod tests {
    use super::super::collect_animation_assets;
    use super::*;

    /// A write must not look a link up: what is counted is what attaching
    /// stored, with no project open to resolve anything against.
    #[test]
    fn the_counted_assets_are_the_attached_ids() {
        let id = |name: &str| AssetId::of("kind", name);
        let animator = AnimationComponent {
            animation_graph: AssetRef::parse("33333333-3333-4333-8333-333333333333"),
            skeleton_asset_id: id("body.skeleton"),
            animation_asset_id: id("walk.animseq"),
            animation_graph_id: id("locomotion.animgraph"),
            ..Default::default()
        };
        let mut counted = Vec::new();
        collect_animation_assets(
            (&animator as *const AnimationComponent).cast(),
            &mut counted,
        );
        assert_eq!(
            counted,
            [
                animator.skeleton_asset_id.handle(),
                animator.animation_asset_id.handle(),
                animator.animation_graph_id.handle(),
            ]
        );
    }
}
