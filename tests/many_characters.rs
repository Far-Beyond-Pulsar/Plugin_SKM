//! A crowd of animated characters: those too small to tell apart show one pose
//! together, and what the animation phase costs, through the real wiring
//! (`tests/animator_meshes.rs`). Headless: no window and no GPU.
//!
//! `cargo test --release --test many_characters -- --ignored --nocapture`
//! prints the cost.

mod common;

use meshes_plugin as _;
use skeletal_animation_plugin as _;

use std::sync::Arc;

use animation_component::{run_animation_phase, AnimationComponent, AnimationPhase};
use common::{open_project_of, Game, Project, PROJECT};
use meshes_component::components::{ShownShared, SkeletalMeshComponent};
use pulsar_reflection::{AssetRef, SkeletonAssetKind};
use pulsar_scenedb::{Entity, World};
use pulsar_world_registry::pulsar_scene_model::components::{Transform, TransformValue};
use pulsar_world_registry::pulsar_scene_model::Parent;
use skeletal_assets::runtime::graph::Value;

/// Bones of a game character without fingers and face.
const BONES: usize = 60;

fn character(
    world: &mut World,
    project: &Project,
    mesh: &Arc<skeletal_assets::skmesh::SkeletalMeshAsset>,
) -> Entity {
    // On a child of what moves, as an NPC's body is.
    let mover = world.spawn();
    world.insert(mover, Transform::new(TransformValue::default()));
    let owner = world.spawn();
    world.insert(owner, Transform::new(TransformValue::default()));
    world.insert(owner, Parent(mover));
    let entity =
        pulsar_world_registry::attach_value(world, owner, SkeletalMeshComponent::default())
            .expect("the meshes plugin registers the component");
    let mut component = world.get_mut::<SkeletalMeshComponent>(entity).unwrap();
    component.loaded_mesh = Some(mesh.clone());
    component.mesh_skeleton = AssetRef::<SkeletonAssetKind>::parse(&project.skeleton_id);
    drop(component);
    let mut animator = AnimationComponent::default();
    animator.animation_graph = AssetRef::parse(&project.graph_id);
    animator.playing = true;
    animator.playback_rate = 1.0;
    pulsar_world_registry::attach_value(world, owner, animator).unwrap()
}

fn mesh_asset() -> Arc<skeletal_assets::skmesh::SkeletalMeshAsset> {
    let mut asset = skeletal_assets::skmesh::SkeletalMeshAsset::new(None);
    asset.joints = (0..BONES)
        .map(|i| skeletal_assets::skmesh::Joint {
            bone: format!("b{i}"),
            inverse_bind: skeletal_assets::math::Mat4::IDENTITY.0,
        })
        .collect();
    Arc::new(asset)
}

/// `count` characters, each at its own point of the walk.
fn crowd(project: &Project, count: usize) -> (Game, Vec<Entity>) {
    let mut game = Game::new();
    let mesh = mesh_asset();
    let animators: Vec<Entity> =
        game.with(|w| (0..count).map(|_| character(w, project, &mesh)).collect());
    game.tick_until("the animators draw a pose", |w| {
        animators.iter().all(|a| {
            w.get::<AnimationComponent>(*a)
                .is_some_and(|a| a.loaded_graph.is_some() && a.bone_world_pose.len() == BONES)
        })
    });
    game.with(|w| {
        for (i, a) in animators.iter().enumerate() {
            let mut a = w.get_mut::<AnimationComponent>(*a).unwrap();
            a.advance((i as f32 * 0.618_034).fract() * 2.0);
        }
    });
    (game, animators)
}

/// Their meshes are drawn `span` of the view's height large.
fn drawn_as(world: &World, span: f32) {
    // The largest answer of the last tenth of a second counts, for several
    // views of one scene.
    std::thread::sleep(std::time::Duration::from_millis(120));
    for (_, mesh) in world.query::<&SkeletalMeshComponent>() {
        mesh.drawn_as(span, true);
    }
}

fn animator(world: &World, entity: Entity) -> &AnimationComponent {
    world.get::<AnimationComponent>(entity).unwrap()
}

/// The largest distance between a bone's places in two poses.
fn apart(a: &[[[f32; 4]; 4]], b: &[[[f32; 4]; 4]]) -> f32 {
    assert_eq!(a.len(), b.len());
    let far = |(a, b): (&[[f32; 4]; 4], &[[f32; 4]; 4])| {
        (0..3)
            .map(|i| (a[3][i] - b[3][i]).abs())
            .fold(0.0, f32::max)
    };
    a.iter().zip(b).map(far).fold(0.0, f32::max)
}

