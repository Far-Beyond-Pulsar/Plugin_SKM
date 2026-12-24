//! A pose search follows its character: the object it is on, and what whoever
//! moves that object says of its way.

use super::phase3_tests::*;
use super::*;
use glam::{DVec3, Vec3 as Vector};
use pulsar_scene_model::Parent;
use pulsar_scene_model::components::{Transform, TransformValue};
use pulsar_scene_model::motion::Course;
use pulsar_scenedb::{Entity, World};
use serde_json::json;
use skeletal_assets::anim_graph::builder::GraphBuilder;
use skeletal_assets::anim_graph::catalogue::ParamType;
use skeletal_assets::anim_graph::{AnimationGraphAsset, GraphParameter, Motion};
use skeletal_assets::animation::{AnimationClip, BoneTrack, Keyframe};
use skeletal_assets::assets::{AnimSeqAsset, SkeletonAsset};
use skeletal_assets::ids::SkeletonId;
use skeletal_assets::math::{Transform as AssetTransform, Vec3 as AssetVec3};
use skeletal_assets::pose_db::{
    ChannelKind, FeatureChannel, Normalization, PoseDbAsset, PoseDbSource, PoseSource,
};
use skeletal_assets::runtime::graph::Value as Parameter;
use skeletal_assets::runtime::graph::compile::compile_graph;

const TICK: f32 = 1.0 / 60.0;

/// A clip whose root goes through `places` (seconds, x, z).
fn moving(name: &str, places: &[[f32; 3]]) -> AnimSeqAsset {
    let at = |&[time, x, z]: &[f32; 3]| {
        Keyframe::linear(
            time,
            AssetTransform {
                translation: AssetVec3::new(x, 0.0, z),
                ..AssetTransform::IDENTITY
            },
        )
    };
    AnimSeqAsset::new(
        None,
        AnimationClip {
            name: name.into(),
            duration: places.last().unwrap()[0],
            fps: 30.0,
            tracks: vec![BoneTrack {
                bone_id: "b0".into(),
                keyframes: places.iter().map(at).collect(),
            }],
        },
    )
}

/// A graph that is one pose search among `clips`, by the path ahead.
fn searching(clips: Vec<AnimSeqAsset>, interval: f32, debug: bool) -> (Rig, Arc<CompiledGraph>) {
    let mut rig = rig();
    let skeleton = SkeletonId::parse(rig.skeleton.id.as_str()).unwrap();
    let mut db = PoseDbAsset::new("db", Some(skeleton.to_ref()));
    db.sampling.interval = 1.0 / 30.0;
    for mut clip in clips {
        clip.skeleton = Some(skeleton.clone());
        clip.features.root_motion.enabled = true;
        let id = clip.id.as_str().to_string();
        db.sources.push(PoseDbSource {
            id: clip.clip.name.clone(),
            source: PoseSource::Sequence {
                sequence: AssetRef::parse(&id).unwrap(),
            },
            enabled: true,
            mirrored: false,
            looping: false,
            exclusions: vec![],
            cost_bias: 0.0,
        });
        rig.source.sequences.insert(id, Arc::new(clip));
    }
    db.channels.push(FeatureChannel {
        id: "path".into(),
        name: "path".into(),
        weight: 1.0,
        normalization: Normalization::Standardize,
        kind: ChannelKind::Trajectory {
            offsets: vec![-0.3, 0.3, 0.6],
            position: true,
            facing: false,
            velocity: true,
        },
    });
    let db_id = db.id.as_str().to_string();
    rig.source.pose_dbs.insert(db_id.clone(), Arc::new(db));
    let mut asset = AnimationGraphAsset::default();
    asset.skeleton = Some(skeleton.to_ref());
    let mut b = GraphBuilder::new("main", &[]);
    b.node("out", "anim.output_pose", &[]);
    let search = [
        ("database", json!(db_id)),
        ("search_interval", json!(interval)),
        ("continuing_bias", json!(0.0)),
        ("blend_time", json!(0.0)),
        ("query_debug", json!(debug)),
    ];
    b.node("ps", "anim.pose_search", &search);
    b.wire("ps", "out", "pose");
    asset.main = b.into_graph();
    let out = compile_graph(&asset, &rig.source);
    let graph = out.graph;
    let graph = graph.unwrap_or_else(|| panic!("{:#?}", out.diagnostics));
    (rig, graph)
}

