//! Skeleton: bones, sockets and masks of one character, over the same viewport.
//! A socket is placed by dragging it; a mask is painted bone by bone.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui::*;
use plugin_editor_api::PluginError;
use pulsar_reflection::{
    AnimationGraphAssetKind, AnimationMontageAssetKind, AnimationSequenceAssetKind, AssetKind,
    SkeletalMeshAssetKind,
};
use rust_i18n::t;
use skeletal_assets::assets::AnimSeqAsset;
use skeletal_assets::runtime::graph::compile::AssetSource;
use ui::button::{Button, ButtonVariants};
use ui::confirm::Confirmation;
use ui::menu::PopupMenu;
use ui::{h_flex, v_flex, ActiveTheme, IconName, Selectable, Sizable};

use crate::anim_editors::graph_preview::ProjectAssets;
use crate::anim_editors::refs::{ProjectRefIndex, RefIndex};
use crate::anim_editors::selection::AnimSelection;
use crate::anim_editors::skeleton_model::{MaskShape, SkeletonModel};
use crate::anim_editors::store::FsStore;
use crate::core::{
    evaluate_world_transforms, hierarchy_references, Mat4, Skeleton, Transform, Vec3,
};
use crate::studio::assets;
use crate::studio::bones::{self, TreeSpec};
use crate::studio::clock::{choices, play_bar, tool, Choice};
use crate::studio::fields::{self, Item, Num, Ui, NUM};
use crate::studio::model::EditorModel;
use crate::studio::reading::with_read;
use crate::studio::rig::{self, bind_world, RigSlot};
use crate::studio::shell::{edit, entry, links, used_by, Kind, Shell, Studio};
use crate::studio::stage::{
    move_in_world, rotate_in_world, Actor, Mark, Scene, Stage, StageEv, StageSpec, Tool, World,
};
use crate::studio::surface::{alpha, hex, to_hsla, HitKey, ORANGE};

/// How a mask's weight shows on the body.
const PAINT: u32 = 0x3b82f6;
const AXES: [([f32; 3], u32); 3] = [
    ([0.13, 0.0, 0.0], 0xe2464c),
    ([0.0, 0.13, 0.0], 0x33c26a),
    ([0.0, 0.0, 0.13], 0x5794ea),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Bones,
    Sockets,
    Masks,
}

/// Assets that name a bone or a mask of this skeleton, by "bone:id" and
/// "mask:name".
type Uses = HashMap<String, Vec<(String, PathBuf)>>;

pub struct SkeletonEditor {
    model: SkeletonModel,
    shell: Shell<Self>,
    /// The mesh drawn over the bones. The bones are the document's own.
    rig: RigSlot,
    files: ProjectAssets,
    /// The clip being read to be tried on.
    reading: Option<Task<()>>,
    stage: Entity<Stage<Self>>,
    tab: Tab,
    /// The document's bones, for the generation they were read from.
    skeleton: Skeleton,
    read_at: u64,
    clip: Option<(String, Arc<AnimSeqAsset>)>,
    world: World,
    posed_at: f32,
    /// The painted mask's weight on each bone.
    weights: HashMap<String, f32>,
    uses: Uses,
    shut: HashSet<String>,
    turning: bool,
    prop: bool,
    /// The transform and its parent's place when a handle was grabbed.
    held: Option<(Transform, Option<Mat4>)>,
    checking: bool,
}

studio_panel!(SkeletonEditor, "skeleton-editor");
edits_asset!(SkeletonEditor);

