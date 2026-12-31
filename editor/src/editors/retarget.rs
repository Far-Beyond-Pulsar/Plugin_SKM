//! Retargeter: one character plays the source clip, the other what the game
//! would make of it. One table says which part follows which.

use rust_i18n::t;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use gpui::prelude::FluentBuilder;
use gpui::*;
use plugin_editor_api::PluginError;
use pulsar_reflection::{AnimationSequenceAssetKind, AssetKind, IkRigAssetKind, SkeletonAssetKind};
use skeletal_assets::animation::quaternion_from_euler;
use skeletal_assets::assets::AnimSeqAsset;
use skeletal_assets::retarget::{RootScale, RotationMode, TranslationMode};
use skeletal_assets::runtime::clip::CompiledClip;
use skeletal_assets::runtime::graph::compile::AssetSource;
use skeletal_assets::runtime::pose::Pose;
use skeletal_assets::runtime::retarget::RetargetPlan;
use ui::button::{Button, ButtonVariants};
use ui::menu::PopupMenu;
use ui::timeline::Clock;
use ui::{h_flex, v_flex, ActiveTheme, Icon, IconName, Sizable};

use crate::anim_editors::graph_preview::ProjectAssets;
use crate::anim_editors::refs::{ProjectRefIndex, RefIndex};
use crate::anim_editors::retarget_model::{euler_of, quat_mul, Line, RetargetModel, Side};
use crate::anim_editors::selection::AnimSelection;
use crate::anim_editors::skin_preview::world_of;
use crate::anim_editors::store::FsStore;
use crate::core::{Mat4, Transform, Vec3};
use crate::studio::assets;
use crate::studio::clock::{choices, tool, transport, Choice};
use crate::studio::fields::{self, Item, Num, Ui, NUM};
use crate::studio::reading::with_read;
use crate::studio::rig::{self, RigSlot};
use crate::studio::shell::{edit, entry, open_asset, used_by, Kind, Shell, Studio};
use crate::studio::stage::{rotate_in_world, Actor, Scene, Stage, StageEv, StageSpec, Tool, World};
use crate::studio::surface::hex;

const SPREADS: [(&str, &str, RotationMode); 4] = [
    (
        "SkeletalEditor.Retarget.AlongTheLimb",
        "SkeletalEditor.Retarget.SmoothForLimbsWithOtherBone",
        RotationMode::Interpolated,
    ),
    (
        "SkeletalEditor.Retarget.BoneToBone",
        "SkeletalEditor.Retarget.ExactForTheSameBones",
        RotationMode::OneToOne,
    ),
    (
        "SkeletalEditor.Retarget.BoneToBoneReversed",
        "",
        RotationMode::OneToOneReversed,
    ),
    (
        "SkeletalEditor.Retarget.DoNotCopy",
        "SkeletalEditor.Retarget.KeepsItsRestPose",
        RotationMode::None,
    ),
];
const CARRIES: [(&str, TranslationMode); 3] = [
    ("SkeletalEditor.Retarget.KeepItsOwn", TranslationMode::None),
    (
        "SkeletalEditor.Retarget.ScaledToItsSize",
        TranslationMode::GloballyScaled,
    ),
    ("SkeletalEditor.Retarget.AsItIs", TranslationMode::Absolute),
];
const SIDES: [Side; 2] = [Side::Source, Side::Target];
const TARGET_COLOR: u32 = 0x5b82bd;

struct Playing {
    id: String,
    asset: Arc<AnimSeqAsset>,
    clip: CompiledClip,
}

pub struct RetargetEditor {
    model: RetargetModel,
    shell: Shell<Self>,
    source_rig: RigSlot,
    target_rig: RigSlot,
    stage: Entity<Stage<Self>>,
    files: ProjectAssets,
    /// The IK rigs being read.
    reading_rigs: Option<Task<()>>,
    /// The source clip being read to be played.
    reading_clip: Option<Task<()>>,
    playing: Option<Playing>,
    /// Made from this generation of the document.
    plan: Option<(u64, Option<RetargetPlan>)>,
    worlds: [World; 2],
    tints: [HashMap<String, f32>; 2],
    overlay: bool,
    /// Lining up the rest poses, instead of playing.
    matching: bool,
    /// The character the selected bone belongs to.
    side: Side,
    /// A bone being turned: its transform and its parent's.
    turning: Option<(Transform, Option<Mat4>)>,
    /// How far from the middle each character stands.
    apart: f32,
    posed_at: f32,
    names: [String; 2],
}

studio_panel!(RetargetEditor, "retarget-editor");
edits_asset!(RetargetEditor);

impl RetargetEditor {
    pub fn open(
        path: PathBuf,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Entity<Self>, PluginError> {
        let model = RetargetModel::open(Arc::new(FsStore), &path)
            .map_err(|message| PluginError::Other { message })?;
        Ok(cx.new(|cx| {
            let me = cx.entity();
            let stage = Stage::new(
                &me,
                StageSpec {
                    scene: Self::scene,
                    event: Self::on_stage,
                    tools: |_, _| Vec::new(),
                },
                cx,
            );
            let mut shell = Shell::new(&path, cx);
            shell.window = Some(window.window_handle());
            plugin_editor_api::track_asset(cx);
            shell.clock = Clock::playing();
            shell.live(&stage);
            let files = ProjectAssets::new(&shell.root);
            let mut this = Self {
                model,
                shell,
                source_rig: RigSlot::default(),
                target_rig: RigSlot::default(),
                stage,
                files,
                reading_rigs: None,
                reading_clip: None,
                playing: None,
                plan: None,
                worlds: Default::default(),
                tints: Default::default(),
                overlay: false,
                matching: false,
                side: Side::Target,
                turning: None,
                apart: 0.6,
                posed_at: 0.0,
                names: Default::default(),
            };
            this.follow(cx);
            this
        }))
    }

    /// Read the characters the document names.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let wanted: Vec<_> = SIDES
            .into_iter()
            .filter_map(|side| self.model.rig_id(side))
            .map(|id| (pulsar_reflection::IkRigAssetKind::KIND, id))
            .collect();
        self.reading_rigs = with_read(
            |e| Some(&e.files),
            self,
            wanted,
            cx,
            |e, cx| e.follow_read(cx),
        );
        if self.reading_rigs.is_some() {
            self.source_rig.await_document();
            self.target_rig.await_document();
        }
    }