#[test]
fn far_characters_show_one_pose_together() {
    let _guard = PROJECT.lock().unwrap_or_else(|e| e.into_inner());
    let project = open_project_of(BONES);
    let (game, animators) = crowd(&project, 300);
    game.with(|w| {
        drawn_as(w, 0.3);
        run_animation_phase(w, 1.0 / 60.0);
        assert!(animators.iter().all(|a| !animator(w, *a).shares_pose()));
        let own: Vec<_> = animators
            .iter()
            .map(|a| animator(w, *a).animated_pose().to_vec())
            .collect();

        drawn_as(w, 0.03);
        run_animation_phase(w, 0.0);
        let mut poses = std::collections::HashSet::new();
        for (a, own) in animators.iter().zip(&own) {
            let a = animator(w, *a);
            assert!(a.shares_pose());
            poses.insert(a.animated_pose().as_ptr());
            // 2 m a second for a thirtieth of one.
            let off = apart(a.animated_pose(), own);
            assert!(off < 2.0 / 30.0 + 0.01, "{off} m from where it is");
        }
        // Two seconds of one clip at thirty poses a second.
        assert!((30..=61).contains(&poses.len()), "{} poses", poses.len());
        for (_, shown) in w.query::<&ShownShared>() {
            assert!(poses.contains(&shown.0.pose.as_ptr()));
        }
        assert_eq!(w.query::<&ShownShared>().count(), animators.len());
    });
}

#[test]
fn one_that_comes_closer_is_where_it_would_have_been() {
    let _guard = PROJECT.lock().unwrap_or_else(|e| e.into_inner());
    let project = open_project_of(BONES);
    let (game, animators) = crowd(&project, 8);
    let run = |span: f32| {
        game.with(|w| {
            drawn_as(w, span);
            for _ in 0..25 {
                run_animation_phase(w, 1.0 / 60.0);
            }
        });
    };
    let poses = || {
        game.with(|w| {
            let own = |a: &Entity| {
                let a = animator(w, *a);
                assert!(!a.shares_pose());
                a.animated_pose().to_vec()
            };
            animators.iter().map(own).collect::<Vec<_>>()
        })
    };
    // The walk is two seconds, 120 phases: 25, 94 and the one that brings
    // them back are one round of it.
    run(0.3);
    let before = poses();
    run(0.01);
    game.with(|w| assert!(animators.iter().all(|a| animator(w, *a).shares_pose())));
    game.with(|w| {
        drawn_as(w, 0.01);
        for _ in 0..94 {
            run_animation_phase(w, 1.0 / 60.0);
        }
        drawn_as(w, 0.3);
        run_animation_phase(w, 1.0 / 60.0);
        assert_eq!(w.query::<&ShownShared>().count(), 0);
    });
    for (before, after) in before.iter().zip(&poses()) {
        let off = apart(before, after);
        assert!(off < 0.01, "{off} m from where it was a round ago");
    }
}

/// Everyone walks along x at 1.2 m/s: where they are in `frame`, of 60 a second.
fn walk(w: &mut World, frame: u16) {
    let movers: Vec<Entity> = w.query::<&Parent>().map(|(_, p)| p.0).collect();
    for mover in movers {
        let mut at = w.get_mut::<Transform>(mover).unwrap();
        at.get_mut().position[0] = f64::from(frame) * 0.02;
    }
}

/// The parameter of its graph that follows how fast it moves, cm/s.
fn speed_of(w: &World, instance: Entity) -> f32 {
    let player = animator(w, instance).animation().unwrap();
    match player.parameter("Speed") {
        Some(Value::Float(speed)) => *speed,
        other => panic!("{other:?}"),
    }
}

/// Where one stands is looked at once a pose, and over all the time since.
#[test]
fn far_ones_know_how_fast_they_walk_also_as_they_come_near() {
    let _guard = PROJECT.lock().unwrap_or_else(|e| e.into_inner());
    let project = open_project_of(BONES);
    let (game, animators) = crowd(&project, 40);
    game.with(|w| {
        // Far away, then near, then far again.
        for (frames, span) in [(0..90, 0.01), (90..120, 0.5), (120..150, 0.03)] {
            drawn_as(w, span);
            for frame in frames {
                walk(w, frame);
                run_animation_phase(w, 1.0 / 60.0);
                for animator in animators.iter().filter(|_| frame > 80) {
                    let speed = speed_of(w, *animator);
                    assert!((speed - 120.0).abs() < 1.0, "{speed} in frame {frame}");
                }
            }
        }
    });
}

