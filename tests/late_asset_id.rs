//! An animation graph whose id reaches the file index after the animator that
//! names it attached: the change of the index resolves the link again and the
//! graph loads (Pulsar-Native#2459). Nothing writes the animator in between.
//! The same for a sequence the graph names, indexed after the graph compiled.

#![expect(clippy::disallowed_methods)]

mod common;

// The plugins as a game links them: their roots, with every registration.
use meshes_plugin as _;
use skeletal_animation_plugin as _;

use animation_component::AnimationComponent;
use common::{open_project, sequence_text, Game, PROJECT};
use pulsar_reflection::{
    AnimationGraphAssetKind, AnimationSequenceAssetKind, AssetKind as _, AssetRef,
};
use skeletal_assets::anim_graph::AnimationGraphAsset;
use skeletal_assets::assets::SkeletonAsset;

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

#[test]
fn a_graph_compiles_again_when_a_sequence_it_names_is_indexed() {
    let _guard = PROJECT.lock().unwrap_or_else(|e| e.into_inner());
    let project = open_project();
    // A sequence on disk and listed, with no id recorded yet, and an indexed
    // graph playing it.
    let skeleton =
        SkeletonAsset::parse(&std::fs::read_to_string(project.root.join("body.skeleton")).unwrap())
            .unwrap();
    let sequence_id = "3d1b7c90-52aa-4f0e-8b64-9c1e0a7d2f35";
    let (_, text) = sequence_text(&skeleton, Some(sequence_id), 2.0);
    let sequence_path = project.root.join("late.animseq");
    std::fs::write(&sequence_path, text).unwrap();
    project.index.refresh_path(&sequence_path).unwrap();

    let graph_text = std::fs::read_to_string(&project.graph_path)
        .unwrap()
        .replace(&project.sequence_id, sequence_id);
    let mut graph = AnimationGraphAsset::parse(&graph_text).unwrap();
    let graph_id = "8a2e4f61-0b3d-47c9-a5f8-1d6c3e9b7a02";
    graph.id = AssetRef::parse(graph_id).unwrap();
    let graph_path = project.root.join("early.animgraph");
    std::fs::write(&graph_path, graph.to_text().unwrap()).unwrap();
    project.index.refresh_path(&graph_path).unwrap();
    project
        .index
        .record_typed_asset_id(AnimationGraphAssetKind::KIND, graph_id, &graph_path)
        .unwrap();

    let mut game = Game::new();
    let animator = game.with(|world| {
        let owner = world.spawn();
        let mut animator = AnimationComponent::default();
        animator.animation_graph = AssetRef::parse(graph_id);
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
    game.tick_until("the graph fails to compile", move |w| {
        w.get::<AnimationComponent>(animator)
            .is_some_and(|a| !a.graph_diagnostics.is_empty())
    });
    game.with(|w| {
        let a = w.get::<AnimationComponent>(animator).unwrap();
        assert!(a.loaded_graph.is_none(), "its sequence is not indexed yet");
    });

    project
        .index
        .record_typed_asset_id(
            AnimationSequenceAssetKind::KIND,
            sequence_id,
            &sequence_path,
        )
        .unwrap();
    game.tick_until("the graph compiles and draws a pose", move |w| {
        w.get::<AnimationComponent>(animator)
            .is_some_and(|a| a.loaded_graph.is_some() && a.bone_world_pose.len() == 3)
    });
}
