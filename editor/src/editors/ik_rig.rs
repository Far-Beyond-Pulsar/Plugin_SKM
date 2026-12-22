//! IK Rig: one list of limbs. Pull a goal in the viewport and its limb follows.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::FluentBuilder;
use gpui::*;
use plugin_editor_api::PluginError;
use pulsar_reflection::{AssetKind, AssetRef, IkRigAssetKind, SkeletonAssetKind};
use skeletal_assets::ik_rig::{IkRigAsset, IkSolver, PoleSettings, SolverKind};
use skeletal_assets::runtime::clip::CompiledClip;
use skeletal_assets::runtime::graph::compile::AssetSource;
use skeletal_assets::runtime::ikrig::CompiledIkRig;
use ui::button::{Button, ButtonVariants};
use ui::menu::PopupMenu;
use ui::{h_flex, v_flex, ActiveTheme, IconName, Sizable, StyledExt};

use crate::anim_editors::graph_preview::ProjectAssets;
use crate::anim_editors::ik_rig_model::{words, IkRigModel, Limb};
use crate::anim_editors::selection::AnimSelection;
use crate::anim_editors::skin_preview::world_of;
use crate::anim_editors::store::FsStore;
use crate::core::Vec3;
use crate::studio::assets;
use crate::studio::bones::{self, TreeSpec};
use crate::studio::clock::{choices, play_bar, tool, Choice};
use crate::studio::fields::{self, Item, Num, Ui, NUM};
use crate::studio::rig::{self, RigSlot};
use crate::studio::reading::with_read;
use crate::studio::shell::{edit, entry, used_by, Kind, Shell, Studio};
use crate::studio::stage::{Actor, Mark, Scene, Stage, StageEv, StageSpec, World};
use crate::studio::surface::{alpha, hex, to_hsla, HitKey};

/// Ways a two-bone limb can bend, along the character's axes.
const BENDS: [(&str, [f32; 3]); 4] = [
    ("Forward", [0.0, 0.0, 1.0]),
    ("Backward", [0.0, 0.0, -1.0]),
    ("Up", [0.0, 1.0, 0.0]),
    ("Down", [0.0, -1.0, 0.0]),
];

/// The clip limbs are tried on.
struct Try {
    id: String,
    name: String,
    fps: f32,
    clip: CompiledClip,
}

/// A goal as it stands in the scene.
struct Goal {
    key: String,
    /// Where its bone is before anything is solved.
    home: Vec3,
    at: Vec3,
    on: bool,
    far: bool,
}

/// A limb's place in the list, on its way to another.
#[derive(Clone)]
struct LimbDrag(usize, SharedString);

impl Render for LimbDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .px_2()
            .py_1()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.blue)
            .bg(theme.secondary)
            .text_xs()
            .child(self.1.clone())
    }
}

pub struct IkRigEditor {
    model: IkRigModel,
    shell: Shell<Self>,
    rig: RigSlot,
    stage: Entity<Stage<Self>>,
    source: ProjectAssets,
    /// The clip being read to be tried on.
    reading: Option<Task<()>>,
    compiled: Option<(u64, CompiledIkRig)>,
    trying: Option<Try>,
    world: World,
    goals: Vec<Goal>,
    /// How far each goal is pulled from its bone, by goal id. Never saved.
    pulled: HashMap<String, [f32; 3]>,
    /// Bones of the selected limb, for the viewport's tint.
    tint: HashMap<String, f32>,
    /// The ends of a limb about to be made.
    offer: Option<(String, String)>,
    show_bones: bool,
    shut: HashSet<String>,
    clock_at: f32,
}

crate::editor_model!(IkRigModel, IkRigAssetKind::KIND);
studio_panel!(IkRigEditor, "ik-rig-editor");

impl IkRigEditor {
    pub fn open(path: PathBuf, _: &mut Window, cx: &mut App) -> Result<Entity<Self>, PluginError> {
        let text = IkRigAsset::new("IK Rig", None)
            .to_text()
            .unwrap_or_default();
        let model = IkRigModel::open(Arc::new(FsStore), &path, &text)
            .map_err(|message| PluginError::Other { message })?;
        Ok(cx.new(|cx| {
            let me = cx.entity();
            let stage = Stage::new(
                &me,
                StageSpec {
                    scene: Self::scene,
                    event: Self::on_stage,
                    tools: |_, cx| {
                        vec![tool(
                            "goals-reset",
                            IconName::Refresh,
                            "Put every goal back on its bone (R)",
                            cx,
                            |e, _, _| e.release(),
                        )
                        .xsmall()
                        .into_any_element()]
                    },
                },
                cx,
            );
            let mut shell = Shell::new(&path, cx);
            shell.live(&stage);
            let source = ProjectAssets::new(&shell.root);
            let mut this = Self {
                model,
                shell,
                rig: RigSlot::default(),
                stage,
                source,
                reading: None,
                compiled: None,
                trying: None,
                world: World::new(),
                goals: Vec::new(),
                pulled: HashMap::new(),
                tint: HashMap::new(),
                offer: None,
                show_bones: false,
                shut: HashSet::new(),
                clock_at: 0.0,
            };
            this.follow_rig(cx);
            this
        }))
    }