    fn follow_read(&mut self, cx: &mut Context<Self>) {
        for side in SIDES {
            let rig = self
                .model
                .rig_id(side)
                .and_then(|id| self.files.ik_rig(&id));
            self.model.character_mut(side).rig = rig;
        }
        let [source, target] = SIDES.map(|side| self.model.skeleton_id(side));
        let index = ProjectRefIndex::new(&self.shell.root);
        let skeletons = index.candidates(SkeletonAssetKind::KIND);
        self.names = SIDES.map(|side| {
            let id = [&source, &target][side as usize].as_ref();
            let known = id.and_then(|id| skeletons.iter().find(|s| s.id == *id));
            known.map_or_else(|| side.title(), |s| s.name.clone())
        });
        rig::follow(
            self,
            |e| &mut e.source_rig,
            source,
            None,
            |e, cx| {
                let first = assets::sequences(e);
                let walk = first.iter().find(|c| c.1.to_lowercase().contains("walk"));
                let id = walk.or(first.first()).map(|c| c.0.clone());
                e.arrived(cx);
                e.play(id.as_deref(), cx);
            },
            cx,
        );
        rig::follow(
            self,
            |e| &mut e.target_rig,
            target,
            None,
            |e, cx| e.arrived(cx),
            cx,
        );
        // The IK rigs may have changed with both skeletons the same.
        self.plan = None;
        self.shell.recheck();
        self.pose();
    }

    fn slot(&self, side: Side) -> &RigSlot {
        match side {
            Side::Source => &self.source_rig,
            Side::Target => &self.target_rig,
        }
    }

    fn arrived(&mut self, cx: &mut Context<Self>) {
        let mut tall = 0.0f32;
        for side in SIDES {
            let rig = self.slot(side).rig.clone();
            if let Some(rig) = &rig {
                let world = rig::bind_world(&rig.skeleton);
                let at = world.values().map(|m| m.transform_point(Vec3::ZERO));
                tall = at.fold(tall, |t, p| t.max(p.y).max(p.x.abs()));
            }
            self.model.character_mut(side).skeleton = rig.map(|r| r.skeleton.clone());
        }
        self.apart = if tall > 0.0 { tall * 0.38 } else { 0.6 };
        self.plan = None;
        self.shell.recheck();
        self.pose();
        if self.source_rig.fresh || self.target_rig.fresh {
            self.stage.update(cx, |s, _| s.refit());
        }
    }

    /// Play `id` on the source character once it is read.
    fn play(&mut self, id: Option<&str>, cx: &mut Context<Self>) {
        let id = id.map(str::to_string);
        let wanted = id
            .iter()
            .map(|id| {
                (
                    pulsar_reflection::AnimationSequenceAssetKind::KIND,
                    id.clone(),
                )
            })
            .collect();
        self.reading_clip = with_read(
            |e| Some(&e.files),
            self,
            wanted,
            cx,
            move |e, _| e.play_read(id.as_deref()),
        );
    }

    fn play_read(&mut self, id: Option<&str>) {
        let rig = self.source_rig.rig.clone();
        self.playing = rig.zip(id).and_then(|(rig, id)| {
            let asset = self.files.sequence(id)?;
            Some(Playing {
                id: id.to_string(),
                clip: CompiledClip::compile(&asset, &rig.runtime),
                asset,
            })
        });
        self.shell.clock.t = 0.0;
        self.pose();
    }

    fn pose(&mut self) {
        self.posed_at = self.shell.clock.t;
        let (source, target) = (self.source_rig.rig.clone(), self.target_rig.rig.clone());
        let made = crate::studio::model::EditorModel::generation(&self.model);
        if self.plan.as_ref().map(|p| p.0) != Some(made) {
            let rigs = source.as_ref().zip(target.as_ref());
            let plan = rigs.and_then(|(a, b)| self.model.plan(&a.runtime, &b.runtime));
            self.plan = Some((made, plan));
        }
        let plan = self.plan.as_ref().and_then(|p| p.1.as_ref());
        let poses: [Option<Pose>; 2] = match (plan, &source) {
            (Some(plan), _) if self.matching => {
                let (a, b) = plan.rest_poses();
                [Some(a), Some(b)]
            }
            (plan, Some(rig)) => {
                let a = match &self.playing {
                    Some(p) => {
                        let mut pose = p.clip.sample(&rig.runtime, self.posed_at);
                        p.clip
                            .remove_root_motion(&rig.runtime, &mut pose.bones, self.posed_at);
                        pose
                    }
                    None => rig.runtime.bind_pose(),
                };
                let b = plan.map(|plan| plan.retarget(&a));
                [Some(a), b]
            }
            _ => [None, None],
        };
        for (i, rig) in [source, target].into_iter().enumerate() {
            self.worlds[i] = match (rig, &poses[i]) {
                (Some(rig), Some(pose)) => world_of(&rig, pose),
                (Some(rig), None) => rig::bind_world(&rig.skeleton),
                _ => World::new(),
            };
        }
        let line = self.picked();
        let part = |side| match (&line, side) {
            (Some(l), Side::Source) => l.from.clone(),
            (Some(l), Side::Target) => Some(l.to.clone()),
            _ => None,
        };
        self.tints = SIDES.map(|side| {
            let bones = part(side).map(|p| self.model.bones(side, &p));
            bones
                .unwrap_or_default()
                .into_iter()
                .map(|b| (b, 0.85))
                .collect()
        });
    }

    fn picked(&self) -> Option<Line> {
        match &self.model.selection {
            AnimSelection::RetargetChain { name } => self.model.line(name),
            _ => None,
        }
    }

    fn bone(&self) -> Option<&str> {
        match &self.model.selection {
            AnimSelection::Bone { id } => Some(id),
            _ => None,
        }
    }

    fn place(&self, side: Side) -> Vec3 {
        let x = match (self.overlay, side) {
            (true, _) => 0.0,
            (_, Side::Source) => -self.apart,
            _ => self.apart,
        };
        Vec3::new(x, 0.0, 0.0)
    }

