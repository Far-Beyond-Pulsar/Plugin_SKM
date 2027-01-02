//! An animator attaches its assets again on every write of it, on the thread
//! that ticks the game: a link already resolved is answered without asking the
//! file index or the disk, until the index says links changed
//! (Pulsar-Native#2789).

#![expect(clippy::disallowed_methods)]

mod common;

// The plugins as a game links them: their roots, with every registration.
use meshes_plugin as _;
use skeletal_animation_plugin as _;

use animation_component::AnimationComponent;
use common::{open_project, PROJECT};
use editor_task_queue::{blocking_snapshots, register_current_thread, ThreadRole, ThreadSpec};
use pulsar_reflection::{AssetKind as _, AssetRef, SkeletonAssetKind};

/// UI-thread file and index calls made by the animator so far.
fn blocked() -> u64 {
    blocking_snapshots()
        .iter()
        .filter(|site| site.location.file().ends_with("component.rs"))
        .map(|site| site.count)
        .sum()
}

#[test]
fn a_resolved_link_is_not_asked_for_again_until_the_links_change() {
    let _guard = PROJECT.lock().unwrap_or_else(|e| e.into_inner());
    let project = open_project();
    let id = project.skeleton_id.clone();
    let index = project.index.clone();
    let path = project.root.join("late.skeleton");
    std::fs::write(&path, "{}").unwrap();
    index.refresh_path(&path).unwrap();

    std::thread::spawn(move || {
        let _ui = register_current_thread(ThreadSpec::new("test-ui", ThreadRole::Main));
        let mut animator = AnimationComponent::default();
        animator.skeleton = AssetRef::parse(&id);
        animator.attach_assets();
        assert!(!animator.skeleton_asset_id.is_zero());
        let first = blocked();
        animator.attach_assets();
        animator.attach_assets();
        assert_eq!(blocked(), first, "answered from what was resolved");

        let late = "5b9e2c74-1f0a-4d3e-8a61-7c2d9e4b0f18";
        animator.skeleton = AssetRef::parse(late);
        animator.attach_assets();
        assert!(animator.skeleton_asset_id.is_zero(), "not indexed yet");
        index
            .record_typed_asset_id(SkeletonAssetKind::KIND, late, &path)
            .unwrap();
        animator.attach_assets();
        assert!(!animator.skeleton_asset_id.is_zero(), "resolved again");
    })
    .join()
    .unwrap();
}
