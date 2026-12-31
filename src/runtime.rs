//! What the animation plugin registers for a game (and the editor): every
//! runtime contribution, grouped by the engine seam it plugs into.

use animation_component::{
    animation_asset_changed, flush_animation_notifies, follow_sockets, read_assets_ahead, records,
    register_notify_events, relink_animators, show_pose, AnimationComponent, AnimationPhase,
    AnimationTimelineDriver, SocketAttachmentComponent,
};
use engine_backend::scene::game_hooks::{
    AssetChangedRegistration, AssetLinksChangedRegistration, AssetReadAheadRegistration,
    BeforeSaveRegistration, ScriptVariableResolver, TickPhaseRegistration,
};
use engine_backend::scene::{ClassSpec, ComponentsBuilder};
use helio_component::skinning::{SkeletalPose, SkeletalPoseAccess};
use pulsar_class::records::RecordMigrationRegistration;
use pulsar_scenedb::World;
use pulsar_world_registry::systems::{System, COMPONENTS};

/// Everything the animation plugin registers for a game.
pub(crate) fn build(p: &mut pulsar_plugins::PluginBuilder) {
    // ── Component classes ───────────────────────────────────────────────────

    p.components().class::<AnimationComponent>(ClassSpec {
        systems: &[NOTIFY_EVENTS],
        ..ClassSpec::default()
    });

    // What a character holds at a socket or bone.
    p.components()
        .class::<SocketAttachmentComponent>(ClassSpec::default());

    // ── Game loop ───────────────────────────────────────────────────────────

    // The animation: its phase before the game's systems (physics reads this
    // frame's pose), its notifies after the scripts.
    p.add(TickPhaseRegistration {
        origin: p.origin(),
        name: "skeletal_animation",
        before_systems: Some(|delta_seconds| {
            let mut phase = AnimationPhase::new(delta_seconds);
            Box::new(move |world| phase.go_on(world))
        }),
        after_scripts: Some(publish_animation_notifies),
    });
    // Held objects go to their sockets after physics and the scripts have
    // moved whoever holds them.
    p.add(TickPhaseRegistration {
        origin: p.origin(),
        name: "skeletal_animation_sockets",
        before_systems: None,
        after_scripts: Some(|world, _, _| follow_sockets(world, SOCKET_SEARCH_STEP)),
    });

    // A saved game keeps where each sequence was (the component says what
    // else).
    p.add(BeforeSaveRegistration {
        origin: p.origin(),
        name: "animation.playback",
        before_save: |world, _scope| animation_component::keep_playback(world),
    });

    // An animator's events, for scripts, are the notifies its animation
    // assets declare.
    p.add(crate::event_source::source(p.origin()));
    p.add(crate::event_source::sequence_source(p.origin()));
    p.add(crate::event_source::legacy_sequence_slot(p.origin()));

    // A changed animation asset file recompiles the running graphs that
    // depend on it (a sequence, Blend Space, rig or Montage the graph names).
    p.add(AssetChangedRegistration {
        origin: p.origin(),
        name: "animation.graph_dependencies",
        on_changed: animation_asset_changed,
    });

    // An animator keeps the ids its links resolved to; a changed file index
    // resolves them again.
    p.add(AssetLinksChangedRegistration {
        origin: p.origin(),
        name: "animation.asset_links",
        relink: relink_animators,
    });
    p.add(AssetReadAheadRegistration {
        origin: p.origin(),
        name: "animation.asset_read_ahead",
        read: read_assets_ahead,
    });

    // ── Timelines ───────────────────────────────────────────────────────────

    // A sequence's animation clips pose the bound object's animator.
    p.add(pulsar_timeline::DriverRegistration {
        origin: p.origin(),
        name: "animation",
        label: "Animation",
        extensions: &["animseq"],
        driver: &AnimationTimelineDriver,
    });

    // ── Skinning ────────────────────────────────────────────────────────────

    // A physics rig reads and drives the animated pose
    // (`helio_component::skinning`).
    p.add(SkeletalPoseAccess {
        origin: p.origin(),
        name: "animation.animator_pose",
        of_mesh: false,
        component: pulsar_scenedb::component_id::<AnimationComponent>,
        pose: |world, instance| {
            let animator = world.get::<AnimationComponent>(instance)?;
            Some(SkeletalPose {
                mesh: animator.mesh.clone(),
                bone_ids: animator.bone_ids.to_vec(),
                bone_world_pose: animator.animated_pose().to_vec(),
            })
        },
        drive_bones: |world, instance, bones| {
            let driven = world
                .get_mut::<AnimationComponent>(instance)
                .is_some_and(|mut animator| animator.apply_physics_bones(bones));
            show_pose(world, instance);
            driven
        },
        release_bones: |world, instance| {
            if let Some(mut animator) = world.get_mut::<AnimationComponent>(instance) {
                animator.clear_physics_pose();
            }
            show_pose(world, instance);
        },
    });

    // ── Level records ───────────────────────────────────────────────────────

    // A skinned mesh record that held its animation gets an animator record.
    p.add(RecordMigrationRegistration {
        origin: p.origin(),
        name: "animation.split_animator",
        description: records::SPLIT,
        entries: Some(records::split_animator),
        from_props: None,
        stale_props: &[],
        retired_fields: &[],
    });

    // ── Asset updates ───────────────────────────────────────────────────────

    // Animation files changed on disk are animation updates (see
    // [`animation_change`]).
    p.add(engine_fs::AssetChangeKind {
        origin: p.origin(),
        id: "animation.files",
        kind_of: animation_change,
    });
}