fn object(world: &mut World, position: DVec3, yaw: f32) -> Entity {
    let object = world.spawn();
    let at = TransformValue {
        position: position.to_array(),
        rotation: [0.0, yaw, 0.0],
        scale: [1.0; 3],
    };
    world.insert(object, Transform::new(at));
    object
}

/// The clip the last search chose, and from when in it.
fn chosen(world: &World, instance: Entity) -> Option<(usize, f32)> {
    let player = world.get::<AnimationComponent>(instance)?;
    let report = &player.anim.instance.as_ref()?.report;
    let result = report.searches.last()?.result.as_ref()?;
    Some((result.clip as usize, result.clip_time))
}

const AHEAD: usize = 0;
const CORNER: usize = 1;
const STOP: usize = 2;

#[test]
fn a_search_finds_the_motion_that_goes_where_the_mover_goes() {
    let clips = vec![
        moving("ahead", &[[0.0, 0.0, 0.0], [4.0, 0.0, 8.0]]),
        moving(
            "corner",
            &[[0.0, 0.0, 0.0], [2.0, 0.0, 4.0], [4.0, 4.0, 4.0]],
        ),
        moving("stop", &[[0.0, 0.0, 0.0], [2.0, 0.0, 4.0], [4.0, 0.0, 4.0]]),
    ];
    let (rig, graph) = searching(clips, 0.0, true);
    let mut world = World::new();
    // The mover looks and walks along -z; its mesh is on a child that is
    // turned to look the same way, as clips move along +z.
    let mover = object(&mut world, DVec3::new(50.0, 1.0, 0.0), 0.0);
    let mesh = object(&mut world, DVec3::NEG_Y, 180.0);
    world.insert(mesh, Parent(mover));
    let player = component(&rig, &graph);
    let instance = pulsar_world_registry::attach_value(&mut world, mesh, player).unwrap();

    let mut z = 0.0;
    let mut walk = |world: &mut World, seconds: f32, speed: f64, way: Option<&[DVec3]>| {
        for _ in 0..(seconds / TICK).round() as usize {
            z -= speed * f64::from(TICK);
            let mut at = world.get_mut::<Transform>(mover).unwrap();
            at.get_mut().position[2] = z;
            drop(at);
            if let (Some(way), Some(mut course)) = (way, world.get_mut::<Course>(mover)) {
                assert!(course.say(way.iter().copied(), 2.0, 30.0, None));
            }
            run_animation_phase(world, TICK);
        }
        chosen(world, instance).unwrap()
    };
    // It stands: as after the stop.
    let (clip, at) = walk(&mut world, 0.5, 0.0, None);
    assert!(clip == STOP && at > 2.0, "{clip} at {at}");
    assert!(world.get::<Course>(mover).is_some(), "it asks its mover");
    // Nobody says anything: it goes on as it does.
    assert_eq!(walk(&mut world, 1.0, 2.0, None).0, AHEAD);
    let far = DVec3::new(50.0, 1.0, -100.0);
    assert_eq!(walk(&mut world, 0.5, 2.0, Some(&[far])).0, AHEAD);
    // Three metres walked, and a corner 0.6 m on once it has seen it: 0.3 s
    // before the one in the clip, which turns to the same side.
    let corner = [DVec3::new(50.0, 1.0, -3.8), DVec3::new(40.0, 1.0, -3.8)];
    let (clip, at) = walk(&mut world, 0.1, 2.0, Some(&corner));
    assert!(clip == CORNER && (1.5..1.9).contains(&at), "{clip} at {at}");
    let end = [DVec3::new(50.0, 1.0, -3.8)];
    let (clip, at) = walk(&mut world, 0.05, 2.0, Some(&end));
    assert!(clip == STOP && (1.5..2.0).contains(&at), "{clip} at {at}");
    // What was said once is not believed for ever.
    assert_eq!(walk(&mut world, 0.1, 2.0, None).0, AHEAD);
}