    fn follow_rig(&mut self, cx: &mut Context<Self>) {
        let skeleton = Studio::skeleton(self);
        rig::follow(
            self,
            |e| &mut e.rig,
            skeleton,
            None,
            |e, cx| {
                e.model.skeleton = e.rig.rig.as_ref().map(|r| r.skeleton.clone());
                e.compiled = None;
                e.shell.recheck();
                let idle = assets::sequences(e)
                    .into_iter()
                    .find(|(_, name)| name.to_lowercase().contains("idle"));
                e.try_on(idle.as_ref().map(|c| c.0.as_str()), cx);
                if e.rig.fresh {
                    e.stage.update(cx, |s, _| s.refit());
                }
            },
            cx,
        );
    }

    /// Pose the character by a clip, or stand it in its reference pose.
    fn try_on(&mut self, clip: Option<&str>, cx: &mut Context<Self>) {
        let id = clip.map(str::to_string);
        let wanted = id.iter().map(|id| (pulsar_reflection::AnimationSequenceAssetKind::KIND, id.clone())).collect();
        self.reading = with_read(|e| Some(&e.source), self, wanted, cx, move |e, _| {
            e.wear_clip(id.as_deref())
        });
    }

    fn wear_clip(&mut self, clip: Option<&str>) {
        let rig = self.rig.rig.clone();
        self.trying = rig.zip(clip).and_then(|(rig, id)| {
            let asset = self.source.sequence(id)?;
            Some(Try {
                id: id.to_string(),
                name: asset.clip.name.clone(),
                fps: asset.clip.fps,
                clip: CompiledClip::compile(&asset, &rig.runtime),
            })
        });
        self.shell.clock.t = 0.0;
        self.pose();
    }

    fn pose(&mut self) {
        let Some(rig) = self.rig.rig.clone() else {
            return;
        };
        let made = self.model.doc.generation();
        if self.compiled.as_ref().map(|c| c.0) != Some(made) {
            let compiled = CompiledIkRig::compile(self.model.asset(), &rig.runtime).0;
            self.compiled = Some((made, compiled));
        }
        let Some((_, solver)) = &self.compiled else {
            return;
        };
        self.clock_at = self.shell.clock.t;
        let mut pose = match &self.trying {
            Some(t) => t.clip.sample(&rig.runtime, self.clock_at),
            None => rig.runtime.bind_pose(),
        };
        let before = world_of(&rig, &pose);
        let pulled = &self.pulled;
        let goals = solver.goals_moved(&rig.runtime, &pose.bones, |g| {
            let rest = g.default_offset.to_array();
            let by = pulled.get(&g.id)?;
            Some([0, 1, 2].map(|i| rest[i] + by[i]))
        });
        let ran = solver.execute(&rig.runtime, &mut pose.bones, &goals, 1.0);
        self.world = world_of(&rig, &pose);
        let far: HashSet<&str> = solver
            .solvers
            .iter()
            .zip(&ran)
            .filter(|(_, r)| r.out_of_reach)
            .map(|(s, _)| s.id.as_str())
            .collect();
        self.goals = self
            .model
            .limbs()
            .into_iter()
            .filter_map(|l| {
                let goal = l.goal?;
                let home = before.get(&goal.bone)?.transform_point(Vec3::ZERO);
                let by = pulled.get(&goal.id).copied().unwrap_or_default();
                let [x, y, z] = [0, 1, 2].map(|i| goal.default_offset[i] + by[i]);
                Some(Goal {
                    key: l.key.to_string(),
                    home,
                    at: home.add(Vec3::new(x, y, z)),
                    on: l.on(),
                    far: far.contains(l.key),
                })
            })
            .collect();
        let limb = self.model.picked().map(|l| self.model.bones(l.chain));
        self.tint = limb
            .unwrap_or_default()
            .into_iter()
            .map(|b| (b, 0.75))
            .collect();
    }

    fn release(&mut self) {
        self.pulled.clear();
        self.pose();
    }

    fn bone(&self) -> Option<&str> {
        match &self.model.selection {
            AnimSelection::Bone { id } => Some(id),
            _ => None,
        }
    }

    fn name(&self, bone: &str) -> String {
        let sk = self.model.skeleton.as_ref();
        sk.and_then(|s| s.bone(bone))
            .map_or(bone.to_string(), |b| b.name.clone())
    }