impl SkeletonEditor {
    pub fn open(
        path: PathBuf,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Entity<Self>, PluginError> {
        let model = SkeletonModel::open(Arc::new(FsStore), &path)
            .map_err(|message| PluginError::Other { message })?;
        Ok(cx.new(|cx| {
            let me = cx.entity();
            let spec = StageSpec {
                scene: Self::scene,
                event: Self::on_stage,
                tools: Self::stage_tools,
            };
            let stage = Stage::new(&me, spec, cx);
            let mut shell = Shell::new(&path, cx);
            shell.window = Some(window.window_handle());
            plugin_editor_api::track_asset(cx);
            shell.live(&stage);
            let files = ProjectAssets::new(&shell.root);
            let mut this = Self {
                skeleton: model.asset().skeleton(),
                read_at: model.generation(),
                model,
                shell,
                rig: RigSlot::default(),
                files,
                reading: None,
                stage,
                tab: Tab::Bones,
                clip: None,
                world: World::new(),
                posed_at: 0.0,
                weights: HashMap::new(),
                uses: Uses::new(),
                shut: HashSet::new(),
                turning: false,
                prop: true,
                held: None,
                checking: false,
            };
            this.follow_mesh(cx);
            this.find_uses(cx);
            this.pose();
            this
        }))
    }

    fn follow_mesh(&mut self, cx: &mut Context<Self>) {
        let id = Some(self.model.asset_id());
        let mesh = self
            .model
            .asset()
            .preview_mesh
            .as_ref()
            .map(|m| m.as_str().to_string());
        rig::follow(
            self,
            |e| &mut e.rig,
            id,
            mesh,
            |e, cx| {
                if e.rig.fresh {
                    e.stage.update(cx, |s, _| s.refit());
                }
            },
            cx,
        );
    }

    /// Look through the clips, montages and graphs of this skeleton, once.
    fn find_uses(&mut self, cx: &mut Context<Self>) {
        let (root, own) = (self.shell.root.clone(), self.model.asset_id());
        cx.spawn(async move |me, cx| {
            let work = cx
                .background_executor()
                .spawn(async move { uses(&root, &own) });
            let found = work.await;
            let _ = me.update(cx, |e, cx| {
                e.uses = found;
                cx.notify();
            });
        })
        .detach();
    }

    /// Show the bones in `clip` once it is read.
    fn try_on(&mut self, clip: Option<&str>, cx: &mut Context<Self>) {
        let id = clip.map(str::to_string);
        let wanted = id
            .iter()
            .map(|id| {
                (
                    pulsar_reflection::AnimationSequenceAssetKind::KIND,
                    id.clone(),
                )
            })
            .collect();
        self.reading = with_read(
            |e| Some(&e.files),
            self,
            wanted,
            cx,
            move |e, _| e.wear_clip(id.as_deref()),
        );
    }

    fn wear_clip(&mut self, clip: Option<&str>) {
        self.clip = clip.and_then(|id| Some((id.to_string(), self.files.sequence(id)?)));
        self.shell.clock.t = 0.0;
        self.shell.clock.playing = self.clip.is_some();
        self.pose();
    }

    fn pose(&mut self) {
        if self.read_at != self.model.generation() {
            self.read_at = self.model.generation();
            self.skeleton = self.model.asset().skeleton();
        }
        self.posed_at = self.shell.clock.t;
        self.world = match &self.clip {
            Some((_, a)) => evaluate_world_transforms(&self.skeleton, &a.clip, self.posed_at),
            None => bind_world(&self.skeleton),
        };
        let ids = self.skeleton.bones.iter().map(|b| b.id.clone());
        self.weights = ids.zip(self.model.weights()).collect();
    }

    /// Whether clips or meshes hold on to the bones' rest pose.
    fn locked(&self) -> bool {
        !self.shell.derived.read || !self.shell.derived.used_by.is_empty()
    }

    fn name(&self, bone: &str) -> String {
        self.skeleton
            .bone(bone)
            .map_or(bone.to_string(), |b| b.name.clone())
    }

    fn picked_bone(&self) -> Option<String> {
        self.model.bone().map(|b| b.id.clone())
    }

    fn show(&mut self, tab: Tab) {
        self.tab = tab;
        let socket = self
            .model
            .asset()
            .sockets
            .iter()
            .next()
            .map(|s| s.id.clone());
        match (tab, socket) {
            (Tab::Sockets, Some(id)) if self.model.socket().is_none() => {
                self.model.selection = AnimSelection::Socket { id }
            }
            (Tab::Sockets, _) => {}
            _ if self.model.socket().is_some() => self.model.selection = AnimSelection::None,
            _ => {}
        }
    }

    // ---- viewport ---------------------------------------------------------

    fn scene(&self) -> Scene<'_> {
        let mut scene = Scene::default();
        let mut actor = Actor::new(&self.skeleton, &self.world);
        actor.mesh = self.rig.rig.as_ref().and_then(|r| r.mesh.as_ref());
        let bone = match &self.model.selection {
            AnimSelection::Bone { id } => Some(id.as_str()),
            _ => None,
        };
        actor.selected = bone;
        if self.tab == Tab::Masks && self.model.painted().is_some() {
            actor.tint = Some((&self.weights, hex(PAINT)));
        }
        scene.actors.push(actor);
        let tool = if self.turning {
            Tool::Rotate
        } else {
            Tool::Move
        };
        let still = self.clip.is_none() && !self.locked();
        if let Some(at) = bone
            .filter(|_| self.tab == Tab::Bones && still)
            .and_then(|b| self.world.get(b))
        {
            scene.gizmo = Some((at.transform_point(Vec3::ZERO), tool));
        }
        if self.tab != Tab::Sockets {
            return scene;
        }
        let picked = self.model.socket().map(|s| s.id.as_str());
        for (i, socket) in self.model.asset().sockets.iter().enumerate() {
            let Some(bone) = self.world.get(&socket.bone_id) else {
                continue;
            };
            let place = bone.mul(&socket.local_transform.to_matrix());
            let at = place.transform_point(Vec3::ZERO);
            let on = picked == Some(&socket.id);
            if on {
                let to = |[x, y, z]: [f32; 3]| place.transform_point(Vec3::new(x, y, z));
                if self.prop {
                    let (a, b) = (to([0.0, -0.12, 0.0]), to([0.0, 0.72, 0.0]));
                    scene.lines.push((a, b, 9.0, alpha(hex(0xfdba74), 0.4)));
                }
                for (axis, color) in AXES {
                    scene.lines.push((at, to(axis), 2.5, hex(color)));
                }
                if self.turning {
                    scene.gizmo = Some((at, Tool::Rotate));
                }
            }
            scene.marks.push(Mark {
                key: HitKey::new("socket", i as u32, 0),
                at,
                color: hex(ORANGE),
                size: if on { 8.0 } else { 6.5 },
                active: on,
                label: on.then(|| socket.name.clone()),
            });
        }
        scene
    }

