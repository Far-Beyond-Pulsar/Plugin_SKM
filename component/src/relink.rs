//! Animators whose asset links resolve to something else since they attached:
//! a graph, sequence or skeleton renamed, or indexed after the animator. So
//! are the graphs that compiled without an asset they name, once it is indexed.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use pulsar_reflection::{AssetKind, AssetRef};
use pulsar_scenedb::{AssetId, Entity, World};

use super::{AnimationComponent, asset_id_for_ref};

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

/// Whether the file index knows one of `missing` now. `known` keeps the
/// answers for one pass.
fn any_indexed(
    known: &mut HashMap<(&'static str, String), bool>,
    missing: &[(&'static str, String)],
) -> bool {
    if missing.is_empty() {
        return false;
    }
    let Some(root) = engine_state::get_project_path() else {
        return false;
    };
    let Ok(Some(index)) = engine_fs::open_project_file_index(Path::new(&root)) else {
        return false;
    };
    missing.iter().any(|(kind, id)| {
        *known
            .entry((*kind, id.clone()))
            .or_insert_with(|| matches!(index.path_for_asset_id_kind(kind, id), Ok(Some(_))))
    })
}

/// Attach again every animator with a link that now resolves to another file.
///
/// A link that stopped resolving (its file removed, or gone for the moment of a
/// rename) keeps what it resolved to, so a playing animator keeps what it has
/// loaded until the link is written or the level loads again.
///
/// A graph missing an asset that is indexed now is queued to compile again,
/// once for every animator running it. Returns how many animators attached and
/// graphs were queued.
pub fn relink_animators(world: &mut World) -> usize {
    let mut resolved = Resolved::new();
    let mut moved: Vec<Entity> = Vec::new();
    let mut incomplete: BTreeSet<String> = BTreeSet::new();
    let mut known = HashMap::new();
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
        if let Some(source) = &animator.graph_source_path {
            if any_indexed(&mut known, &animator.graph_unresolved) {
                incomplete.insert(source.clone());
            }
        }
    }
    for &entity in &moved {
        if let Some(mut animator) = world.get_mut::<AnimationComponent>(entity) {
            animator.attach_assets();
        }
    }
    let queued: usize = incomplete
        .iter()
        .map(|source| world.asset_source_changed(source))
        .sum();
    moved.len() + queued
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