    fn scene(&self) -> Scene<'_> {
        let mut scene = Scene {
            message: self.rig.message(),
            ..Scene::default()
        };
        let Some(rig) = &self.rig.rig else {
            return scene;
        };
        let orange = hex(0xf97316);
        let mut actor = Actor::new(&rig.skeleton, &self.world);
        actor.mesh = rig.mesh.as_ref();
        actor.selected = self.bone();
        actor.tint = Some((&self.tint, orange));
        scene.actors.push(actor);
        for (i, goal) in self.goals.iter().enumerate() {
            let on =
                matches!(&self.model.selection, AnimSelection::IkLimb { id } if *id == goal.key);
            let color = match (goal.on, goal.far) {
                (false, _) => hex(0x737373),
                (_, true) => hex(0xef4444),
                _ => orange,
            };
            if goal.at.sub(goal.home).length() > 0.01 {
                scene
                    .lines
                    .push((goal.home, goal.at, 1.5, alpha(color, 0.6)));
            }
            let name = self.model.limb(&goal.key).map(|l| words(&l.chain.name));
            scene.marks.push(Mark {
                key: HitKey::new("goal", i as u32, 0),
                at: goal.at,
                color,
                size: 9.0,
                active: on,
                label: name.filter(|_| on || goal.far).map(|n| match goal.far {
                    true => format!("{n}, out of reach"),
                    false => n,
                }),
            });
        }
        scene
    }

    fn on_stage(&mut self, ev: StageEv, _: &mut Window, cx: &mut Context<Self>) {
        match ev {
            StageEv::Pick(Some((_, bone)), mods) => self.pick_bone(bone, mods),
            StageEv::Pick(None, _) => {
                self.model.selection = AnimSelection::None;
                self.offer = None;
            }
            StageEv::Click(key) => {
                if let Some(goal) = self.goals.get(key.a as usize) {
                    self.model.pick(&goal.key);
                }
            }
            StageEv::Drag(key, to) => {
                let Some(goal) = self.goals.get(key.a as usize) else {
                    return;
                };
                let key = goal.key.clone();
                self.pull(&key, to.sub(goal.home));
                self.model.pick(&key);
            }
            _ => return,
        }
        self.pose();
        cx.notify();
    }

    /// Put a limb's goal this far from its bone.
    fn pull(&mut self, limb: &str, by: Vec3) {
        let Some(goal) = self.model.limb(limb).and_then(|l| l.goal) else {
            return;
        };
        let rest = goal.default_offset;
        let by = by.to_array();
        let by = [0, 1, 2].map(|i| by[i] - rest[i]);
        self.pulled.insert(goal.id.clone(), by);
    }

    /// Select a bone; with Shift, offer a limb from the selected one to it.
    fn pick_bone(&mut self, bone: String, mods: Modifiers) {
        let from = self.bone().filter(|_| mods.shift).map(str::to_string);
        match from.filter(|from| *from != bone) {
            Some(from) => match self.model.line(&from, &bone) {
                Ok((a, b, _)) => {
                    self.offer = Some((a, b));
                    self.shell.status = None;
                }
                Err(why) => self.shell.status = Some(why),
            },
            None => {
                self.offer = None;
                self.model.selection = AnimSelection::Bone { id: bone };
            }
        }
        self.pose();
    }

    fn make_limb(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((a, b)) = self.offer.take() {
            edit(self, window, cx, |m| m.add_limb(&a, &b));
        }
    }

    fn detect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut found = 0;
        if edit(self, window, cx, |m| m.detect().map(|n| found = n)) {
            self.shell.status = Some(match found {
                0 => "No new limbs found in the bones' names.".into(),
                1 => "Added one limb.".into(),
                n => format!("Added {n} limbs."),
            });
        }
    }

    /// Solve the selected limb one place sooner or later.
    fn shift(&mut self, by: isize, window: &mut Window, cx: &mut Context<Self>) {
        let key = self.model.picked().map(|l| l.key.to_string());
        let at = self
            .model
            .limbs()
            .iter()
            .position(|l| Some(l.key) == key.as_deref());
        if let Some(to) = at.and_then(|at| at.checked_add_signed(by)) {
            edit(self, window, cx, |m| {
                m.reorder(at.unwrap_or(0), to);
                Ok(())
            });
        }
    }

    // ---- panels ---------------------------------------------------------

    fn card(&self, i: usize, limb: Limb<'_>, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let on = matches!(&self.model.selection, AnimSelection::IkLimb { id } if *id == limb.key);
        let (pick, eye) = (limb.key.to_string(), limb.key.to_string());
        let (solving, name) = (limb.on(), words(&limb.chain.name));
        let quiet = theme.muted_foreground;
        let tag = if limb.two_bone() { "Two-bone" } else { "Chain" };
        let drag = LimbDrag(i, name.clone().into());
        v_flex()
            .id(("limb", i))
            .w_full()
            .px_2()
            .py_1p5()
            .gap_1()
            .rounded(theme.radius)
            .border_1()
            .border_color(if on { theme.blue } else { theme.border })
            .bg(if on {
                theme.blue.opacity(0.18)
            } else {
                theme.secondary.opacity(0.4)
            })
            .when(!solving, |c| c.opacity(0.55))
            .cursor_pointer()
            .hover(|s| s.bg(theme.secondary))
            .on_click(cx.listener(move |e, _, _, cx| {
                e.model.pick(&pick);
                e.offer = None;
                e.pose();
                cx.notify();
            }))
            .on_drag(drag, |drag, _, _, cx| cx.new(|_| drag.clone()))
            .drag_over::<LimbDrag>(move |s, _, _, _| s.border_color(to_hsla(hex(0xf97316))))
            .on_drop(cx.listener(move |e, from: &LimbDrag, w, cx| {
                let from = from.0;
                edit(e, w, cx, |m| {
                    m.reorder(from, i);
                    Ok(())
                });
            }))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .text_sm()
                    .child(
                        div()
                            .text_xs()
                            .text_color(quiet)
                            .child(format!("{}", i + 1)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_semibold()
                            .child(name),
                    )
                    .child(
                        Button::new(("limb-on", i))
                            .icon(if solving {
                                IconName::Eye
                            } else {
                                IconName::EyeOff
                            })
                            .ghost()
                            .xsmall()
                            .tooltip(if solving {
                                "Solving. Click to skip"
                            } else {
                                "Skipped. Click to solve"
                            })
                            .on_click(cx.listener(move |e, _, w, cx| {
                                cx.stop_propagation();
                                edit(e, w, cx, |m| m.set_on(&eye, !solving));
                            })),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .text_xs()
                    .text_color(quiet)
                    .child(div().flex_1().min_w_0().truncate().child(format!(
                        "{} \u{2192} {}",
                        self.name(&limb.chain.start_bone),
                        self.name(&limb.chain.end_bone)
                    )))
                    .child(
                        div()
                            .px_1()
                            .rounded(px(4.0))
                            .bg(cx.theme().background)
                            .child(tag),
                    ),
            )
            .into_any_element()
    }

    fn limb_list(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let quiet = cx.theme().muted_foreground;
        let cards: Vec<AnyElement> = self
            .model
            .limbs()
            .into_iter()
            .enumerate()
            .map(|(i, limb)| self.card(i, limb, cx))
            .collect();
        let empty = cards.is_empty();
        let text = match empty {
            true => {
                "No limbs yet. In the viewport, click a limb's first bone and Shift+click its last."
            }
            false => "Solved from top to bottom. Drag a limb to change the order.",
        };
        v_flex()
            .id("limbs")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_2()
            .gap_1p5()
            .child(div().text_xs().text_color(quiet).pb_1().child(text))
            .children(cards)
            .when(empty, |v| {
                v.child(
                    Button::new("limbs-detect")
                        .label("Detect from bone names")
                        .outline()
                        .small()
                        .on_click(cx.listener(|e, _, w, cx| e.detect(w, cx))),
                )
            })
            .into_any_element()
    }

    fn bone_list(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let query = self.shell.query(cx);
        let rows = self
            .model
            .skeleton
            .as_ref()
            .map_or(Vec::new(), |s| bones::rows(s, &self.shut, &query));
        let spec = TreeSpec {
            selected: self.bone().map(str::to_string),
            pick: |e: &mut Self, bone, mods, _, _| e.pick_bone(bone, mods),
            fold: |e| &mut e.shut,
            trail: Some(Rc::new(|e: &Self, bone, cx| {
                let theme = cx.theme();
                let limbs = e.model.limbs();
                let limb = limbs.iter().find(|l| l.chain.end_bone == bone);
                let root = e.model.asset().retarget_root.as_deref() == Some(bone);
                let (text, color) = match limb {
                    Some(l) => (words(&l.chain.name), to_hsla(hex(0xf97316))),
                    None if root => ("Body root".into(), theme.muted_foreground),
                    None if e.model.limit(bone).is_some() => {
                        ("Limited".into(), theme.muted_foreground)
                    }
                    None => return None,
                };
                Some(div().text_color(color).child(text).into_any_element())
            })),
            menu: None,
        };
        let tree = bones::tree(rows, spec, cx);
        let search = self.shell.search.clone();
        v_flex()
            .flex_1()
            .min_h_0()
            .children(search.map(|s| fields::search_box(&s, cx)))
            .child(div().flex_1().min_h_0().child(tree))
            .into_any_element()
    }

    /// The bar that offers a limb between two clicked bones.
    fn offer_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (a, b) = self.offer.as_ref()?;
        let theme = cx.theme().clone();
        let bar = h_flex()
            .occlude()
            .px_3()
            .py_1p5()
            .gap_3()
            .items_center()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .shadow_lg()
            .text_sm()
            .child(format!("{} \u{2192} {}", self.name(a), self.name(b)))
            .child(
                Button::new("offer-make")
                    .label("Create limb")
                    .primary()
                    .small()
                    .on_click(cx.listener(|e, _, w, cx| e.make_limb(w, cx))),
            )
            .child(tool(
                "offer-drop",
                IconName::Close,
                "Cancel (Esc)",
                cx,
                |e, _, _| e.offer = None,
            ));
        Some(
            h_flex()
                .absolute()
                .left_0()
                .right_0()
                .bottom(px(16.0))
                .justify_center()
                .child(bar)
                .into_any_element(),
        )
    }

    fn bone_choice(
        &self,
        key: &str,
        current: Option<&str>,
        ui: &Ui<Self>,
        cx: &mut Context<Self>,
        set: impl Fn(&mut Self, &str, &mut Window, &mut Context<Self>) + Clone + 'static,
    ) -> AnyElement {
        let label = current.map_or("None".into(), |b| self.name(b));
        let current = current.map(str::to_string);
        ui.choice(
            key,
            label,
            move |e: &mut Self, _| {
                let sk = e.model.skeleton.as_ref();
                sk.map_or(&[][..], |s| &s.bones[..])
                    .iter()
                    .map(|b| {
                        let (set, id) = (set.clone(), b.id.clone());
                        let on = current.as_ref() == Some(&b.id);
                        Item::new(b.name.clone(), move |e: &mut Self, w, cx| {
                            set(e, &id, w, cx)
                        })
                        .checked(on)
                    })
                    .collect()
            },
            cx,
        )
    }

    fn limb_properties(
        &self,
        limb: Limb<'_>,
        ui: &Ui<Self>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let key = limb.key.to_string();
        let title = words(&limb.chain.name);
        let k = key.clone();
        let name = ui.text(
            "limb-name",
            &title,
            "Name",
            move |e, v, w, cx| {
                edit(e, w, cx, |m| m.rename_limb(&k, &v));
            },
            cx,
        );
        let (k, end) = (key.clone(), limb.chain.end_bone.clone());
        let from = self.bone_choice(
            "limb-from",
            Some(&limb.chain.start_bone),
            ui,
            cx,
            move |e, bone, w, cx| {
                edit(e, w, cx, |m| m.set_ends(&k, bone, &end));
            },
        );
        let (k, start) = (key.clone(), limb.chain.start_bone.clone());
        let to = self.bone_choice(
            "limb-to",
            Some(&limb.chain.end_bone),
            ui,
            cx,
            move |e, bone, w, cx| {
                edit(e, w, cx, |m| m.set_ends(&k, &start, bone));
            },
        );
        let goal = limb.goal.map_or("", |g| g.name.as_str());
        let k = key.clone();
        let goal = ui.text(
            "limb-goal",
            goal,
            "Goal",
            move |e, v, w, cx| {
                edit(e, w, cx, |m| m.rename_goal(&k, &v));
            },
            cx,
        );
        let two = limb.two_bone();
        let k = key.clone();
        let method = ui.choice(
            "limb-method",
            if two { "Two-bone" } else { "Chain" },
            move |_, _| {
                [
                    ("Two-bone", "Arms and legs", true),
                    ("Chain", "Spines, tails, tentacles", false),
                ]
                .into_iter()
                .map(|(label, detail, to)| {
                    let k = k.clone();
                    Item::new(label, move |e: &mut Self, w, cx| {
                        edit(e, w, cx, |m| m.set_method(&k, to));
                    })
                    .detail(detail)
                    .checked(to == two)
                })
                .collect()
            },
            cx,
        );
        let unit = Num::range(0.0, 1.0).step(0.005);
        let k = key.clone();
        let position = ui.slider(
            "limb-position",
            limb.goal.map_or(1.0, |g| g.position_alpha),
            unit,
            move |e, v, w, cx| {
                edit(e, w, cx, |m| m.set_position(&k, v));
            },
            cx,
        );
        let k = key.clone();
        let rotation = ui.slider(
            "limb-rotation",
            limb.rotation(),
            unit,
            move |e, v, w, cx| {
                edit(e, w, cx, |m| m.set_rotation(&k, v));
            },
            cx,
        );
        let mut solve = vec![
            ui.row("Method", vec![method], cx),
            ui.row("Position", vec![position], cx),
            ui.row("Rotation", vec![rotation], cx),
        ];
        match limb.solver {
            Some(IkSolver {
                kind:
                    SolverKind::TwoBone {
                        pole,
                        allow_stretch,
                        max_stretch,
                        ..
                    },
                ..
            }) => {
                solve.push(ui.row(
                    "Bends",
                    vec![self.bend(&key, &limb.chain.start_bone, pole.as_ref(), ui, cx)],
                    cx,
                ));
                let (k, now) = (key.clone(), *max_stretch);
                let mut stretch =
                    vec![
                        ui.switch("limb-stretch", *allow_stretch, move |e, on, w, cx| {
                            edit(e, w, cx, |m| m.set_stretch(&k, on.then_some(now)));
                        }),
                    ];
                if *allow_stretch {
                    let k = key.clone();
                    let most = Num::range(1.0, 4.0).step(0.005).unit("\u{d7}");
                    stretch.push(ui.number(
                        "limb-most",
                        now,
                        most,
                        move |e, v, w, cx| {
                            edit(e, w, cx, |m| m.set_stretch(&k, Some(v)));
                        },
                        cx,
                    ));
                }
                solve.push(ui.row("Stretch", stretch, cx));
            }
            Some(IkSolver {
                kind:
                    SolverKind::Fabrik {
                        respect_joint_limits,
                        ..
                    },
                ..
            }) => {
                let k = key.clone();
                let kept = ui.switch("limb-limits", *respect_joint_limits, move |e, on, w, cx| {
                    edit(e, w, cx, |m| m.set_limits_kept(&k, on));
                });
                solve.push(ui.row("Keep limits", vec![kept], cx));
            }
            None => {}
        }
        let rest = limb.goal.map_or([0.0; 3], |g| g.default_offset);
        let rest = [0, 1, 2].map(|i| {
            let k = key.clone();
            ui.number(
                &format!("limb-rest-{i}"),
                rest[i],
                NUM.axis(i).step(0.005),
                move |e, v, w, cx| {
                    let mut rest = rest;
                    rest[i] = v;
                    edit(e, w, cx, |m| m.set_rest(&k, rest));
                },
                cx,
            )
        });
        let by = limb
            .goal
            .and_then(|g| self.pulled.get(&g.id))
            .copied()
            .unwrap_or_default();
        let pulled = [0, 1, 2].map(|i| {
            let id = limb.goal.map(|g| g.id.clone());
            ui.number(
                &format!("limb-pull-{i}"),
                by[i],
                NUM.axis(i).step(0.005),
                move |e, v, _, cx| {
                    let mut by = by;
                    by[i] = v;
                    if let Some(id) = &id {
                        e.pulled.insert(id.clone(), by);
                    }
                    e.pose();
                    cx.notify();
                },
                cx,
            )
        });
        let far = self.goals.iter().any(|g| g.key == limb.key && g.far);
        let reach = match far {
            true => "Out of reach: the limb is fully extended.",
            false => "Drag the orange goal in the viewport to try the limb. This is not saved.",
        };
        vec![
            ui.heading(IconName::Network, title, "Limb", vec![ui.trash(cx)], cx),
            ui.section(
                "Limb",
                None,
                vec![
                    ui.row("Name", vec![name], cx),
                    ui.row("From", vec![from], cx),
                    ui.row("To", vec![to], cx),
                    ui.row("Goal name", vec![goal], cx),
                ],
                cx,
            ),
            ui.section("Solve", None, solve, cx),
            ui.section(
                "Resting goal",
                None,
                vec![
                    ui.row("Offset", rest.into(), cx),
                    ui.note(
                        "Where the goal sits, from its bone, while no graph drives it.",
                        cx,
                    ),
                ],
                cx,
            ),
            ui.section(
                "Try it",
                None,
                vec![ui.row("Pull", pulled.into(), cx), ui.note(reach, cx)],
                cx,
            ),
        ]
    }

    /// Which way the middle joint points.
    fn bend(
        &self,
        key: &str,
        start: &str,
        pole: Option<&PoleSettings>,
        ui: &Ui<Self>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // From the limb's own first bone is the same as from nothing.
        let own = |b: Option<&str>| b.is_none() || b == Some(start);
        let now = pole.map(|p| (own(p.bone.as_deref()), p.offset));
        let towards = pole.and_then(|p| p.bone.clone()).filter(|b| b != start);
        let label = match (&now, &towards) {
            (None, _) => "As the pose does".to_string(),
            (_, Some(bone)) => format!("Towards {}", self.name(bone)),
            (Some((_, offset)), _) => {
                let known = BENDS.iter().find(|b| b.1 == *offset);
                known.map_or("Its own way".into(), |b| b.0.to_string())
            }
        };
        let (key, start) = (key.to_string(), start.to_string());
        ui.choice(
            "limb-bend",
            label,
            move |e: &mut Self, _| {
                let item = |label: String, on: bool, to: Option<PoleSettings>| {
                    let key = key.clone();
                    Item::new(label, move |e: &mut Self, w, cx| {
                        edit(e, w, cx, |m| m.set_pole(&key, to.clone()));
                    })
                    .checked(on)
                };
                let pole = |bone: Option<String>, offset| PoleSettings {
                    bone,
                    offset,
                    space: Default::default(),
                };
                let mut items = vec![item("As the pose does".into(), now.is_none(), None)];
                for (label, way) in BENDS {
                    items.push(item(
                        label.into(),
                        now == Some((true, way)),
                        Some(pole(None, way)),
                    ));
                }
                let sk = e.model.skeleton.as_ref();
                for b in sk
                    .map_or(&[][..], |s| &s.bones[..])
                    .iter()
                    .filter(|b| b.id != start)
                {
                    let on = towards.as_ref() == Some(&b.id);
                    items.push(item(
                        format!("Towards {}", b.name),
                        on,
                        Some(pole(Some(b.id.clone()), [0.0; 3])),
                    ));
                }
                items
            },
            cx,
        )
    }

    fn bone_properties(
        &self,
        bone: &str,
        ui: &Ui<Self>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let limit = self
            .model
            .limit(bone)
            .map(|l| (l.min_degrees, l.max_degrees));
        let id = bone.to_string();
        let limited = ui.switch("bone-limited", limit.is_some(), move |e, on, w, cx| {
            edit(e, w, cx, |m| {
                m.set_limit(&id, on.then_some(([-90.0, 0.0, 0.0], [90.0, 0.0, 0.0])));
                Ok(())
            });
        });
        let mut rows = vec![ui.row("Limited", vec![limited], cx)];
        if let Some((min, max)) = limit {
            let degrees = NUM.step(0.5).unit("\u{b0}");
            for i in 0..3 {
                let ends = [0, 1].map(|end| {
                    let id = bone.to_string();
                    let value = [min, max][end][i];
                    ui.number(
                        &format!("bone-limit-{i}-{end}"),
                        value,
                        degrees,
                        move |e, v, w, cx| {
                            let mut to = (min, max);
                            // One end never pushes past the other.
                            match end {
                                0 => to.0[i] = v.min(max[i]),
                                _ => to.1[i] = v.max(min[i]),
                            }
                            edit(e, w, cx, |m| {
                                m.set_limit(&id, Some(to));
                                Ok(())
                            });
                        },
                        cx,
                    )
                });
                rows.push(ui.row(["X", "Y", "Z"][i], ends.into(), cx));
            }
        }
        let id = bone.to_string();
        let root = self.model.asset().retarget_root.as_deref() == Some(bone);
        let root = ui.switch("bone-root", root, move |e, on, w, cx| {
            edit(e, w, cx, |m| {
                m.set_root(on.then_some(id.as_str()));
                Ok(())
            });
        });
        vec![
            ui.heading(IconName::SelectPoint3d, self.name(bone), "Bone", Vec::new(), cx),
            ui.section("Rotation limit", None, rows, cx),
            ui.section("Retargeting", None, vec![
                ui.row("Body root", vec![root], cx),
                ui.note("The body root carries the character's movement when animation goes to another one.", cx),
            ], cx),
            ui.note("Shift+click another bone to make a limb from here to it.", cx),
        ]
    }

    fn rig_properties(&mut self, ui: &Ui<Self>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let a = self.model.asset();
        let title = a.name.clone();
        let name = ui.text(
            "rig-name",
            &a.name,
            "Name",
            |e, v, w, cx| {
                edit(e, w, cx, |m| {
                    m.rename(&v);
                    Ok(())
                });
            },
            cx,
        );
        let root = self.bone_choice(
            "rig-root",
            a.retarget_root.as_deref(),
            ui,
            cx,
            |e, bone, w, cx| {
                edit(e, w, cx, |m| {
                    m.set_root(Some(bone));
                    Ok(())
                });
            },
        );
        let skeleton = Studio::skeleton(self);
        let status = self
            .shell
            .status_of(SkeletonAssetKind::KIND, skeleton.as_deref(), None);
        let skeleton = ui.reference(
            "rig-skeleton",
            SkeletonAssetKind::KIND,
            None,
            skeleton,
            &status,
            |e, id, w, cx| {
                edit(e, w, cx, |m| {
                    m.doc.apply("Set skeleton", |a| {
                        a.skeleton = id.as_deref().and_then(AssetRef::parse)
                    });
                    Ok(())
                });
            },
            cx,
        );
        vec![
            ui.heading(IconName::Network, title, "IK rig", Vec::new(), cx),
            ui.section(
                "Rig",
                None,
                vec![
                    ui.row("Name", vec![name], cx),
                    ui.row("Skeleton", vec![skeleton], cx),
                    ui.row("Body root", vec![root], cx),
                ],
                cx,
            ),
            used_by(self, ui, cx),
        ]
    }
}