/// How much the search for a holder named by a name that nothing has yet
/// advances each tick: the phase is not told how long the tick was.
const SOCKET_SEARCH_STEP: f32 = 1.0 / 60.0;

/// What the animators play can be subscribed to before the first script runs.
const NOTIFY_EVENTS: System = System::new("pulsar.animation.notify_events", |frame| {
    register_notify_events(frame.world, frame.events);
})
.after(&[COMPONENTS]);

fn publish_animation_notifies(
    world: &mut World,
    hub: &pulsar_events::EventHub,
    resolve: ScriptVariableResolver,
) {
    flush_animation_notifies(world, hub, resolve);
}

/// The custom asset kind animation files publish their updates under.
pub const ANIMATION_ASSET_KIND: &str = "animation";

/// Files of the animation family (skeleton, sequence, blend space, Montage,
/// graph, IK rig and retarget assets, pose database).
pub fn is_animation_extension(extension: &str) -> bool {
    [
        "skeleton",
        "animseq",
        "blendspace",
        "montage",
        "animgraph",
        "ikrig",
        "ikretarget",
        "animretarget",
        "posedb",
    ]
    .iter()
    .any(|known| extension.eq_ignore_ascii_case(known))
}

/// An animation file changed on disk is an animation update: the project
/// watcher publishes it and the asset-changed hooks
/// (`reload_animation_dependencies`) reload what uses it. The editor's
/// animation saves publish nothing themselves, so nothing reloads twice.
pub fn animation_change(path: &std::path::Path) -> Option<ui_types_common::AssetKind> {
    path.extension()
        .and_then(|ext| ext.to_str())
        .filter(|ext| is_animation_extension(ext))
        .map(|_| ui_types_common::AssetKind::Custom(ANIMATION_ASSET_KIND.to_string()))
}

#[cfg(test)]
mod tests {
    /// Every registration of the plugin names this root, so it resolves to
    /// the plugin's id.
    #[test]
    fn every_registration_resolves_to_the_plugin() {
        let ours: Vec<_> = pulsar_plugins::contributions()
            .into_iter()
            .filter(|summary| summary.origin == pulsar_plugins::origin!())
            .collect();
        assert!(ours
            .iter()
            .any(|summary| summary.category == "component.class"));
        for summary in &ours {
            assert_eq!(
                pulsar_plugins::plugin_of(summary.origin).map(|plugin| plugin.id.as_str()),
                Some("pulsar.animation"),
                "{summary:?}"
            );
        }
    }

    #[test]
    fn the_animation_family_is_recognised_by_extension_only() {
        use super::{animation_change, is_animation_extension, ANIMATION_ASSET_KIND};
        for extension in [
            "skeleton",
            "animseq",
            "blendspace",
            "montage",
            "animgraph",
            "ikrig",
            "ikretarget",
            "animretarget",
            "posedb",
            "ANIMSEQ",
        ] {
            assert!(is_animation_extension(extension), "{extension}");
        }
        for extension in ["png", "mat", "json", "animmontage", "anim_graph", ""] {
            assert!(!is_animation_extension(extension), "{extension}");
        }
        let animation = ui_types_common::AssetKind::Custom(ANIMATION_ASSET_KIND.to_string());
        assert_eq!(
            animation_change(std::path::Path::new("a/walk.animseq")),
            Some(animation.clone())
        );
        assert_eq!(
            animation_change(std::path::Path::new("a/body.SKELETON")),
            Some(animation)
        );
        assert_eq!(animation_change(std::path::Path::new("a/rock.png")), None);
    }

    #[test]
    fn the_animator_class_is_registered() {
        assert!(pulsar_world_registry::component_id_for_class(
            animation_component::ANIMATION_COMPONENT
        )
        .is_some());
    }
}