#[test]
fn a_parameter_follows_how_its_character_moves_until_it_is_set() {
    let rig = rig();
    let mut asset = AnimationGraphAsset::default();
    let skeleton = SkeletonId::parse(rig.skeleton.id.as_str()).unwrap();
    asset.skeleton = Some(skeleton.to_ref());
    let follows = |name: &str, motion| GraphParameter {
        follows: Some(motion),
        ..GraphParameter::new(name, ParamType::Float)
    };
    asset.parameters = vec![
        follows("Speed", Motion::Speed),
        follows("Way", Motion::Direction),
    ];
    let mut b = GraphBuilder::new("main", &[]);
    b.node("out", "anim.output_pose", &[]);
    b.node("bind", "anim.reference_pose", &[]);
    b.wire("bind", "out", "pose");
    asset.main = b.into_graph();
    let out = compile_graph(&asset, &rig.source);
    let graph = out
        .graph
        .unwrap_or_else(|| panic!("{:#?}", out.diagnostics));
    let mut world = World::new();
    // It looks along -z and is moved to its right, its mesh turned to look
    // the same way.
    let mover = object(&mut world, DVec3::ZERO, 0.0);
    let mesh = object(&mut world, DVec3::NEG_Y, 180.0);
    world.insert(mesh, Parent(mover));
    let player = component(&rig, &graph);
    let instance = pulsar_world_registry::attach_value(&mut world, mesh, player).unwrap();
    let mut x = 0.0;
    let mut walk = |world: &mut World, speed: f64| {
        for _ in 0..60 {
            x += speed * f64::from(TICK);
            let mut at = world.get_mut::<Transform>(mover).unwrap();
            at.get_mut().position[0] = x;
            drop(at);
            run_animation_phase(world, TICK);
        }
        let player = world.get::<AnimationComponent>(instance).unwrap();
        ["Speed", "Way"].map(
            |name| match player.animation().unwrap().parameter(name).cloned() {
                Some(Parameter::Float(value)) => value,
                other => panic!("{name}: {other:?}"),
            },
        )
    };
    let [speed, way] = walk(&mut world, 1.5);
    assert!((speed - 150.0).abs() < 3.0 && (way - 90.0).abs() < 1.0);
    // It stands as it went.
    let [speed, way] = walk(&mut world, 0.0);
    assert!(speed == 0.0 && (way - 90.0).abs() < 1.0, "{speed}, {way}");
    // Who sets one has it.
    let mut player = world.get_mut::<AnimationComponent>(instance).unwrap();
    player
        .set_animation_parameter("Speed", Parameter::Float(7.0))
        .unwrap();
    drop(player);
    let [speed, way] = walk(&mut world, -1.5);
    assert!(speed == 7.0 && (way + 90.0).abs() < 1.0, "{speed}, {way}");
}

#[test]
fn characters_of_a_world_take_turns_to_search() {
    let clips = vec![moving("ahead", &[[0.0, 0.0, 0.0], [4.0, 0.0, 8.0]])];
    let (rig, graph) = searching(clips, 0.1, true);
    let mut world = World::new();
    for i in 0..60 {
        let owner = object(&mut world, DVec3::X * f64::from(i), 0.0);
        pulsar_world_registry::attach_value(&mut world, owner, component(&rig, &graph)).unwrap();
    }
    run_animation_phase(&mut world, TICK);
    // Ten in each of the six frames between searches.
    for _ in 0..30 {
        run_animation_phase(&mut world, TICK);
        let players = world.query::<&AnimationComponent>();
        let searches = players.map(|(_, player)| {
            let instance = player.anim.instance.as_ref().unwrap();
            instance.report.searches.len()
        });
        let searches: usize = searches.sum();
        assert!((5..=15).contains(&searches), "{searches} in a frame");
    }
}