impl Studio for IkRigEditor {
    type Model = IkRigModel;
    const KIND: Kind = Kind {
        title: "IK Rig",
        icon: IconName::Network,
        left: "Rig",
        center: "Viewport",
        bottom: None,
        assets: false,
    };

    fn model(&self) -> &IkRigModel {
        &self.model
    }
    fn model_mut(&mut self) -> &mut IkRigModel {
        &mut self.model
    }
    fn shell(&self) -> &Shell<Self> {
        &self.shell
    }
    fn shell_mut(&mut self) -> &mut Shell<Self> {
        &mut self.shell
    }

    fn left(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let list = if self.show_bones {
            self.bone_list(cx)
        } else {
            self.limb_list(cx)
        };
        let tabs = choices(
            "rig-tabs",
            vec![
                Choice {
                    icon: None,
                    label: "Limbs",
                    tip: "What is solved, in order",
                    on: !self.show_bones,
                    run: |e: &mut Self, _, _| e.show_bones = false,
                },
                Choice {
                    icon: None,
                    label: "Bones",
                    tip: "Rotation limits and the body root",
                    on: self.show_bones,
                    run: |e, _, _| e.show_bones = true,
                },
            ],
            cx,
        );
        v_flex()
            .size_full()
            .child(h_flex().px_2().pt_2().child(tabs))
            .child(list)
            .into_any_element()
    }