#[test]
fn far_ones_move_their_clocks_once_a_pose_in_turn() {
    let _guard = PROJECT.lock().unwrap_or_else(|e| e.into_inner());
    let project = open_project_of(BONES);
    let (game, animators) = crowd(&project, 300);
    game.with(|w| {
        let clock = |w: &World, a: &Entity| {
            let report = &animator(w, *a).animation().unwrap().report;
            (report.spans[0].to, report.advanced)
        };
        let clocks = |w: &World| -> Vec<_> { animators.iter().map(|a| clock(w, a)).collect() };
        drawn_as(w, 0.01);
        for _ in 0..12 {
            run_animation_phase(w, 1.0 / 60.0);
        }
        // Under a fiftieth of the view a pose stands for four of these phases.
        for _ in 0..12 {
            let before = clocks(w);
            run_animation_phase(w, 1.0 / 60.0);
            let after = clocks(w);
            let moved = before.iter().zip(&after).filter(|(a, b)| a.0 != b.0);
            let moved = moved.count();
            assert!((60..=90).contains(&moved), "{moved} moved in one phase");
            assert!(after.iter().all(|a| (a.1 - 4.0 / 60.0).abs() < 1e-4));
        }
        // A frame longer than that moves them all.
        let before = clocks(w);
        run_animation_phase(w, 0.1);
        let after = clocks(w);
        assert!(before.iter().zip(&after).all(|(a, b)| a.0 != b.0));
    });
}

/// A frame may be drawn between two pieces of the phase, and an editor's panel
/// may take a character away there.
#[test]
fn a_phase_in_pieces_shows_everyone_at_once_and_passes_over_who_is_gone() {
    let _guard = PROJECT.lock().unwrap_or_else(|e| e.into_inner());
    let project = open_project_of(BONES);
    let (game, mut animators) = crowd(&project, 2_100);
    game.with(|w| {
        let shown = |w: &World| -> std::collections::HashMap<Entity, u64> {
            let shown = w.query::<&ShownShared>();
            shown.map(|(mesh, pose)| (mesh, pose.0.id())).collect()
        };
        let clock = |w: &World, a: Entity| animator(w, a).animation().unwrap().report.spans[0].to;
        drawn_as(w, 0.01);
        for _ in 0..12 {
            run_animation_phase(w, 1.0 / 60.0);
        }
        let before = shown(w);
        assert_eq!(before.len(), animators.len());
        let clocks: Vec<f64> = animators.iter().map(|a| clock(w, *a)).collect();
        // Longer than a pose stands for: everyone's turn.
        let mut phase = AnimationPhase::new(0.1);
        let mut pieces = 1;
        while phase.go_on(w).is_continue() {
            pieces += 1;
            if pieces == 3 {
                w.despawn(animators.remove(7));
            }
            let now = shown(w);
            assert!(before.iter().all(|(mesh, pose)| now[mesh] == *pose));
        }
        assert_eq!(pieces, 5, "both halves of the crowd have their own");
        let now = shown(w);
        let moved = before.iter().filter(|(mesh, pose)| now[*mesh] != **pose);
        assert_eq!(moved.count(), animators.len());
        let clocks = clocks.iter().enumerate().filter(|(i, _)| *i != 7);
        for (a, (_, before)) in animators.iter().zip(clocks) {
            assert_ne!(clock(w, *a), *before);
        }
    });
}

#[test]
#[ignore = "a measurement"]
fn the_cost_of_a_crowd() {
    let _guard = PROJECT.lock().unwrap_or_else(|e| e.into_inner());
    let project = open_project_of(BONES);
    // They walk, and the graph follows how fast.
    for (count, span) in [(1_000, None), (1_000, Some(0.03)), (10_000, Some(0.03))] {
        let (game, animators) = crowd(&project, count);
        if let Some(span) = span {
            game.with(|w| drawn_as(w, span));
        }
        let mut took: Vec<f32> = (0..180)
            .map(|frame| {
                game.with(|w| {
                    walk(w, frame);
                    let started = std::time::Instant::now();
                    run_animation_phase(w, 1.0 / 60.0);
                    started.elapsed().as_secs_f32() * 1e3
                })
            })
            .skip(120)
            .collect();
        took.sort_by(f32::total_cmp);
        game.with(|w| assert!((speed_of(w, animators[0]) - 120.0).abs() < 1.0));
        println!(
            "{count} characters, {}: {:.2} ms median, {:.2} ms at most",
            span.map_or("each its own".into(), |s| format!("{s} of the view large")),
            took[took.len() / 2],
            took[took.len() - 1]
        );
    }
}