    fn on_stage(&mut self, ev: StageEv, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            StageEv::Pick(Some((_, bone)), _) => {
                if self.tab == Tab::Sockets {
                    self.tab = Tab::Bones;
                }
                self.reveal(&bone);
                self.model.selection = AnimSelection::Bone { id: bone };
            }
            StageEv::Pick(None, _) => self.model.selection = AnimSelection::None,
            StageEv::Click(key) => self.pick_socket(key.a as usize),
            StageEv::Drag(key, to) => {
                self.pick_socket(key.a as usize);
                let Some(socket) = self.model.socket().cloned() else {
                    return;
                };
                let Some(bone) = self.world.get(&socket.bone_id) else {
                    return;
                };
                let at = bone.inverse().transform_point(to);
                self.move_socket(&socket.id, window, cx, |t| t.translation = at);
            }
            StageEv::Begin => {
                self.held = match (self.model.socket(), self.model.bone()) {
                    (Some(s), _) => Some((
                        s.local_transform.clone(),
                        self.world.get(&s.bone_id).copied(),
                    )),
                    (_, Some(b)) => {
                        let parent = b.parent.as_ref().and_then(|p| self.world.get(p).copied());
                        Some((b.bind_transform.clone(), parent))
                    }
                    _ => None,
                };
            }
            StageEv::Move(by) => self.turn(window, cx, |p, t| move_in_world(p, t, by)),
            StageEv::Rotate(axis, deg) => {
                self.turn(window, cx, |p, t| rotate_in_world(p, t, axis, deg))
            }
            StageEv::End => {
                self.held = None;
                self.model.doc.end_gesture();
            }
        }
        cx.notify();
    }

    fn pick_socket(&mut self, i: usize) {
        let id = self
            .model
            .asset()
            .sockets
            .iter()
            .nth(i)
            .map(|s| s.id.clone());
        if let Some(id) = id {
            self.model.selection = AnimSelection::Socket { id };
        }
    }

    /// Set what is held from where it was when it was grabbed.
    fn turn(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        to: impl FnOnce(Option<&Mat4>, &Transform) -> Transform,
    ) {
        let Some((from, parent)) = &self.held else {
            return;
        };
        let to = to(parent.as_ref(), from);
        match self.model.selection.clone() {
            AnimSelection::Socket { id } => self.move_socket(&id, window, cx, |t| *t = to),
            AnimSelection::Bone { id } => drop(edit(self, window, cx, |m| m.set_rest(&id, to))),
            _ => {}
        }
    }

    fn move_socket(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Transform),
    ) {
        edit(self, window, cx, |m| {
            m.edit_socket(id, "SkeletalEditor.Skeleton.MoveSocket", |s| {
                f(&mut s.local_transform)
            })
        });
    }

    /// Unfold the tree down to a bone.
    fn reveal(&mut self, bone: &str) {
        let mut at = self.skeleton.bone(bone).and_then(|b| b.parent.clone());
        while let Some(id) = at {
            self.shut.remove(&id);
            at = self.skeleton.bone(&id).and_then(|b| b.parent.clone());
        }
    }

    fn stage_tools(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let sockets = self.tab == Tab::Sockets;
        let bones = self.tab == Tab::Bones && !self.locked();
        let mut tools = Vec::new();
        if sockets || bones {
            tools.push(
                tool(
                    "k-move",
                    IconName::Drag,
                    t!("SkeletalEditor.Skeleton.Move").to_string(),
                    cx,
                    |e, _, _| e.turning = false,
                )
                .xsmall()
                .selected(!self.turning)
                .into_any_element(),
            );
            tools.push(
                tool(
                    "k-turn",
                    IconName::Refresh,
                    t!("SkeletalEditor.Skeleton.Rotate").to_string(),
                    cx,
                    |e, _, _| e.turning = true,
                )
                .xsmall()
                .selected(self.turning)
                .into_any_element(),
            );
        }
        if sockets {
            tools.push(
                tool(
                    "k-prop",
                    IconName::Eye,
                    t!("SkeletalEditor.Skeleton.ShowAPlaceholderPropInThe").to_string(),
                    cx,
                    |e, _, _| e.prop ^= true,
                )
                .xsmall()
                .selected(self.prop)
                .into_any_element(),
            );
        }
        tools
    }

    // ---- changes other assets must agree to -------------------------------

    /// Delete a bone's branch, or hang it from another bone, once nothing in
    /// the project is found that would break. The check reads every asset, so
    /// it runs in the background.
    fn restructure(
        &mut self,
        id: String,
        parent: Option<Option<String>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.checking {
            return;
        }
        let moved = parent
            .as_ref()
            .map(|p| self.model.can_hang(&id, p.as_deref()));
        let affected = moved
            .unwrap_or(Ok(()))
            .and_then(|()| self.model.branch(&id));
        let affected = match affected {
            Ok(affected) => affected,
            Err(why) => {
                self.shell.status = Some(why);
                return cx.notify();
            }
        };
        let bones = affected.len();
        let sockets = &self.model.asset().sockets;
        let sockets = sockets
            .iter()
            .filter(|s| affected.contains(&s.bone_id))
            .count();
        self.checking = true;
        self.shell.status =
            Some(t!("SkeletalEditor.Skeleton.CheckingWhatUsesTheseBones").to_string());
        let (root, own) = (self.shell.root.clone(), self.model.asset().id.clone());
        let made = self.model.generation();
        let hang = parent.is_some();
        cx.spawn_in(window, async move |me, cx| {
            let work = cx
                .background_executor()
                .spawn(async move { hierarchy_references::check(&root, &own, &affected, hang) });
            let checked = work.await;
            let _ = me.update_in(cx, |e, window, cx| {
                e.checking = false;
                let checked = checked.and_then(|()| {
                    let same = e.model.generation() == made;
                    same.then_some(()).ok_or(
                        t!("SkeletalEditor.Skeleton.TheSkeletonChangedMeanwhileTryAgain")
                            .to_string(),
                    )
                });
                match (checked, parent) {
                    (Err(why), _) => e.shell.status = Some(why),
                    (Ok(()), Some(parent)) => {
                        edit(e, window, cx, |m| m.reparent(&id, parent.as_deref()));
                    }
                    (Ok(()), None) if bones > 1 => {
                        e.confirm_delete(id, bones, sockets, made, window, cx)
                    }
                    (Ok(()), None) => e.delete_branch(&id, window, cx),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn confirm_delete(
        &mut self,
        id: String,
        bones: usize,
        sockets: usize,
        checked_at: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let what = Confirmation::new(t!("SkeletalEditor.DeleteBranch.Title").to_string())
            .message(
                t!(
                    "SkeletalEditor.DeleteBranch.Message",
                    bones = bones,
                    sockets = sockets
                )
                .to_string(),
            )
            .ok_text(t!("SkeletalEditor.DeleteBranch.Delete").to_string())
            .danger();
        self.shell
            .confirm
            .ask(what, window, cx, move |e, window, cx| {
                // What uses these bones was checked for the skeleton as it was.
                if e.model.generation() == checked_at {
                    e.delete_branch(&id, window, cx);
                } else {
                    e.shell.status = Some(t!("SkeletalEditor.Changed").to_string());
                }
                cx.notify();
            });
    }

    fn delete_branch(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let mut gone = 0;
        if edit(self, window, cx, |m| m.delete_branch(id).map(|n| gone = n)) && gone > 1 {
            self.shell.status = Some(
                t!(
                    "SkeletalEditor.Skeleton.DeletedGoneBonesUndoBringsThem",
                    gone = gone
                )
                .to_string(),
            );
        }
    }

    fn add_bone(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tab = Tab::Bones;
        let parent = self
            .picked_bone()
            .or_else(|| self.skeleton.bones.first().map(|b| b.id.clone()));
        edit(self, window, cx, |m| m.add_bone(parent));
        if let Some(bone) = self.picked_bone() {
            self.reveal(&bone);
        }
    }

    fn add_socket(&mut self, bone: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let of_socket = self.model.socket().map(|s| s.bone_id.clone());
        let first = self.skeleton.bones.first().map(|b| b.id.clone());
        if let Some(bone) = bone.or(of_socket).or(first) {
            self.tab = Tab::Sockets;
            edit(self, window, cx, |m| m.add_socket(bone));
        }
    }

    // ---- left -------------------------------------------------------------

    fn tree(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let query = self.shell.query(cx);
        let painting = self.tab == Tab::Masks;
        let spec = TreeSpec {
            selected: self.picked_bone(),
            pick: |e: &mut Self, id, _, _, _| e.model.selection = AnimSelection::Bone { id },
            fold: |e| &mut e.shut,
            trail: painting.then(|| {
                Rc::new(|e: &Self, bone: &str, cx: &App| {
                    let theme = cx.theme();
                    let weight = e.weights.get(bone).copied().unwrap_or(0.0);
                    let own = e.model.own_weight(bone).is_some();
                    let color = to_hsla(hex(PAINT));
                    let color = if own { color } else { color.opacity(0.45) };
                    let bar = div()
                        .w(px(34.0))
                        .h(px(4.0))
                        .rounded(px(2.0))
                        .bg(theme.secondary)
                        .child(
                            div()
                                .h_full()
                                .rounded(px(2.0))
                                .w(relative(weight))
                                .bg(color),
                        );
                    let text = div()
                        .w(px(26.0))
                        .text_right()
                        .text_color(if own {
                            theme.foreground
                        } else {
                            theme.muted_foreground
                        })
                        .child(format!("{:.0}", weight * 100.0));
                    Some(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(bar)
                            .child(text)
                            .into_any_element(),
                    )
                }) as Rc<dyn Fn(&Self, &str, &App) -> Option<AnyElement>>
            }),
            menu: Some(Rc::new(|menu, bone, me| {
                let (below, socket, gone) = (bone.clone(), bone.clone(), bone);
                menu.item(entry(
                    &me,
                    t!("SkeletalEditor.Skeleton.AddABoneBelow").to_string(),
                    move |e: &mut Self, w, cx| {
                        e.model.selection = AnimSelection::Bone { id: below.clone() };
                        e.add_bone(w, cx);
                    },
                ))
                .item(entry(
                    &me,
                    t!("SkeletalEditor.Skeleton.AddASocketHere").to_string(),
                    move |e, w, cx| e.add_socket(Some(socket.clone()), w, cx),
                ))
                .separator()
                .item(entry(
                    &me,
                    t!("SkeletalEditor.Skeleton.DeleteWithAllBelowIt").to_string(),
                    move |e, w, cx| e.restructure(gone.clone(), None, w, cx),
                ))
            })),
        };
        let rows = bones::rows(&self.skeleton, &self.shut, &query);
        let tree = bones::tree(rows, spec, cx);
        div().flex_1().min_h_0().child(tree).into_any_element()
    }

    fn socket_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let picked = self.model.socket().map(|s| s.id.as_str());
        let ui = Ui::new(self, cx);
        let cards: Vec<AnyElement> = self
            .model
            .asset()
            .sockets
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let on = picked == Some(&s.id);
                v_flex()
                    .id(("socket", i))
                    .w_full()
                    .px_2()
                    .py_1p5()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(if on { theme.blue } else { theme.border })
                    .bg(if on {
                        theme.blue.opacity(0.18)
                    } else {
                        theme.secondary.opacity(0.4)
                    })
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.secondary))
                    .on_click(cx.listener(move |e, _, _, cx| {
                        e.pick_socket(i);
                        cx.notify();
                    }))
                    .child(div().text_sm().truncate().child(s.name.clone()))
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .truncate()
                            .child(format!("on {}", self.name(&s.bone_id))),
                    )
                    .into_any_element()
            })
            .collect();
        let empty = cards.is_empty();
        v_flex()
            .id("sockets")
            .flex_1()
            .min_h_0()
            .p_2()
            .gap_1p5()
            .overflow_y_scroll()
            .children(cards)
            .children(empty.then(|| {
                ui.note(
                    t!("SkeletalEditor.Skeleton.ASocketIsAPlaceOn").to_string(),
                    cx,
                )
            }))
            .into_any_element()
    }

    fn mask_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let ui = Ui::new(self, cx);
        let now = self
            .model
            .painted()
            .map_or(t!("SkeletalEditor.Skeleton.NoMasksYet").to_string(), |m| {
                m.name.clone()
            });
        let pick = ui.choice(
            "mask-pick",
            now,
            |e: &mut Self, _| {
                let at = e.model.mask;
                let masks = e.model.asset().masks.iter().enumerate();
                masks
                    .map(|(i, m)| {
                        Item::new(m.name.clone(), move |e: &mut Self, _, cx| {
                            e.model.mask = i;
                            e.pose();
                            cx.notify();
                        })
                        .checked(i == at)
                    })
                    .collect()
            },
            cx,
        );
        h_flex()
            .px_2()
            .pt_2()
            .gap_1()
            .child(div().flex_1().min_w_0().child(pick))
            .into_any_element()
    }

    // ---- properties -------------------------------------------------------

    /// Position and rotation, and scale for what has one.
    fn transform_rows(
        &self,
        key: &str,
        now: &Transform,
        ui: &Ui<Self>,
        cx: &mut Context<Self>,
        set: impl Fn(&mut Self, Transform, &mut Window, &mut Context<Self>) + Clone + 'static,
    ) -> Vec<AnyElement> {
        type Part = fn(&mut Transform) -> &mut Vec3;
        let parts: [(&str, Part, Num); 2] = [
            (
                "SkeletalEditor.Skeleton.Position",
                |t| &mut t.translation,
                NUM.step(0.002),
            ),
            (
                "SkeletalEditor.Skeleton.Rotation",
                |t| &mut t.rotation,
                NUM.step(0.5),
            ),
        ];
        parts
            .into_iter()
            .map(|(label, part, num)| {
                let value = part(&mut now.clone()).to_array();
                let fields = [0, 1, 2].map(|i| {
                    let (now, set) = (now.clone(), set.clone());
                    ui.number(
                        &format!("{key}-{label}-{i}"),
                        value[i],
                        num.axis(i),
                        move |e, v, w, cx| {
                            let (mut to, mut value) = (now.clone(), value);
                            value[i] = v;
                            *part(&mut to) = Vec3::new(value[0], value[1], value[2]);
                            set(e, to, w, cx);
                        },
                        cx,
                    )
                });
                ui.row(&t!(label), fields.into(), cx)
            })
            .collect()
    }

    fn bone_choice(
        &self,
        key: &str,
        now: Option<&str>,
        none: Option<&'static str>,
        ui: &Ui<Self>,
        cx: &mut Context<Self>,
        set: impl Fn(&mut Self, Option<String>, &mut Window, &mut Context<Self>) + Clone + 'static,
    ) -> AnyElement {
        let label = now.map_or_else(
            || t!(none.unwrap_or("SkeletalEditor.Skeleton.None")).to_string(),
            |b| self.name(b),
        );
        let now = now.map(str::to_string);
        ui.choice(
            key,
            label,
            move |e: &mut Self, _| {
                let clear = none.map(|label| {
                    let set = set.clone();
                    Item::new(t!(label).to_string(), move |e: &mut Self, w, cx| {
                        set(e, None, w, cx)
                    })
                    .checked(now.is_none())
                });
                let bones = e.skeleton.bones.iter().map(|b| {
                    let (set, id) = (set.clone(), b.id.clone());
                    let on = now.as_ref() == Some(&b.id);
                    Item::new(b.name.clone(), move |e: &mut Self, w, cx| {
                        set(e, Some(id.clone()), w, cx)
                    })
                    .checked(on)
                });
                clear.into_iter().chain(bones).collect()
            },
            cx,
        )
    }

    fn users(&self, what: &str) -> Vec<(String, PathBuf)> {
        self.uses.get(what).cloned().unwrap_or_default()
    }

    fn bone_properties(&self, ui: &Ui<Self>, cx: &mut Context<Self>) -> Option<Vec<AnyElement>> {
        let bone = self.model.bone()?.clone();
        let id = bone.id.clone();
        let name = ui.text(
            "bone-name",
            &bone.name,
            &t!("SkeletalEditor.Skeleton.Name"),
            move |e, v, w, cx| {
                edit(e, w, cx, |m| m.rename_bone(&id, v));
            },
            cx,
        );
        let id = bone.id.clone();
        let parent = self.bone_choice(
            "bone-parent",
            bone.parent.as_deref(),
            Some("SkeletalEditor.Skeleton.None"),
            ui,
            cx,
            move |e, to, w, cx| e.restructure(id.clone(), Some(to), w, cx),
        );
        let id = bone.id.clone();
        let gone = Button::new("bone-delete")
            .icon(IconName::Trash)
            .ghost()
            .xsmall()
            .tooltip(t!("SkeletalEditor.Skeleton.DeleteWithAllBelowItDel").to_string())
            .on_click(cx.listener(move |e, _, w, cx| e.restructure(id.clone(), None, w, cx)))
            .into_any_element();
        let rest = if self.locked() {
            let t = &bone.bind_transform;
            let show = |v: Vec3, digits: usize| {
                let [x, y, z] = v.to_array();
                div()
                    .text_xs()
                    .child(format!("{x:.digits$},  {y:.digits$},  {z:.digits$}"))
                    .into_any_element()
            };
            vec![
                ui.row(
                    &t!("SkeletalEditor.Skeleton.Position"),
                    vec![show(t.translation, 3)],
                    cx,
                ),
                ui.row(
                    &t!("SkeletalEditor.Skeleton.Rotation"),
                    vec![show(t.rotation, 1)],
                    cx,
                ),
                ui.note(
                    t!("SkeletalEditor.Skeleton.LockedWhileClipsOrMeshesUse").to_string(),
                    cx,
                ),
            ]
        } else {
            let id = bone.id.clone();
            self.transform_rows("rest", &bone.bind_transform, ui, cx, move |e, to, w, cx| {
                edit(e, w, cx, |m| m.set_rest(&id, to));
            })
        };
        let users = self.users(&format!("bone:{}", bone.id));
        Some(vec![
            ui.heading(
                IconName::SelectPoint3d,
                bone.name.clone(),
                t!("SkeletalEditor.Skeleton.Bone").to_string(),
                vec![gone],
                cx,
            ),
            ui.section(
                t!("SkeletalEditor.Skeleton.Bone").to_string(),
                None,
                vec![
                    ui.row(&t!("SkeletalEditor.Skeleton.Name"), vec![name], cx),
                    ui.row(&t!("SkeletalEditor.Skeleton.Parent"), vec![parent], cx),
                    ui.note(
                        t!("SkeletalEditor.Skeleton.RenamingKeepsTheBoneSId").to_string(),
                        cx,
                    ),
                ],
                cx,
            ),
            ui.section(
                t!("SkeletalEditor.Skeleton.RestPose").to_string(),
                None,
                rest,
                cx,
            ),
            links(
                t!("SkeletalEditor.Skeleton.AnimatedBy").to_string(),
                t!("SkeletalEditor.Skeleton.NoClipMovesThisBone").to_string(),
                users,
                ui,
                cx,
            ),
        ])
    }

    fn socket_properties(&self, ui: &Ui<Self>, cx: &mut Context<Self>) -> Option<Vec<AnyElement>> {
        let socket = self.model.socket()?.clone();
        let id = socket.id.clone();
        let name = ui.text(
            "socket-name",
            &socket.name,
            &t!("SkeletalEditor.Skeleton.Name"),
            move |e, v, w, cx| {
                edit(e, w, cx, |m| {
                    m.edit_socket(&id, "SkeletalEditor.Skeleton.RenameSocket", |s| {
                        s.name = v.trim().to_string()
                    })
                });
            },
            cx,
        );
        let id = socket.id.clone();
        let bone = self.bone_choice(
            "socket-bone",
            Some(&socket.bone_id),
            None,
            ui,
            cx,
            move |e, to, w, cx| {
                if let Some(to) = to {
                    edit(e, w, cx, |m| {
                        m.edit_socket(&id, "SkeletalEditor.Skeleton.MoveToAnotherBone", |s| {
                            s.bone_id = to
                        })
                    });
                }
            },
        );
        let mut rows = vec![
            ui.row(&t!("SkeletalEditor.Skeleton.Name"), vec![name], cx),
            ui.row(&t!("SkeletalEditor.Skeleton.OnBone"), vec![bone], cx),
        ];
        let id = socket.id.clone();
        rows.extend(self.transform_rows(
            "socket",
            &socket.local_transform,
            ui,
            cx,
            move |e, to, w, cx| e.move_socket(&id, w, cx, |t| *t = to),
        ));
        let prop = ui.switch("socket-prop", self.prop, |e, on, _, cx| {
            e.prop = on;
            cx.notify();
        });
        Some(vec![
            ui.heading(
                IconName::MapPin,
                socket.name.clone(),
                t!("SkeletalEditor.Skeleton.Socket").to_string(),
                vec![ui.trash(cx)],
                cx,
            ),
            ui.section(
                t!("SkeletalEditor.Skeleton.Socket").to_string(),
                None,
                rows,
                cx,
            ),
            ui.section(
                t!("SkeletalEditor.Skeleton.Preview").to_string(),
                None,
                vec![
                    ui.row(&t!("SkeletalEditor.Skeleton.Prop"), vec![prop], cx),
                    ui.note(
                        t!("SkeletalEditor.Skeleton.TheStickOnlyShowsHowA").to_string(),
                        cx,
                    ),
                ],
                cx,
            ),
        ])
    }

    fn mask_properties(&self, ui: &Ui<Self>, cx: &mut Context<Self>) -> Option<Vec<AnyElement>> {
        let mask = self.model.painted()?.clone();
        let reached = self.weights.values().filter(|w| **w > 0.0).count();
        let kind = t!(
            "SkeletalEditor.Skeleton.MaskReachesReachedOfWeightsBones",
            reached = reached,
            weights = self.weights.len()
        )
        .to_string();
        let gone = Button::new("mask-delete")
            .icon(IconName::Trash)
            .ghost()
            .xsmall()
            .tooltip(t!("SkeletalEditor.Skeleton.DeleteThisMask").to_string())
            .on_click(cx.listener(|e, _, w, cx| {
                edit(e, w, cx, |m| m.delete_mask());
            }))
            .into_any_element();
        let mut out = vec![ui.heading(IconName::User, mask.name.clone(), kind, vec![gone], cx)];
        let unit = Num::range(0.0, 1.0).step(0.01);
        match self.model.bone().cloned() {
            Some(bone) => {
                let id = bone.id.clone();
                let now = self.weights.get(&bone.id).copied().unwrap_or(0.0);
                let weight = ui.slider(
                    &format!("paint-{id}"),
                    now,
                    unit,
                    move |e, v, w, cx| {
                        edit(e, w, cx, |m| m.paint(&id, v));
                    },
                    cx,
                );
                let mut rows =
                    vec![ui.row(&t!("SkeletalEditor.Skeleton.Weight"), vec![weight], cx)];
                if self.model.own_weight(&bone.id).is_some() {
                    let id = bone.id.clone();
                    let follow = Button::new("mask-follow")
                        .label(t!("SkeletalEditor.Skeleton.FollowItsParentAgain").to_string())
                        .outline()
                        .xsmall()
                        .on_click(cx.listener(move |e, _, w, cx| {
                            edit(e, w, cx, |m| m.unpaint(&id));
                        }));
                    rows.push(ui.row("", vec![follow.into_any_element()], cx));
                } else {
                    rows.push(ui.note(
                        t!("SkeletalEditor.Skeleton.FollowsItsParentMoveTheSlider").to_string(),
                        cx,
                    ));
                }
                out.push(ui.section(
                    t!("SkeletalEditor.Skeleton.NameAndBelow", name = bone.name).to_string(),
                    None,
                    rows,
                    cx,
                ));
            }
            None => out.push(ui.note(
                t!("SkeletalEditor.Skeleton.ClickABoneToSetHow").to_string(),
                cx,
            )),
        }
        let name = ui.text(
            "mask-name",
            &mask.name,
            &t!("SkeletalEditor.Skeleton.Name"),
            |e, v, w, cx| {
                edit(e, w, cx, |m| m.rename_mask(&v));
            },
            cx,
        );
        let rest = ui.slider(
            "mask-rest",
            mask.spec.default_weight,
            unit,
            |e, v, w, cx| {
                edit(e, w, cx, |m| m.set_other_bones(v));
            },
            cx,
        );
        let start = |id: &'static str,
                     label: String,
                     run: fn(&mut SkeletonModel) -> Result<(), String>,
                     cx: &mut Context<Self>| {
            Button::new(id)
                .label(label)
                .outline()
                .xsmall()
                .on_click(cx.listener(move |e, _, w, cx| {
                    edit(e, w, cx, run);
                }))
        };
        let shapes = h_flex()
            .px_3()
            .py_1()
            .gap_1()
            .flex_wrap()
            .child(start(
                "m-whole",
                t!("SkeletalEditor.Skeleton.WholeBody").to_string(),
                |m| m.shape(MaskShape::WholeBody),
                cx,
            ))
            .child(start(
                "m-upper",
                t!("SkeletalEditor.Skeleton.UpperBody").to_string(),
                |m| m.shape(MaskShape::UpperBody),
                cx,
            ))
            .child(start(
                "m-invert",
                t!("SkeletalEditor.Skeleton.Invert").to_string(),
                |m| m.invert(),
                cx,
            ))
            .child(start(
                "m-clear",
                t!("SkeletalEditor.Skeleton.Clear").to_string(),
                |m| m.shape(MaskShape::Nothing),
                cx,
            ));
        out.push(ui.section(
            t!("SkeletalEditor.Skeleton.Mask").to_string(),
            None,
            vec![
                ui.row(&t!("SkeletalEditor.Skeleton.Name"), vec![name], cx),
                ui.row(&t!("SkeletalEditor.Skeleton.OtherBones"), vec![rest], cx),
                shapes.into_any_element(),
            ],
            cx,
        ));
        let users = self.users(&format!("mask:{}", mask.name));
        if !users.is_empty() {
            out.push(ui.note(
                t!("SkeletalEditor.Skeleton.TheseFindTheMaskByIts").to_string(),
                cx,
            ));
        }
        out.push(links(
            t!("SkeletalEditor.Skeleton.UsedBy").to_string(),
            t!("SkeletalEditor.Skeleton.NoMontageOrGraphUsesThis").to_string(),
            users,
            ui,
            cx,
        ));
        Some(out)
    }

    fn skeleton_properties(&self, ui: &Ui<Self>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let a = self.model.asset();
        let title = self
            .model
            .path()
            .file_stem()
            .map(|n| n.to_string_lossy().to_string());
        let mesh = a.preview_mesh.as_ref().map(|m| m.as_str().to_string());
        let own = Some(self.model.asset_id());
        let status =
            self.shell
                .status_of(SkeletalMeshAssetKind::KIND, mesh.as_deref(), own.as_deref());
        let mesh = ui.reference(
            "skeleton-mesh",
            SkeletalMeshAssetKind::KIND,
            own,
            mesh,
            &status,
            |e, id, w, cx| {
                edit(e, w, cx, |m| m.set_preview(id));
            },
            cx,
        );
        let count = |n: usize| div().text_xs().child(n.to_string()).into_any_element();
        vec![
            ui.heading(
                IconName::SelectPoint3d,
                title.unwrap_or_default(),
                t!("SkeletalEditor.Skeleton.Skeleton").to_string(),
                Vec::new(),
                cx,
            ),
            ui.section(
                t!("SkeletalEditor.Skeleton.Skeleton").to_string(),
                None,
                vec![
                    ui.row(
                        &t!("SkeletalEditor.Skeleton.Bones"),
                        vec![count(a.bones.len())],
                        cx,
                    ),
                    ui.row(
                        &t!("SkeletalEditor.Skeleton.Sockets"),
                        vec![count(a.sockets.iter().count())],
                        cx,
                    ),
                    ui.row(
                        &t!("SkeletalEditor.Skeleton.Masks"),
                        vec![count(a.masks.len())],
                        cx,
                    ),
                    ui.row(&t!("SkeletalEditor.Skeleton.ShownWith"), vec![mesh], cx),
                ],
                cx,
            ),
            used_by(self, ui, cx),
        ]
    }
}