    fn center(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let pose = assets::pose_menu(
            self,
            self.trying.as_ref().map(|t| (t.id.clone(), t.name.clone())),
            |e, id, cx| e.try_on(id, cx),
            cx,
        );
        v_flex()
            .size_full()
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(self.stage.clone())
                    .children(self.offer_bar(cx)),
            )
            .child(play_bar(self, vec![pose], cx))
            .into_any_element()
    }

    fn right(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let ui = Ui::new(self, cx);
        let bone = self.bone().map(str::to_string);
        let rows = match (self.model.picked(), bone) {
            (Some(limb), _) => self.limb_properties(limb, &ui, cx),
            (_, Some(bone)) => self.bone_properties(&bone, &ui, cx),
            _ => self.rig_properties(&ui, cx),
        };
        v_flex()
            .id("rig-properties")
            .size_full()
            .overflow_y_scroll()
            .children(rows)
            .into_any_element()
    }

    fn span(&self) -> (f32, f32) {
        self.trying
            .as_ref()
            .map_or((1.0, 30.0), |t| (t.clip.duration, t.fps))
    }

    fn tick(&mut self, _: f32, _: &mut Window, _: &mut Context<Self>) {
        if self.clock_at != self.shell.clock.t {
            self.pose();
        }
    }

    fn menu(&self, menu: PopupMenu, me: WeakEntity<Self>) -> PopupMenu {
        menu.item(entry(&me, "Delete limb", |e, w, cx| e.delete(w, cx)))
            .item(entry(&me, "Solve sooner", |e, w, cx| e.shift(-1, w, cx)))
            .item(entry(&me, "Solve later", |e, w, cx| e.shift(1, w, cx)))
            .separator()
            .item(entry(&me, "Detect limbs from bone names", |e, w, cx| {
                e.detect(w, cx)
            }))
            .item(entry(&me, "Reset goals", |e, _, _| e.release()))
    }

    fn hints(&self) -> Vec<(&'static str, &'static str)> {
        vec![
            ("Drag a goal", "try the limb"),
            ("Click, then Shift+click", "make a limb"),
            ("R", "reset goals"),
            ("Space", "play"),
        ]
    }

    fn key(&mut self, key: &Keystroke, _: &mut Window, _: &mut Context<Self>) -> bool {
        match key.key.as_str() {
            "r" => self.release(),
            "escape" if self.offer.is_some() => self.offer = None,
            _ => return false,
        }
        true
    }

    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.model.selection.clone() {
            AnimSelection::IkLimb { id } => drop(edit(self, window, cx, |m| m.delete_limb(&id))),
            AnimSelection::Bone { id } if self.model.limit(&id).is_some() => {
                edit(self, window, cx, |m| {
                    m.set_limit(&id, None);
                    Ok(())
                });
            }
            _ => {}
        }
    }

    /// A chain's, goal's or solver's id, or a limited bone's.
    fn select_location(&mut self, at: &str, _: &mut Window, _: &mut Context<Self>) {
        let limb = self
            .model
            .limbs()
            .into_iter()
            .find(|l| l.key == at || l.chain.id == at || l.goal.is_some_and(|g| g.id == at));
        match limb.map(|l| l.key.to_string()) {
            Some(key) => self.model.pick(&key),
            None => self.model.selection = AnimSelection::Bone { id: at.to_string() },
        }
        self.pose();
    }

    fn after_change(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.follow_rig(cx);
        self.pose();
    }

    fn skeleton(&self) -> Option<String> {
        self.model
            .asset()
            .skeleton
            .as_ref()
            .map(|s| s.as_str().to_string())
    }
}