/// `cargo test --release -p animation_component --lib two_hundred -- --ignored --nocapture`
#[test]
#[ignore = "a measurement, for a release build"]
fn two_hundred_characters_search_ten_minutes_of_motion() {
    const CHARACTERS: usize = 200;
    let mut seed = 88172645463325252u64;
    let mut random = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 40) as f32 / (1u64 << 24) as f32
    };
    let clip = |i: usize| {
        let (mut at, mut yaw) = (Vector::ZERO, 0.0f32);
        let mut places = vec![[0.0; 3]];
        for second in 1..=30 {
            yaw += random() * 3.0 - 1.5;
            at += Vector::new(yaw.sin(), 0.0, yaw.cos()) * random() * 5.0;
            places.push([second as f32, at.x, at.z]);
        }
        moving(&format!("clip {i}"), &places)
    };
    let (rig, graph) = searching((0..20).map(clip).collect(), 0.1, false);
    let mut world = World::new();
    let movers: Vec<_> = (0..CHARACTERS)
        .map(|i| {
            let mover = object(&mut world, DVec3::X * 3.0 * i as f64, 0.0);
            let player = component(&rig, &graph);
            pulsar_world_registry::attach_value(&mut world, mover, player).unwrap();
            mover
        })
        .collect();
    let mut frames = Vec::new();
    for frame in 0..600 {
        for (i, &mover) in movers.iter().enumerate() {
            // Each around a circle of its own.
            let turn = f64::from(frame) * f64::from(TICK) * (0.4 + i as f64 * 0.005);
            let on =
                |turn: f64| DVec3::new(3.0 * i as f64 + turn.cos() * 4.0, 0.0, turn.sin() * 4.0);
            let mut at = world.get_mut::<Transform>(mover).unwrap();
            at.get_mut().position = on(turn).to_array();
            drop(at);
            if let Some(mut course) = world.get_mut::<Course>(mover) {
                course.say(
                    (1..8).map(|n| on(turn + 0.2 * f64::from(n))),
                    2.5,
                    10.0,
                    None,
                );
            }
        }
        let started = std::time::Instant::now();
        run_animation_phase(&mut world, TICK);
        frames.push(started.elapsed().as_secs_f64() * 1e3);
    }
    let searches = movers.len() as f32 * TICK / 0.1;
    let mut frames = frames.split_off(60);
    frames.sort_by(f64::total_cmp);
    println!(
        "{CHARACTERS} characters, about {searches:.0} searches a frame: {:.2} ms at the median, {:.2} ms in one of a hundred, {:.2} ms at most",
        frames[frames.len() / 2],
        frames[frames.len() * 99 / 100],
        frames[frames.len() - 1]
    );
}

/// The recorded example clips and the graph that searches them.
fn recorded() -> (Rig, Arc<CompiledGraph>) {
    macro_rules! example {
        ($path:literal) => {
            include_str!(concat!("../../examples_assets/examples/", $path))
        };
    }
    let mut rig = rig();
    let skeleton = SkeletonAsset::parse(example!("skeleton/humanoid.skeleton")).unwrap();
    let id = skeleton.id.as_str().to_string();
    rig.runtime = Arc::new(RuntimeSkeleton::new(&id, &skeleton.skeleton()).unwrap());
    rig.skeleton = Arc::new(skeleton);
    rig.source.skeletons.insert(id, rig.skeleton.clone());
    for clip in [
        example!("animations/humanoid_recorded_stand.animseq"),
        example!("animations/humanoid_recorded_walk.animseq"),
        example!("animations/humanoid_recorded_sidestep.animseq"),
        example!("animations/humanoid_recorded_backwards.animseq"),
        example!("animations/humanoid_recorded_changes.animseq"),
        example!("animations/humanoid_recorded_walk_fast.animseq"),
        example!("animations/humanoid_recorded_run.animseq"),
        example!("animations/humanoid_recorded_changes_fast.animseq"),
        example!("animations/humanoid_recorded_stops.animseq"),
    ] {
        let clip = AnimSeqAsset::parse(clip).unwrap();
        let id = clip.id.as_str().to_string();
        rig.source.sequences.insert(id, Arc::new(clip));
    }
    let db = PoseDbAsset::parse(example!("pose_search/humanoid_recorded.posedb")).unwrap();
    let id = db.id.as_str().to_string();
    rig.source.pose_dbs.insert(id, Arc::new(db));
    let graph = example!("animation_graphs/humanoid_motion_matching.animgraph");
    let graph = AnimationGraphAsset::parse(graph).unwrap();
    let out = compile_graph(&graph, &rig.source);
    let graph = out.graph;
    (rig, graph.unwrap_or_else(|| panic!("{:#?}", out.diagnostics)))
}