/// What the project's clips, montages and graphs name of skeleton `own`.
fn uses(root: &std::path::Path, own: &str) -> Uses {
    fn masks(value: &serde_json::Value, out: &mut HashSet<String>) {
        match value {
            serde_json::Value::Object(map) => {
                if let Some(name) = map.get("profile").and_then(|v| v.as_str()) {
                    out.insert(format!("mask:{name}"));
                }
                map.values().for_each(|v| masks(v, out));
            }
            serde_json::Value::Array(list) => list.iter().for_each(|v| masks(v, out)),
            _ => {}
        }
    }
    let (files, index) = (ProjectAssets::new(root), ProjectRefIndex::new(root));
    let mut found = Uses::new();
    for kind in [
        AnimationSequenceAssetKind::KIND,
        AnimationMontageAssetKind::KIND,
        AnimationGraphAssetKind::KIND,
    ] {
        for asset in index.candidates(kind) {
            if asset.primary_skeleton.as_deref() != Some(own) {
                continue;
            }
            let mut names = HashSet::new();
            if kind == AnimationSequenceAssetKind::KIND {
                let tracks = files
                    .sequence(&asset.id)
                    .map(|a| a.clip.tracks.clone())
                    .unwrap_or_default();
                names.extend(tracks.iter().map(|t| format!("bone:{}", t.bone_id)));
            } else {
                let montage = files
                    .montage(&asset.id)
                    .and_then(|a| serde_json::to_value(&*a).ok());
                let value = montage.or_else(|| {
                    files
                        .graph(&asset.id)
                        .and_then(|a| serde_json::to_value(&*a).ok())
                });
                masks(&value.unwrap_or_default(), &mut names);
            }
            let Some(path) = (!names.is_empty())
                .then(|| index.locate_path(kind, &asset.id))
                .flatten()
            else {
                continue;
            };
            for name in names {
                found
                    .entry(name)
                    .or_default()
                    .push((asset.name.clone(), path.clone()));
            }
        }
    }
    found
}