    fn scene(&self) -> Scene<'_> {
        let mut scene = Scene::default();
        let named = SIDES.map(|side| self.model.skeleton_id(side).is_some());
        if named != [true, true] {
            scene.message =
                Some(t!("SkeletalEditor.Retarget.PickTheTwoCharactersInProperties").to_string());
            return scene;
        }
        for (i, side) in SIDES.into_iter().enumerate() {
            let Some(rig) = &self.slot(side).rig else {
                scene.message = self.slot(side).message();
                continue;
            };
            let mut actor = Actor::new(&rig.skeleton, &self.worlds[i]);
            actor.mesh = rig.mesh.as_ref();
            actor.at = self.place(side);
            actor.tint = Some((&self.tints[i], hex(0xf97316)));
            actor.pickable = self.matching;
            actor.bones = self.matching;
            actor.selected = self.bone().filter(|_| self.matching && self.side == side);
            if side == Side::Target {
                actor.color = Some(hex(TARGET_COLOR));
            } else if self.overlay {
                actor.color = Some([0.7, 0.7, 0.7, 0.35]);
            }
            scene.actors.push(actor);
        }
        if let Some(bone) = self.bone().filter(|_| self.matching) {
            if let Some(m) = self.worlds[self.side as usize].get(bone) {
                let at = m.transform_point(self.place(self.side));
                let at = at
                    .add(self.place(self.side))
                    .sub(m.transform_vector(self.place(self.side)));
                scene.gizmo = Some((at, Tool::Rotate));
            }
        }
        scene
    }

    fn on_stage(&mut self, ev: StageEv, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            StageEv::Pick(Some((actor, bone)), _) => {
                self.side = SIDES[actor.min(1)];
                self.model.selection = AnimSelection::Bone { id: bone };
            }
            StageEv::Pick(None, _) => self.model.selection = AnimSelection::None,
            StageEv::Begin => {
                let bone = self.bone().map(str::to_string);
                let rig = self.slot(self.side).rig.clone();
                self.turning = bone.zip(rig).and_then(|(bone, rig)| {
                    let b = rig.skeleton.bone(&bone)?;
                    let world = &self.worlds[self.side as usize];
                    let parent = b.parent.as_ref().and_then(|p| world.get(p)).copied();
                    let bind = quaternion_from_euler(b.bind_transform.rotation).to_array();
                    let turned = quat_mul(bind, self.model.turn(self.side, &bone));
                    let mut now = b.bind_transform.clone();
                    now.rotation = Transform::from_trs([0.0; 3], turned, [1.0; 3]).rotation;
                    Some((now, parent))
                });
            }
            StageEv::Rotate(axis, degrees) => {
                let Some(((from, parent), bone)) =
                    self.turning.clone().zip(self.bone().map(str::to_string))
                else {
                    return;
                };
                let to = rotate_in_world(parent.as_ref(), &from, axis, degrees);
                self.turn_to(&bone, to.rotation, window, cx);
            }
            StageEv::End => {
                self.turning = None;
                crate::studio::model::EditorModel::end_gesture(&mut self.model);
            }
            _ => return,
        }
        self.pose();
        cx.notify();
    }

    /// Stand a bone at this rotation from its parent.
    fn turn_to(&mut self, bone: &str, rotation: Vec3, window: &mut Window, cx: &mut Context<Self>) {
        let rig = self.slot(self.side).rig.clone();
        let Some(bind) = rig.as_ref().and_then(|r| r.skeleton.bone(bone)) else {
            return;
        };
        let [x, y, z, w] = quaternion_from_euler(bind.bind_transform.rotation).to_array();
        let q = quat_mul([-x, -y, -z, w], quaternion_from_euler(rotation).to_array());
        let side = self.side;
        edit(self, window, cx, |m| {
            m.set_turn(side, bone, q);
            Ok(())
        });
    }

    fn match_names(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut found = 0;
        edit(self, window, cx, |m| {
            found = m.match_by_name();
            Ok(())
        });
        self.shell.status = Some(match found {
            0 => t!("SkeletalEditor.Retarget.NothingElseHasAMatchingName").to_string(),
            1 => t!("SkeletalEditor.Retarget.MatchedOneMore").to_string(),
            n => t!("SkeletalEditor.Retarget.MatchedN", n = n).to_string(),
        });
    }

    fn character_name(&self, side: Side) -> &str {
        &self.names[side as usize]
    }

    /// Write the clip being played as a new sequence of the target.
    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let made = (|| {
            let playing = self
                .playing
                .as_ref()
                .ok_or(t!("SkeletalEditor.Retarget.PickAClipFirst").to_string())?;
            let plan = self.plan.as_ref().and_then(|p| p.1.as_ref());
            let plan =
                plan.ok_or(t!("SkeletalEditor.Retarget.BothCharactersAreNeededFirst").to_string())?;
            let id = self
                .model
                .skeleton_id(Side::Target)
                .ok_or(t!("SkeletalEditor.Retarget.PickATargetFirst").to_string())?;
            let skeleton = self
                .files
                .skeleton(&id)
                .ok_or(t!("SkeletalEditor.Retarget.TheTargetCouldNotBeRead").to_string())?;
            let index = ProjectRefIndex::new(&self.shell.root);
            let from = index
                .locate_path(AnimationSequenceAssetKind::KIND, &playing.id)
                .ok_or(t!("SkeletalEditor.Retarget.TheClipSFileIsGone").to_string())?;
            let who = self.character_name(Side::Target);
            let what = &playing.asset.clip.name;
            let asset = plan.bake(
                &playing.asset,
                skeleton.id.clone(),
                &format!("{who} {what}"),
            );
            let stem = format!("{who}_{what}")
                .to_lowercase()
                .replace([' ', '/', '\\', ':'], "_");
            let path = (1..)
                .map(|i| {
                    if i == 1 {
                        stem.clone()
                    } else {
                        format!("{stem}_{i}")
                    }
                })
                .map(|name| from.with_file_name(format!("{name}.animseq")))
                .find(|p| !engine_fs::virtual_fs::exists(p).unwrap_or(false))
                .ok_or(t!("SkeletalEditor.Retarget.NoFreeFileName").to_string())?;
            skeletal_assets::assets::save_animseq_asset(&path, &asset)
                .map_err(|e| e.to_string())?;
            crate::core::asset_index::record_asset(&self.shell.root, &path);
            Ok::<PathBuf, String>(path)
        })();
        match made {
            Ok(path) => {
                let file = path.file_name().map(|n| n.to_string_lossy().to_string());
                self.shell.status = Some(
                    t!(
                        "SkeletalEditor.Retarget.CreatedFile",
                        file = file.unwrap_or_default()
                    )
                    .to_string(),
                );
                open_asset(path, window, cx);
            }
            Err(why) => self.shell.status = Some(why),
        }
        cx.notify();
    }

    // ---- the table --------------------------------------------------------

    fn follows(&self, line: &Line, key: &str, ui: &Ui<Self>, cx: &mut Context<Self>) -> AnyElement {
        let parts = self.model.parts(Side::Source);
        let label = match &line.from {
            None => t!("SkeletalEditor.Retarget.Nothing").to_string(),
            Some(from) => match parts.iter().find(|p| p.0 == *from) {
                Some(part) => part.1.clone(),
                None => format!("{from} (missing)"),
            },
        };
        let (to, now) = (line.to.clone(), line.from.clone());
        ui.choice(
            key,
            label,
            move |e: &mut Self, _| {
                let near = e.model.suggestions(&to);
                let item = |label: String, from: Option<String>, detail: String| {
                    let (to, on) = (to.clone(), now == from);
                    Item::new(label, move |e: &mut Self, w, cx| {
                        edit(e, w, cx, |m| {
                            m.edit_line(&to, "SkeletalEditor.Retarget.Follow", |l| {
                                l.from = from.clone()
                            })
                        });
                    })
                    .detail(detail)
                    .checked(on)
                };
                let mut parts = e.model.parts(Side::Source);
                // Likely ones first, the rest in their own order.
                parts.sort_by_key(|p| near.iter().position(|n| *n == p.0).unwrap_or(usize::MAX));
                let mut items = vec![item(
                    t!("SkeletalEditor.Retarget.Nothing").to_string(),
                    None,
                    String::new(),
                )];
                items.extend(parts.into_iter().map(|(id, label)| {
                    let detail = if near.contains(&id) {
                        t!("SkeletalEditor.Retarget.SimilarName").to_string()
                    } else {
                        String::new()
                    };
                    item(label, Some(id), detail)
                }));
                items
            },
            cx,
        )
    }

    fn table(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let lines = self.model.lines();
        let by_limb = self.model.by_limb();
        let plants = !self.model.is_profile();
        let head = |text: String| {
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(text)
        };
        let titles = h_flex()
            .w_full()
            .h(px(26.0))
            .flex_shrink_0()
            .px_3()
            .gap_3()
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .child(
                head(if by_limb {
                    t!("SkeletalEditor.Retarget.TargetLimb").to_string()
                } else {
                    t!("SkeletalEditor.Retarget.TargetBone").to_string()
                })
                .w(px(190.0)),
            )
            .child(head(t!("SkeletalEditor.Retarget.Follows").to_string()).flex_1())
            .when(by_limb, |r| {
                r.child(head(t!("SkeletalEditor.Retarget.Amount").to_string()).w(px(190.0)))
            })
            .when(plants, |r| {
                r.child(head(t!("SkeletalEditor.Retarget.Plant").to_string()).w(px(60.0)))
            })
            .child(head(String::new()).w(px(150.0)));
        if lines.is_empty() {
            let text = match by_limb {
                true => t!("SkeletalEditor.Retarget.TheTargetSIKRigHas").to_string(),
                false => t!("SkeletalEditor.Retarget.PickATargetCharacterInProperties").to_string(),
            };
            return v_flex()
                .size_full()
                .child(titles)
                .child(head(text).p_3())
                .into_any_element();
        }
        let sources: HashSet<String> = self
            .model
            .parts(Side::Source)
            .into_iter()
            .map(|p| p.0)
            .collect();
        let targets: HashMap<String, String> = self.model.parts(Side::Target).into_iter().collect();
        let picked = self.picked().map(|l| l.to);
        let rows = uniform_list(
            "retarget-lines",
            lines.len(),
            cx.processor(move |e: &mut Self, range: std::ops::Range<usize>, _, cx| {
                let ui = Ui::new(e, cx);
                let theme = cx.theme().clone();
                range
                    .filter_map(|i| Some((i, lines.get(i)?)))
                    .map(|(i, line)| {
                        let on = picked.as_ref() == Some(&line.to);
                        let (name, known) = match targets.get(&line.to) {
                            Some(name) => (name.clone(), true),
                            None => (line.to.clone(), false),
                        };
                        let state = match &line.from {
                            _ if !known => t!("SkeletalEditor.Retarget.NotOnTheTarget").to_string(),
                            None => t!("SkeletalEditor.Retarget.KeepsItsRestPose").to_string(),
                            Some(from) if !sources.contains(from) => {
                                t!("SkeletalEditor.Retarget.NotOnTheSource").to_string()
                            }
                            _ => String::new(),
                        };
                        let pick = line.to.clone();
                        h_flex()
                            .id(("line", i))
                            .w_full()
                            .h(px(32.0))
                            .px_3()
                            .gap_3()
                            .items_center()
                            .text_xs()
                            .border_b_1()
                            .border_color(theme.border.opacity(0.5))
                            .bg(if on {
                                theme.list_active
                            } else {
                                theme.transparent
                            })
                            .hover(|s| s.bg(theme.secondary))
                            .on_click(cx.listener(move |e, _, _, cx| {
                                e.model.selection =
                                    AnimSelection::RetargetChain { name: pick.clone() };
                                e.pose();
                                cx.notify();
                            }))
                            .child(div().w(px(190.0)).truncate().child(name))
                            .child(h_flex().flex_1().min_w_0().child(e.follows(
                                line,
                                &format!("line-{i}-from"),
                                &ui,
                                cx,
                            )))
                            .when_some(line.amount, |r, amount| {
                                let to = line.to.clone();
                                let slider = ui.slider(
                                    &format!("line-{i}-amount"),
                                    amount,
                                    Num::range(0.0, 1.0).step(0.005),
                                    move |e, v, w, cx| {
                                        edit(e, w, cx, |m| {
                                            m.edit_line(
                                                &to,
                                                "SkeletalEditor.Retarget.Amount",
                                                |l| l.amount = Some(v),
                                            )
                                        });
                                    },
                                    cx,
                                );
                                r.child(h_flex().w(px(190.0)).child(slider))
                            })
                            .when_some(line.plant.as_ref(), |r, plant| {
                                let to = line.to.clone();
                                r.child(div().w(px(60.0)).child(ui.switch(
                                    &format!("line-{i}-plant"),
                                    plant.enabled,
                                    move |e, on, w, cx| {
                                        edit(e, w, cx, |m| {
                                            m.edit_line(&to, "SkeletalEditor.Retarget.Plant", |l| {
                                                if let Some(p) = &mut l.plant {
                                                    p.enabled = on;
                                                }
                                            })
                                        });
                                    },
                                )))
                            })
                            .child(
                                h_flex()
                                    .w(px(150.0))
                                    .gap_1()
                                    .items_center()
                                    .text_color(if state.is_empty() {
                                        theme.green
                                    } else {
                                        theme.yellow
                                    })
                                    .child(
                                        Icon::new(if state.is_empty() {
                                            IconName::Check
                                        } else {
                                            IconName::TriangleAlert
                                        })
                                        .size(px(14.0)),
                                    )
                                    .child(state),
                            )
                            .into_any_element()
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .size_full();
        v_flex()
            .size_full()
            .child(titles)
            .child(div().flex_1().min_h_0().child(rows))
            .into_any_element()
    }

    // ---- properties -------------------------------------------------------

    fn line_properties(
        &self,
        line: &Line,
        ui: &Ui<Self>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let parts = self.model.parts(Side::Target);
        let title = parts
            .into_iter()
            .find(|p| p.0 == line.to)
            .map_or(line.to.clone(), |p| p.1);
        let kind = if self.model.by_limb() {
            t!("SkeletalEditor.Retarget.LimbMapping").to_string()
        } else {
            t!("SkeletalEditor.Retarget.BoneMapping").to_string()
        };
        let unit = Num::range(0.0, 1.0).step(0.005);
        let mut turn = vec![ui.row(
            &t!("SkeletalEditor.Retarget.Follows"),
            vec![self.follows(line, "map-from", ui, cx)],
            cx,
        )];
        let (to, now) = (line.to.clone(), line.spread);
        let label = SPREADS
            .iter()
            .find(|s| s.2 == now)
            .map_or_else(String::new, |s| t!(s.0).to_string());
        let spread = ui.choice(
            "map-spread",
            label,
            move |_, _| {
                SPREADS
                    .iter()
                    .map(|&(label, detail, mode)| {
                        let to = to.clone();
                        Item::new(t!(label).to_string(), move |e: &mut Self, w, cx| {
                            edit(e, w, cx, |m| {
                                m.edit_line(&to, "SkeletalEditor.Retarget.Rotation", |l| {
                                    l.spread = mode
                                })
                            });
                        })
                        .detail(if detail.is_empty() {
                            String::new()
                        } else {
                            t!(detail).to_string()
                        })
                        .checked(mode == now)
                    })
                    .collect()
            },
            cx,
        );
        turn.push(ui.row(&t!("SkeletalEditor.Retarget.Spread"), vec![spread], cx));
        if let Some(amount) = line.amount {
            let to = line.to.clone();
            let amount = ui.slider(
                "map-amount",
                amount,
                unit,
                move |e, v, w, cx| {
                    edit(e, w, cx, |m| {
                        m.edit_line(&to, "SkeletalEditor.Retarget.Amount", |l| {
                            l.amount = Some(v)
                        })
                    });
                },
                cx,
            );
            turn.push(ui.row(&t!("SkeletalEditor.Retarget.Amount"), vec![amount], cx));
        }
        let (to, now) = (line.to.clone(), line.carry);
        let label = CARRIES
            .iter()
            .find(|s| s.1 == now)
            .map_or_else(String::new, |s| t!(s.0).to_string());
        let carry = ui.choice(
            "map-carry",
            label,
            move |_, _| {
                CARRIES
                    .iter()
                    .map(|&(label, mode)| {
                        let to = to.clone();
                        Item::new(t!(label).to_string(), move |e: &mut Self, w, cx| {
                            edit(e, w, cx, |m| {
                                m.edit_line(&to, "SkeletalEditor.Retarget.Position", |l| {
                                    l.carry = mode
                                })
                            });
                        })
                        .checked(mode == now)
                    })
                    .collect()
            },
            cx,
        );
        let mut place = vec![ui.row(&t!("SkeletalEditor.Retarget.BoneLengths"), vec![carry], cx)];
        if let Some(amount) = line.carry_amount.filter(|_| now != TranslationMode::None) {
            let to = line.to.clone();
            let amount = ui.slider(
                "map-carry-amount",
                amount,
                unit,
                move |e, v, w, cx| {
                    edit(e, w, cx, |m| {
                        m.edit_line(&to, "SkeletalEditor.Retarget.PositionAmount", |l| {
                            l.carry_amount = Some(v)
                        })
                    });
                },
                cx,
            );
            place.push(ui.row(&t!("SkeletalEditor.Retarget.Amount"), vec![amount], cx));
        }
        let mut out = vec![
            ui.heading(IconName::DataTransferBoth, title, kind, Vec::new(), cx),
            ui.section(
                t!("SkeletalEditor.Retarget.CopyRotation").to_string(),
                None,
                turn,
                cx,
            ),
            ui.section(
                t!("SkeletalEditor.Retarget.CopyPosition").to_string(),
                None,
                place,
                cx,
            ),
        ];
        if let Some(plant) = &line.plant {
            type Field = fn(&mut skeletal_assets::ik_retarget::IkSettings) -> &mut f32;
            let to = line.to.clone();
            let on = ui.switch("map-plant", plant.enabled, move |e, on, w, cx| {
                edit(e, w, cx, |m| {
                    m.edit_line(&to, "SkeletalEditor.Retarget.Plant", |l| {
                        if let Some(p) = &mut l.plant {
                            p.enabled = on;
                        }
                    })
                });
            });
            let mut rows = vec![ui.row(&t!("SkeletalEditor.Retarget.UseIK"), vec![on], cx)];
            if plant.enabled {
                let fields: [(&str, &str, Num, Field); 3] = [
                    ("SkeletalEditor.Retarget.Strength", "blend", unit, |p| {
                        &mut p.blend_to_source
                    }),
                    (
                        "SkeletalEditor.Retarget.Height",
                        "height",
                        Num::range(0.3, 1.5).step(0.005).unit("\u{d7}"),
                        |p| &mut p.scale_vertical,
                    ),
                    (
                        "SkeletalEditor.Retarget.Reach",
                        "reach",
                        Num::range(0.3, 1.5).step(0.005).unit("\u{d7}"),
                        |p| &mut p.extension,
                    ),
                ];
                for (label, key, num, field) in fields {
                    let to = line.to.clone();
                    let value = *field(&mut plant.clone());
                    let slider = ui.slider(
                        &format!("map-plant-{key}"),
                        value,
                        num,
                        move |e, v, w, cx| {
                            edit(e, w, cx, |m| {
                                m.edit_line(&to, label, |l| {
                                    if let Some(p) = &mut l.plant {
                                        *field(p) = v;
                                    }
                                })
                            });
                        },
                        cx,
                    );
                    rows.push(ui.row(&t!(label), vec![slider], cx));
                }
                let offset = [0, 1, 2].map(|i| {
                    let to = line.to.clone();
                    ui.number(
                        &format!("map-plant-offset-{i}"),
                        plant.static_offset[i],
                        NUM.axis(i).step(0.005),
                        move |e, v, w, cx| {
                            edit(e, w, cx, |m| {
                                m.edit_line(&to, "SkeletalEditor.Retarget.PlantOffset", |l| {
                                    if let Some(p) = &mut l.plant {
                                        p.static_offset[i] = v;
                                    }
                                })
                            });
                        },
                        cx,
                    )
                });
                rows.push(ui.row(&t!("SkeletalEditor.Retarget.Offset"), offset.into(), cx));
            }
            out.push(ui.section(
                t!("SkeletalEditor.Retarget.PlantWhereTheSourceDoes").to_string(),
                None,
                rows,
                cx,
            ));
        }
        out
    }

    fn bone_properties(
        &self,
        bone: &str,
        ui: &Ui<Self>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let side = self.side;
        let rig = self.slot(side).rig.as_ref();
        let name = rig
            .and_then(|r| r.skeleton.bone(bone))
            .map_or(bone.to_string(), |b| b.name.clone());
        let turn = euler_of(self.model.turn(side, bone));
        let fields = [0, 1, 2].map(|i| {
            let bone = bone.to_string();
            let degrees = NUM.axis(i).step(0.25).unit("\u{b0}");
            ui.number(
                &format!("turn-{side:?}-{i}"),
                turn[i],
                degrees,
                move |e, v, w, cx| {
                    let mut turn = turn;
                    turn[i] = v;
                    let q = quaternion_from_euler(Vec3::new(turn[0], turn[1], turn[2])).to_array();
                    edit(e, w, cx, |m| {
                        m.set_turn(side, &bone, q);
                        Ok(())
                    });
                },
                cx,
            )
        });
        let id = bone.to_string();
        let one = Button::new("turn-reset")
            .label(t!("SkeletalEditor.Retarget.ResetBone").to_string())
            .outline()
            .small()
            .on_click(cx.listener(move |e, _, w, cx| {
                edit(e, w, cx, |m| {
                    m.set_turn(side, &id, [0.0, 0.0, 0.0, 1.0]);
                    Ok(())
                });
            }))
            .into_any_element();
        let mut buttons = vec![one];
        if self.model.has_turns(side) {
            buttons.push(
                Button::new("turns-reset")
                    .label(t!("SkeletalEditor.Retarget.ResetAll").to_string())
                    .ghost()
                    .small()
                    .on_click(cx.listener(move |e, _, w, cx| {
                        edit(e, w, cx, |m| {
                            m.clear_turns(side);
                            Ok(())
                        });
                    }))
                    .into_any_element(),
            );
        }
        let kind = t!("SkeletalEditor.Retarget.SideRestPose", side = side.title()).to_string();
        vec![
            ui.heading(IconName::SelectPoint3d, name, kind, Vec::new(), cx),
            ui.section(
                t!("SkeletalEditor.Retarget.TurnedFromItsReference").to_string(),
                None,
                vec![
                    ui.row(&t!("SkeletalEditor.Retarget.Rotation"), fields.into(), cx),
                    ui.row("", buttons, cx),
                    ui.note(
                        t!("SkeletalEditor.Retarget.TurnBonesUntilBothCharactersStand").to_string(),
                        cx,
                    ),
                ],
                cx,
            ),
        ]
    }

    fn character_rows(
        &mut self,
        side: Side,
        ui: &Ui<Self>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut rows = Vec::new();
        let key = format!("{side:?}");
        let profile = self.model.is_profile();
        if profile {
            let id = self.model.skeleton_id(side);
            let status = self
                .shell
                .status_of(SkeletonAssetKind::KIND, id.as_deref(), None);
            let pick = ui.reference(
                &format!("skeleton-{key}"),
                SkeletonAssetKind::KIND,
                None,
                id,
                &status,
                move |e, id, w, cx| {
                    edit(e, w, cx, |m| {
                        m.set_skeleton(side, id.as_deref());
                        Ok(())
                    });
                },
                cx,
            );
            rows.push(ui.row(&key, vec![pick], cx));
        }
        if self.model.by_limb() {
            let of = self.model.skeleton_id(side).filter(|_| profile);
            let id = self.model.rig_id(side);
            let status = self
                .shell
                .status_of(IkRigAssetKind::KIND, id.as_deref(), of.as_deref());
            let pick = ui.reference(
                &format!("rig-{key}"),
                IkRigAssetKind::KIND,
                of,
                id,
                &status,
                move |e, id, w, cx| {
                    edit(e, w, cx, |m| m.set_rig(side, id.as_deref()));
                },
                cx,
            );
            let its = t!("SkeletalEditor.Retarget.ItsIKRig");
            rows.push(ui.row(if profile { &its } else { &key }, vec![pick], cx));
        }
        rows
    }

    /// Map a profile by limbs: that takes an IK rig of each character.
    fn map_by_limb(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let index = ProjectRefIndex::new(&self.shell.root);
        let rigs = index.candidates(IkRigAssetKind::KIND);
        let mut found = Vec::new();
        for side in SIDES {
            let skeleton = self.model.skeleton_id(side);
            let rig = rigs
                .iter()
                .find(|r| skeleton.is_some() && r.primary_skeleton == skeleton);
            match rig {
                Some(rig) => found.push(rig.id.clone()),
                None => {
                    let who = self.character_name(side);
                    self.shell.status =
                        Some(t!("SkeletalEditor.Retarget.WhoHasNoIKRigYet", who = who).to_string());
                    cx.notify();
                    return;
                }
            }
        }
        edit(self, window, cx, |m| {
            m.map_by(Some([&found[0], &found[1]]));
            m.match_by_name();
            Ok(())
        });
    }

    fn body_rows(&self, ui: &Ui<Self>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let body = self.model.body();
        let unit = Num::range(0.0, 1.0).step(0.005);
        let times = |lo: f32, hi: f32| Num::range(lo, hi).step(0.005).unit("\u{d7}");
        let mut rows = Vec::new();
        if let Some(bones) = &body.bones {
            for (i, side) in SIDES.into_iter().enumerate() {
                let now = bones[i].clone();
                let of = move |e: &Self| {
                    e.model
                        .character(side)
                        .skeleton
                        .as_ref()
                        .map_or(Vec::new(), |s| {
                            s.bones
                                .iter()
                                .map(|b| (b.id.clone(), b.name.clone()))
                                .collect()
                        })
                };
                let label =
                    now.as_ref()
                        .map_or(t!("SkeletalEditor.Retarget.None").to_string(), |id| {
                            of(self)
                                .into_iter()
                                .find(|b| b.0 == *id)
                                .map_or(id.clone(), |b| b.1)
                        });
                let pick = ui.choice(
                    &format!("body-bone-{i}"),
                    label,
                    move |e: &mut Self, _| {
                        of(e)
                            .into_iter()
                            .map(|(id, name)| {
                                let on = now.as_ref() == Some(&id);
                                Item::new(name, move |e: &mut Self, w, cx| {
                                    edit(e, w, cx, |m| {
                                        m.edit_body("SkeletalEditor.Retarget.BodyBone", |b| {
                                            if let Some(bones) = &mut b.bones {
                                                bones[i] = Some(id.clone());
                                            }
                                        });
                                        Ok(())
                                    });
                                })
                                .checked(on)
                            })
                            .collect()
                    },
                    cx,
                );
                rows.push(ui.row(
                    &[
                        t!("SkeletalEditor.Retarget.SourceBone"),
                        t!("SkeletalEditor.Retarget.TargetBone"),
                    ][i],
                    vec![pick],
                    cx,
                ));
            }
        }
        if let Some(ratio) = body.ratio {
            let measured = self
                .plan
                .as_ref()
                .and_then(|p| p.1.as_ref())
                .map_or(1.0, |p| p.scale_ratio());
            let auto = matches!(ratio, RootScale::Auto);
            let own = ui.switch("body-auto", auto, move |e, on, w, cx| {
                let to = if on {
                    RootScale::Auto
                } else {
                    RootScale::Fixed { factor: measured }
                };
                edit(e, w, cx, |m| {
                    m.edit_body("SkeletalEditor.Retarget.SizeRatio", |b| b.ratio = Some(to));
                    Ok(())
                });
            });
            let mut controls = vec![own];
            match ratio {
                RootScale::Auto => controls.push(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(
                            t!(
                                "SkeletalEditor.Retarget.MeasuredMeasured",
                                measured = format!("{:.2}", measured)
                            )
                            .to_string(),
                        )
                        .into_any_element(),
                ),
                RootScale::Fixed { factor } => controls.push(ui.number(
                    "body-ratio",
                    factor,
                    times(0.01, 100.0),
                    move |e, v, w, cx| {
                        edit(e, w, cx, |m| {
                            m.edit_body("SkeletalEditor.Retarget.SizeRatio", |b| {
                                b.ratio = Some(RootScale::Fixed { factor: v })
                            });
                            Ok(())
                        });
                    },
                    cx,
                )),
            }
            rows.push(ui.row(&t!("SkeletalEditor.Retarget.FitToSize"), controls, cx));
        }
        if let Some(scale) = body.scale {
            for i in 0..2 {
                let range = [times(0.01, 2.0), times(0.3, 1.5)][i];
                let slider = ui.slider(
                    &format!("body-scale-{i}"),
                    scale[i],
                    range,
                    move |e, v, w, cx| {
                        edit(e, w, cx, |m| {
                            m.edit_body(
                                [
                                    "SkeletalEditor.Retarget.Stride",
                                    "SkeletalEditor.Retarget.BodyHeight",
                                ][i],
                                |b| {
                                    if let Some(scale) = &mut b.scale {
                                        scale[i] = v;
                                    }
                                },
                            );
                            Ok(())
                        });
                    },
                    cx,
                );
                rows.push(ui.row(
                    &[
                        t!("SkeletalEditor.Retarget.Stride"),
                        t!("SkeletalEditor.Retarget.UpAndDown"),
                    ][i],
                    vec![slider],
                    cx,
                ));
            }
        }
        let travel = ui.slider(
            "body-travel",
            body.travel,
            unit,
            |e, v, w, cx| {
                edit(e, w, cx, |m| {
                    m.edit_body("SkeletalEditor.Retarget.BodyMovement", |b| b.travel = v);
                    Ok(())
                });
            },
            cx,
        );
        let turn = ui.slider(
            "body-turn",
            body.turn,
            unit,
            |e, v, w, cx| {
                edit(e, w, cx, |m| {
                    m.edit_body("SkeletalEditor.Retarget.BodyTurning", |b| b.turn = v);
                    Ok(())
                });
            },
            cx,
        );
        rows.push(ui.row(&t!("SkeletalEditor.Retarget.Movement"), vec![travel], cx));
        rows.push(ui.row(&t!("SkeletalEditor.Retarget.Turning"), vec![turn], cx));
        if let Some(offset) = body.offset {
            let offset = [0, 1, 2].map(|i| {
                ui.number(
                    &format!("body-offset-{i}"),
                    offset[i],
                    NUM.axis(i).step(0.005),
                    move |e, v, w, cx| {
                        edit(e, w, cx, |m| {
                            m.edit_body("SkeletalEditor.Retarget.BodyOffset", |b| {
                                if let Some(offset) = &mut b.offset {
                                    offset[i] = v;
                                }
                            });
                            Ok(())
                        });
                    },
                    cx,
                )
            });
            rows.push(ui.row(&t!("SkeletalEditor.Retarget.Offset"), offset.into(), cx));
        }
        rows
    }

    fn retarget_properties(&mut self, ui: &Ui<Self>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let title = self.model.name();
        let name = ui.text(
            "retarget-name",
            &title,
            &t!("SkeletalEditor.Retarget.Name"),
            |e, v, w, cx| {
                edit(e, w, cx, |m| {
                    m.rename(&v);
                    Ok(())
                });
            },
            cx,
        );
        let mut rows = vec![ui.row(&t!("SkeletalEditor.Retarget.Name"), vec![name], cx)];
        for side in SIDES {
            rows.extend(self.character_rows(side, ui, cx));
        }
        if self.model.is_profile() {
            let limbs = self.model.by_limb();
            let by = ui.choice(
                "map-by",
                if limbs {
                    t!("SkeletalEditor.Retarget.Limbs").to_string()
                } else {
                    t!("SkeletalEditor.Retarget.Bones").to_string()
                },
                move |_, _| {
                    vec![
                        Item::new(
                            t!("SkeletalEditor.Retarget.Bones").to_string(),
                            |e: &mut Self, w, cx| {
                                if e.model.by_limb() {
                                    edit(e, w, cx, |m| {
                                        m.map_by(None);
                                        m.match_by_name();
                                        Ok(())
                                    });
                                }
                            },
                        )
                        .detail(t!("SkeletalEditor.Retarget.OneLinePerBone").to_string())
                        .checked(!limbs),
                        Item::new(
                            t!("SkeletalEditor.Retarget.Limbs").to_string(),
                            |e: &mut Self, w, cx| {
                                if !e.model.by_limb() {
                                    e.map_by_limb(w, cx);
                                }
                            },
                        )
                        .detail(t!("SkeletalEditor.Retarget.UsesBothIKRigs").to_string())
                        .checked(limbs),
                    ]
                },
                cx,
            );
            rows.push(ui.row(&t!("SkeletalEditor.Retarget.Map"), vec![by], cx));
        }
        vec![
            ui.heading(
                IconName::DataTransferBoth,
                title,
                t!("SkeletalEditor.Retarget.Retargeter").to_string(),
                Vec::new(),
                cx,
            ),
            ui.section(
                t!("SkeletalEditor.Retarget.Characters").to_string(),
                None,
                rows,
                cx,
            ),
            ui.section(
                t!("SkeletalEditor.Retarget.BodyMovement").to_string(),
                None,
                self.body_rows(ui, cx),
                cx,
            ),
            used_by(self, ui, cx),
        ]
    }
}

impl Studio for RetargetEditor {
    type Model = RetargetModel;
    const KIND: Kind = Kind {
        title: "SkeletalEditor.Retarget.Retargeter",
        icon: IconName::DataTransferBoth,
        left: "SkeletalEditor.Retarget.ClipsToRetarget",
        center: "SkeletalEditor.Retarget.Viewport",
        bottom: Some(("SkeletalEditor.Retarget.Mapping", 262.0)),
        assets: false,
    };

    fn model(&self) -> &RetargetModel {
        &self.model
    }
    fn model_mut(&mut self) -> &mut RetargetModel {
        &mut self.model
    }
    fn shell(&self) -> &Shell<Self> {
        &self.shell
    }
    fn shell_mut(&mut self) -> &mut Shell<Self> {
        &mut self.shell
    }

    fn left(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let now = self.playing.as_ref().map(|p| p.id.clone());
        let what = self.playing.as_ref().map(|p| p.asset.clip.name.clone());
        let who = self.character_name(Side::Target).to_string();
        let cards = assets::gallery(
            self,
            Some((now, |e, id, _, cx| e.play(Some(id), cx))),
            window,
            cx,
        );
        v_flex()
            .size_full()
            .child(div().w_full().flex_1().min_h_0().child(cards))
            .when_some(what, |v, what| {
                v.child(
                    div()
                        .p_2()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .child(
                            Button::new("retarget-create")
                                .icon(IconName::Plus)
                                .label(
                                    t!(
                                        "SkeletalEditor.Retarget.CreateWhatForWho",
                                        what = what,
                                        who = who
                                    )
                                    .to_string(),
                                )
                                .primary()
                                .small()
                                .w_full()
                                .tooltip(
                                    t!("SkeletalEditor.Retarget.WritesANewSequenceBesideThe")
                                        .to_string(),
                                )
                                .on_click(cx.listener(|e, _, w, cx| e.create(w, cx))),
                        ),
                )
            })
            .into_any_element()
    }

    fn center(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let choice = |label, tip, on, run| Choice {
            icon: None,
            label,
            tip,
            on,
            run,
        };
        let view = choices(
            "retarget-view",
            vec![
                choice(
                    t!("SkeletalEditor.Retarget.SideBySide").to_string(),
                    t!("SkeletalEditor.Retarget.BothNextToEachOther").to_string(),
                    !self.overlay,
                    |e: &mut Self, _, cx| e.stand(false, cx),
                ),
                choice(
                    t!("SkeletalEditor.Retarget.Overlay").to_string(),
                    t!("SkeletalEditor.Retarget.BothInOnePlace").to_string(),
                    self.overlay,
                    |e, _, cx| e.stand(true, cx),
                ),
            ],
            cx,
        );
        let mode = choices(
            "retarget-mode",
            vec![
                choice(
                    t!("SkeletalEditor.Retarget.Animate").to_string(),
                    t!("SkeletalEditor.Retarget.PlayTheClipOnBoth").to_string(),
                    !self.matching,
                    |e: &mut Self, _, _| e.line_up(false),
                ),
                choice(
                    t!("SkeletalEditor.Retarget.MatchPose").to_string(),
                    t!("SkeletalEditor.Retarget.TurnBonesUntilBothRestThe").to_string(),
                    self.matching,
                    |e, _, _| e.line_up(true),
                ),
            ],
            cx,
        );
        let who = SIDES.map(|side| {
            let color = hex(if side == Side::Source {
                0xb0b0b0
            } else {
                TARGET_COLOR
            });
            (
                color,
                format!("{}: {}", side.title(), self.character_name(side)),
            )
        });
        let who = who.into();
        let theme = cx.theme().clone();
        let float = h_flex()
            .absolute()
            .top(px(10.0))
            .right(px(10.0))
            .gap_2()
            .occlude()
            .p(px(3.0))
            .rounded(theme.radius)
            .bg(theme.background.opacity(0.9))
            .child(view)
            .child(mode);
        div()
            .relative()
            .size_full()
            .child(self.stage.clone())
            .child(float)
            .child(fields::legend(who, cx))
            .into_any_element()
    }

    fn right(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let ui = Ui::new(self, cx);
        let bone = self.bone().filter(|_| self.matching).map(str::to_string);
        let rows = match (self.picked(), bone) {
            (Some(line), _) => self.line_properties(&line, &ui, cx),
            (_, Some(bone)) => self.bone_properties(&bone, &ui, cx),
            _ => self.retarget_properties(&ui, cx),
        };
        v_flex()
            .id("retarget-properties")
            .size_full()
            .overflow_y_scroll()
            .children(rows)
            .into_any_element()
    }

    fn bottom(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let by_name = Button::new("retarget-match")
            .icon(IconName::Link)
            .label(t!("SkeletalEditor.Retarget.MatchByName").to_string())
            .ghost()
            .small()
            .tooltip(t!("SkeletalEditor.Retarget.MapEverythingThatFollowsNothingYet").to_string())
            .on_click(cx.listener(|e, _, w, cx| e.match_names(w, cx)))
            .into_any_element();
        let settings = tool(
            "retarget-settings",
            IconName::Settings,
            t!("SkeletalEditor.Retarget.CharactersAndBodyMovement").to_string(),
            cx,
            |e, _, _| {
                e.model.selection = AnimSelection::None;
                e.pose();
            },
        )
        .into_any_element();
        v_flex()
            .size_full()
            .child(transport(self, vec![by_name, settings], cx))
            .child(div().flex_1().min_h_0().child(self.table(cx)))
            .into_any_element()
    }

    fn span(&self) -> (f32, f32) {
        self.playing.as_ref().map_or((1.0, 30.0), |p| {
            (p.clip.duration, p.asset.clip.fps_clamped())
        })
    }

    fn run(&mut self, dt: f32) -> f32 {
        let (length, _) = self.span();
        if self.matching {
            0.0
        } else {
            self.shell.clock.advance(dt, length)
        }
    }

    fn tick(&mut self, _: f32, _: &mut Window, _: &mut Context<Self>) {
        if self.posed_at != self.shell.clock.t {
            self.pose();
        }
    }

    fn menu(&self, menu: PopupMenu, me: WeakEntity<Self>) -> PopupMenu {
        menu.item(entry(
            &me,
            t!("SkeletalEditor.Retarget.MatchByName").to_string(),
            |e, w, cx| e.match_names(w, cx),
        ))
        .item(entry(
            &me,
            t!("SkeletalEditor.Retarget.FollowNothing").to_string(),
            |e, w, cx| e.delete(w, cx),
        ))
        .separator()
        .item(entry(
            &me,
            t!("SkeletalEditor.Retarget.CreateTheClipForTheTarget").to_string(),
            |e, w, cx| e.create(w, cx),
        ))
        .item(entry(
            &me,
            t!("SkeletalEditor.Retarget.CharactersAndBodyMovement").to_string(),
            |e, _, _| {
                e.model.selection = AnimSelection::None;
                e.pose();
            },
        ))
    }

    fn hints(&self) -> Vec<(&'static str, &'static str)> {
        if self.matching {
            vec![
                (
                    "SkeletalEditor.Retarget.ClickABone",
                    "SkeletalEditor.Retarget.TurnIt",
                ),
                (
                    "SkeletalEditor.Retarget.DragARing",
                    "SkeletalEditor.Retarget.Rotate",
                ),
                (
                    "SkeletalEditor.Retarget.Drag",
                    "SkeletalEditor.Retarget.Orbit",
                ),
            ]
        } else {
            vec![
                (
                    "SkeletalEditor.Retarget.ClickALine",
                    "SkeletalEditor.Retarget.ShowItOnBoth",
                ),
                (
                    "SkeletalEditor.Retarget.Space",
                    "SkeletalEditor.Retarget.Play",
                ),
                (
                    "SkeletalEditor.Retarget.Drag",
                    "SkeletalEditor.Retarget.Orbit",
                ),
            ]
        }
    }

    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.model.selection.clone() {
            AnimSelection::RetargetChain { name } => {
                edit(self, window, cx, |m| {
                    m.edit_line(&name, "SkeletalEditor.Retarget.FollowNothing", |l| {
                        l.from = None
                    })
                });
            }
            AnimSelection::Bone { id } => {
                let side = self.side;
                edit(self, window, cx, |m| {
                    m.set_turn(side, &id, [0.0, 0.0, 0.0, 1.0]);
                    Ok(())
                });
            }
            _ => {}
        }
    }

    /// A target limb or bone, or the id of its mapping.
    fn select_location(&mut self, at: &str, _: &mut Window, _: &mut Context<Self>) {
        if let Some(name) = self.model.part_at(at) {
            self.model.selection = AnimSelection::RetargetChain { name };
            self.pose();
        }
    }

    fn after_change(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.follow(cx);
        self.pose();
    }

    fn skeleton(&self) -> Option<String> {
        self.model.skeleton_id(Side::Source)
    }
}

impl RetargetEditor {
    fn stand(&mut self, overlay: bool, cx: &mut Context<Self>) {
        self.overlay = overlay;
        self.stage.update(cx, |s, _| s.refit());
    }

    fn line_up(&mut self, on: bool) {
        self.matching = on;
        self.model.selection = AnimSelection::None;
        self.pose();
    }
}