#[test]
fn a_recorded_person_walks_turns_and_stops_as_the_character_does() {
    let (rig, graph) = recorded();
    let bone = |name: &str| {
        let bones = &rig.skeleton.bones;
        bones.iter().position(|bone| bone.id == name).unwrap()
    };
    let feet = [bone("toe_l"), bone("toe_r")];
    let mut world = World::new();
    let mover = object(&mut world, DVec3::ZERO, 0.0);
    let mesh = object(&mut world, DVec3::ZERO, 180.0);
    world.insert(mesh, Parent(mover));
    let instance =
        pulsar_world_registry::attach_value(&mut world, mesh, component(&rig, &graph)).unwrap();

    // Ahead, a wide corner to the left, ahead again and a stop.
    let way = |s: f64| {
        const TURN: f64 = 1.5;
        let round = (s - 6.0).clamp(0.0, TURN * std::f64::consts::FRAC_PI_2) / TURN;
        let after = (s - 6.0 - TURN * std::f64::consts::FRAC_PI_2).max(0.0);
        let at = DVec3::new(
            -TURN * (1.0 - round.cos()) - after,
            0.0,
            -s.min(6.0) - TURN * round.sin(),
        );
        (at, round.to_degrees() as f32)
    };
    const SPEED: f64 = 1.3;
    const LENGTH: f64 = 13.0;
    let mut gone = 0.0f64;
    let mut speed = 0.0f64;
    // Metres a planted foot slid for each second it was down, by part of the way.
    let mut before: [Option<Vector>; 2] = [None; 2];
    let (mut slid, mut down) = (0.0f32, 0.0f32);
    let mut farthest = 0.0f32;
    for _ in 0..(14.0 / TICK) as usize {
        let braking = (2.0 * 2.0 * (LENGTH - gone)).max(0.0).sqrt();
        speed = (speed + 2.0 * f64::from(TICK)).min(SPEED).min(braking);
        gone = (gone + speed * f64::from(TICK)).min(LENGTH);
        let (at, yaw) = way(gone);
        let mut transform = world.get_mut::<Transform>(mover).unwrap();
        transform.get_mut().position = at.to_array();
        transform.get_mut().rotation = [0.0, yaw, 0.0];
        drop(transform);
        if let Some(mut course) = world.get_mut::<Course>(mover) {
            let ahead = (1..=8).map(|n| way((gone + 0.4 * f64::from(n)).min(LENGTH)).0);
            course.say(ahead, SPEED as f32, 2.0, None);
        }
        run_animation_phase(&mut world, TICK);
        let place = pulsar_scene_model::hierarchy_transform::world_matrix_of(&world, mesh);
        let place = place.unwrap().as_mat4();
        let player = world.get::<AnimationComponent>(instance).unwrap();
        let pose = player.animated_pose();
        let bones = |bone: usize| place * glam::Mat4::from_cols_array_2d(&pose[bone]);
        let pelvis = bones(bone("pelvis")).w_axis.truncate();
        farthest = farthest.max((pelvis - at.as_vec3()).with_y(0.0).length());
        for (foot, before) in feet.iter().zip(&mut before) {
            let now = bones(*foot).w_axis.truncate();
            if let Some(before) = before.replace(now)
                && now.y < 0.025
                && before.y < 0.025
            {
                slid += (now - before).with_y(0.0).length();
                down += TICK;
            }
        }
    }
    let sliding = slid / down;
    println!("a planted foot slides {sliding:.3} m/s, the body strays {farthest:.3} m");
    assert!(down > 8.0, "its feet were down for {down} s");
    assert!(sliding < 0.45, "a planted foot slides {sliding} m/s");
    assert!(farthest < 0.35, "the body strays {farthest} m");
    let (clip, _) = chosen(&world, instance).unwrap();
    println!("it ends in clip {clip}");
}