impl Studio for SkeletonEditor {
    type Model = SkeletonModel;
    const KIND: Kind = Kind {
        title: "SkeletalEditor.Skeleton.Skeleton",
        icon: IconName::SelectPoint3d,
        left: "SkeletalEditor.Skeleton.Skeleton",
        center: "SkeletalEditor.Skeleton.Viewport",
        bottom: None,
        assets: false,
    };

    fn model(&self) -> &SkeletonModel {
        &self.model
    }
    fn model_mut(&mut self) -> &mut SkeletonModel {
        &mut self.model
    }
    fn shell(&self) -> &Shell<Self> {
        &self.shell
    }
    fn shell_mut(&mut self) -> &mut Shell<Self> {
        &mut self.shell
    }

    fn left(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let tab =
            |label, tip, to: Tab, run: fn(&mut Self, &mut Window, &mut Context<Self>)| Choice {
                icon: None,
                label,
                tip,
                on: self.tab == to,
                run,
            };
        let tabs = choices(
            "skeleton-tabs",
            vec![
                tab(
                    t!("SkeletalEditor.Skeleton.Bones").to_string(),
                    t!("SkeletalEditor.Skeleton.TheHierarchyAndRestPose").to_string(),
                    Tab::Bones,
                    |e, _, _| e.show(Tab::Bones),
                ),
                tab(
                    t!("SkeletalEditor.Skeleton.Sockets").to_string(),
                    t!("SkeletalEditor.Skeleton.WhereThingsAreAttached").to_string(),
                    Tab::Sockets,
                    |e, _, _| e.show(Tab::Sockets),
                ),
                tab(
                    t!("SkeletalEditor.Skeleton.Masks").to_string(),
                    t!("SkeletalEditor.Skeleton.WhichBonesALayerMoves").to_string(),
                    Tab::Masks,
                    |e, _, _| e.show(Tab::Masks),
                ),
            ],
            cx,
        );
        let add = match self.tab {
            Tab::Bones => tool(
                "add-bone",
                IconName::Plus,
                t!("SkeletalEditor.Skeleton.AddABoneBelowTheSelected").to_string(),
                cx,
                |e, w, cx| e.add_bone(w, cx),
            ),
            Tab::Sockets => tool(
                "add-socket",
                IconName::Plus,
                t!("SkeletalEditor.Skeleton.AddASocketInsert").to_string(),
                cx,
                |e, w, cx| e.add_socket(None, w, cx),
            ),
            Tab::Masks => tool(
                "add-mask",
                IconName::Plus,
                t!("SkeletalEditor.Skeleton.AddAMaskInsert").to_string(),
                cx,
                |e, w, cx| {
                    edit(e, w, cx, |m| m.add_mask());
                },
            ),
        };
        let search = self.shell.search.clone().filter(|_| self.tab == Tab::Bones);
        let search = search.map(|s| fields::search_box(&s, cx));
        let masks = (self.tab == Tab::Masks).then(|| self.mask_bar(cx));
        let list = if self.tab == Tab::Sockets {
            self.socket_list(cx)
        } else {
            self.tree(cx)
        };
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .px_2()
                    .pt_2()
                    .child(tabs)
                    .child(div().flex_1())
                    .child(add),
            )
            .children(search)
            .children(masks)
            .child(list)
            .into_any_element()
    }

    fn center(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let now = self
            .clip
            .as_ref()
            .map(|c| (c.0.clone(), c.1.clip.name.clone()));
        let pose = assets::pose_menu(self, now, |e, id, cx| e.try_on(id, cx), cx);
        v_flex()
            .size_full()
            .child(div().flex_1().min_h_0().child(self.stage.clone()))
            .child(play_bar(self, vec![pose], cx))
            .into_any_element()
    }

    fn right(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let ui = Ui::new(self, cx);
        let rows = match self.tab {
            Tab::Bones => self.bone_properties(&ui, cx),
            Tab::Sockets => self.socket_properties(&ui, cx),
            Tab::Masks => self.mask_properties(&ui, cx),
        };
        let rows = rows.unwrap_or_else(|| self.skeleton_properties(&ui, cx));
        v_flex()
            .id("skeleton-properties")
            .size_full()
            .overflow_y_scroll()
            .children(rows)
            .into_any_element()
    }

    fn span(&self) -> (f32, f32) {
        self.clip
            .as_ref()
            .map_or((1.0, 30.0), |c| (c.1.clip.duration, c.1.clip.fps))
    }

    fn tick(&mut self, _: f32, _: &mut Window, _: &mut Context<Self>) {
        if self.posed_at != self.shell.clock.t {
            self.pose();
        }
    }

    fn menu(&self, menu: PopupMenu, me: WeakEntity<Self>) -> PopupMenu {
        menu.item(entry(
            &me,
            t!("SkeletalEditor.Skeleton.AddBone").to_string(),
            |e, w, cx| e.add_bone(w, cx),
        ))
        .item(entry(
            &me,
            t!("SkeletalEditor.Skeleton.AddSocket").to_string(),
            |e, w, cx| {
                let bone = e.picked_bone();
                e.add_socket(bone, w, cx)
            },
        ))
        .item(entry(
            &me,
            t!("SkeletalEditor.Skeleton.AddMask").to_string(),
            |e, w, cx| {
                e.show(Tab::Masks);
                edit(e, w, cx, |m| m.add_mask());
            },
        ))
        .separator()
        .item(entry(
            &me,
            t!("SkeletalEditor.Skeleton.SkeletonProperties").to_string(),
            |e, _, _| {
                e.tab = Tab::Bones;
                e.model.selection = AnimSelection::None;
            },
        ))
    }

    fn hints(&self) -> Vec<(&'static str, &'static str)> {
        match self.tab {
            Tab::Bones => vec![
                (
                    "SkeletalEditor.Skeleton.ClickABone",
                    "SkeletalEditor.Skeleton.Select",
                ),
                (
                    "SkeletalEditor.Skeleton.Insert",
                    "SkeletalEditor.Skeleton.AddABone",
                ),
                (
                    "SkeletalEditor.Skeleton.Del",
                    "SkeletalEditor.Skeleton.Delete",
                ),
                (
                    "SkeletalEditor.Skeleton.Space",
                    "SkeletalEditor.Skeleton.Play",
                ),
            ],
            Tab::Sockets => vec![
                (
                    "SkeletalEditor.Skeleton.DragASocket",
                    "SkeletalEditor.Skeleton.PlaceIt",
                ),
                (
                    "SkeletalEditor.Skeleton.Insert",
                    "SkeletalEditor.Skeleton.AddASocket",
                ),
                (
                    "SkeletalEditor.Skeleton.Del",
                    "SkeletalEditor.Skeleton.Delete",
                ),
                (
                    "SkeletalEditor.Skeleton.Space",
                    "SkeletalEditor.Skeleton.Play",
                ),
            ],
            Tab::Masks => vec![
                (
                    "SkeletalEditor.Skeleton.ClickABone",
                    "SkeletalEditor.Skeleton.SetItsWeight",
                ),
                (
                    "SkeletalEditor.Skeleton.Del",
                    "SkeletalEditor.Skeleton.FollowTheParentAgain",
                ),
                (
                    "SkeletalEditor.Skeleton.Space",
                    "SkeletalEditor.Skeleton.Play",
                ),
            ],
        }
    }

    fn key(&mut self, key: &Keystroke, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match (key.key.as_str(), self.tab) {
            ("insert", Tab::Bones) => self.add_bone(window, cx),
            ("insert", Tab::Sockets) => self.add_socket(None, window, cx),
            ("insert", Tab::Masks) => drop(edit(self, window, cx, |m| m.add_mask())),
            _ => return false,
        }
        true
    }

    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match (self.model.selection.clone(), self.tab) {
            (AnimSelection::Socket { id }, _) => {
                drop(edit(self, window, cx, |m| m.delete_socket(&id)))
            }
            (AnimSelection::Bone { id }, Tab::Masks) => {
                drop(edit(self, window, cx, |m| m.unpaint(&id)))
            }
            (AnimSelection::Bone { id }, _) => self.restructure(id, None, window, cx),
            _ => {}
        }
    }

    fn select_location(&mut self, at: &str, _: &mut Window, _: &mut Context<Self>) {
        if self.model.asset().sockets.get(at).is_some() {
            self.tab = Tab::Sockets;
            self.model.selection = AnimSelection::Socket { id: at.to_string() };
        } else if self.skeleton.bone(at).is_some() {
            self.tab = Tab::Bones;
            self.model.selection = AnimSelection::Bone { id: at.to_string() };
        }
    }

    fn after_change(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.follow_mesh(cx);
        self.pose();
    }

    fn assets_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find_uses(cx);
        self.after_change(window, cx);
    }

    fn skeleton(&self) -> Option<String> {
        Some(self.model.asset_id())
    }
}
