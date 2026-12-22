//! An animation graph whose id reaches the file index after the animator that
//! names it attached: the change of the index resolves the link again and the
//! graph loads (Pulsar-Native#2459). Nothing writes the animator in between.

mod common;

// The plugins as a game links them: their roots, with every registration.
use meshes_plugin as _;
use skeletal_animation_plugin as _;

use animation_component::AnimationComponent;
use common::{open_project, Game, PROJECT};
use pulsar_reflection::{AnimationGraphAssetKind, AssetKind as _, AssetRef};
use skeletal_assets::anim_graph::AnimationGraphAsset;

#[test]
fn a_graph_indexed_after_its_animator_attached_loads() {
    let _guard = PROJECT.lock().unwrap_or_else(|e| e.into_inner());
    let project = open_project();
    // A second graph, on disk and listed, with no id recorded yet.
    let mut graph =
        AnimationGraphAsset::parse(&std::fs::read_to_string(&project.graph_path).unwrap()).unwrap();
    let late_id = "0f6c1a52-7d4e-4c1b-9a3f-2b8e5d9c4a71";
    graph.id = AssetRef::parse(late_id).unwrap();
    let path = project.root.join("late.animgraph");
    std::fs::write(&path, graph.to_text().unwrap()).unwrap();
    project.index.refresh_path(&path).unwrap();

    let mut game = Game::new();
    let animator = game.with(|world| {
        let owner = world.spawn();
        let mut animator = AnimationComponent::default();
        animator.animation_graph = AssetRef::parse(late_id);
        animator.playing = true;
        animator.playback_rate = 1.0;
        let animator = pulsar_world_registry::attach_value(world, owner, animator).unwrap();
        let mesh = pulsar_world_registry::attach_value(
            world,
            owner,
            meshes_component::components::SkeletalMeshComponent::default(),
        )
        .unwrap();
        world
            .get_mut::<meshes_component::components::SkeletalMeshComponent>(mesh)
            .unwrap()
            .mesh_skeleton = AssetRef::parse(&project.skeleton_id);
        animator
    });
    game.tick(5);
    game.with(|w| {
        let a = w.get::<AnimationComponent>(animator).unwrap();
        assert!(a.animation_graph_id.is_zero(), "not indexed yet");
        assert!(a.loaded_graph.is_none());
    });

    project
        .index
        .record_typed_asset_id(AnimationGraphAssetKind::KIND, late_id, &path)
        .unwrap();
    game.tick_until("the late graph loads and draws a pose", move |w| {
        w.get::<AnimationComponent>(animator)
            .is_some_and(|a| a.loaded_graph.is_some() && a.bone_world_pose.len() == 3)
    });
}
