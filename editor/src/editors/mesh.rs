//! Skeletal Mesh: what an imported character is made of, and what it wears.
//! Picking a bone shows the skin it holds.

use rust_i18n::t;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use editor_task_queue::{TaskDescription, TaskDuration};
use gpui::*;
use physics_api::SkeletalPhysicsAsset;
use plugin_editor_api::PluginError;
use pulsar_reflection::{AssetKind, SkeletonAssetKind};
use skeletal_assets::assets::AnimSeqAsset;
use skeletal_assets::runtime::clip::curves_at;
use skeletal_assets::runtime::graph::compile::AssetSource;
use skeletal_assets::runtime::pose::Curves;
use ui::button::{Button, ButtonVariants};
use ui::menu::PopupMenu;
use ui::{v_flex, ActiveTheme, IconName, Selectable, Sizable};
use ui_common::in_task::InTask as _;
use ui_common::{AssetPickedEvent, AssetPicker, AssetQuery};

use crate::anim_editors::graph_preview::ProjectAssets;
use crate::anim_editors::mesh_model::{Influence, MeshModel};
use crate::anim_editors::selection::AnimSelection;
use crate::anim_editors::store::FsStore;
use crate::core::{evaluate_world_transforms, material_ids};
use crate::studio::assets;
use crate::studio::bones::{self, TreeSpec};
use crate::studio::clock::play_bar;
use crate::studio::fields::{self, Num, Ui};
use crate::studio::model::EditorModel;
use crate::studio::reading::with_read;
use crate::studio::rig::{self, bind_world, RigSlot};
use crate::studio::shell::{edit, entry, used_by, Kind, Shell, Studio, Unloaded};
use crate::studio::stage::{Actor, Scene, Stage, StageEv, StageSpec, World};
use crate::studio::surface::{hex, ORANGE};

pub struct MeshEditor {
    model: MeshModel,
    shell: Shell<Self>,
    rig: RigSlot,
    files: ProjectAssets,
    /// The clip being read to be tried on.
    reading: Option<Task<()>>,
    stage: Entity<Stage<Self>>,
    clip: Option<(String, Arc<AnimSeqAsset>)>,
    world: World,
    /// The weights of morph targets held by hand: they win over the clip's.
    shapes: Curves,
    /// The weights shown.
    curves: Curves,
    posed_at: f32,
    shut: HashSet<String>,
    /// The picked bone, for the skin it holds.
    held: HashMap<String, f32>,
    hold: Influence,
    lod: usize,
    /// The physics rig made for this mesh, drawn when asked for.
    physics: Option<SkeletalPhysicsAsset>,
    show_physics: bool,
    /// One for each material slot, in order.
    pickers: Vec<(Entity<AssetPicker>, Subscription)>,
    unloaded: Option<Unloaded>,
    load: Option<Task<()>>,
}

studio_panel!(MeshEditor, "skeletal-mesh-editor");

impl MeshEditor {
    pub fn open(path: PathBuf, _: &mut Window, cx: &mut App) -> Result<Entity<Self>, PluginError> {
        let model =
            MeshModel::placeholder(&path).map_err(|message| PluginError::Other { message })?;
        Ok(cx.new(|cx| {
            let me = cx.entity();
            let spec = StageSpec {
                scene: Self::scene,
                event: |e: &mut Self, ev, _, _| {
                    if let StageEv::Pick(hit, _) = ev {
                        e.pick(hit.map(|h| h.1));
                    }
                },
                tools: Self::stage_tools,
            };
            let stage = Stage::new(&me, spec, cx);
            let mut shell = Shell::new(&path, cx);
            shell.live(&stage);
            let files = ProjectAssets::new(&shell.root);
            let mut this = Self {
                model,
                shell,
                rig: RigSlot::default(),
                files,
                reading: None,
                stage,
                clip: None,
                world: World::new(),
                shapes: Curves::new(),
                curves: Curves::new(),
                posed_at: 0.0,
                shut: HashSet::new(),
                held: HashMap::new(),
                hold: Influence::default(),
                lod: 0,
                physics: None,
                show_physics: false,
                pickers: Vec::new(),
                unloaded: Some(Unloaded::Reading("SkeletalEditor.Mesh.ReadingTheMesh")),
                load: None,
            };
            this.load = Some(Self::read_document(path, cx));
            this
        }))
    }

    /// Read and decode the mesh off the UI thread.
    fn read_document(path: PathBuf, cx: &mut Context<Self>) -> Task<()> {
        cx.in_task(
            TaskDescription::new(
                t!("SkeletalEditor.Mesh.ReadSkeletalMesh").to_string(),
                "animation",
                TaskDuration::Short,
            ),
            move |ctx| {
                ctx.set_phase(t!("SkeletalEditor.Mesh.Decoding").to_string());
                MeshModel::open(Arc::new(FsStore), &path)
            },
            |this: &mut Self, read, cx| {
                match read {
                    Ok(mut model) => {
                        model.doc.adopt_history(this.model.doc.history());
                        this.model = model;
                        this.unloaded = None;
                        this.follow(cx);
                        this.find_physics(cx);
                    }
                    Err(error) => this.unloaded = Some(Unloaded::Failed(error)),
                }
                cx.notify();
            },
        )
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        let (skeleton, own) = (Studio::skeleton(self), Some(self.model.asset_id()));
        rig::follow(
            self,
            |e| &mut e.rig,
            skeleton,
            own,
            |e, cx| {
                e.model.skeleton = e.rig.rig.as_ref().map(|r| r.skeleton.clone());
                e.shell.recheck();
                e.try_on(None, cx);
                if e.rig.fresh {
                    e.stage.update(cx, |s, _| s.refit());
                }
            },
            cx,
        );
    }

    fn find_physics(&mut self, cx: &mut Context<Self>) {
        let (root, id) = (self.shell.root.clone(), self.model.asset_id());
        cx.spawn(async move |this, cx| {
            let find = async move { physics_for(&root, &id) };
            let found = cx.background_executor().spawn(find).await;
            let _ = this.update(cx, |this, cx| {
                this.physics = found;
                cx.notify();
            });
        })
        .detach();
    }

    fn stage_tools(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut tools = Vec::new();
        if self.physics.is_some() {
            tools.push(
                Button::new("mesh-physics")
                    .icon(IconName::Shield)
                    .ghost()
                    .xsmall()
                    .selected(self.show_physics)
                    .tooltip(t!("SkeletalEditor.Mesh.CollidersAndJointsOfThePhysics").to_string())
                    .on_click(cx.listener(|e, _, _, cx| {
                        e.show_physics ^= true;
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        let levels = self.model.mesh.stats().lods;
        if levels > 1 {
            tools.push(
                Button::new("mesh-level")
                    .label(
                        t!(
                            "SkeletalEditor.Mesh.DetailLodOfLevels",
                            lod = self.lod + 1,
                            levels = levels
                        )
                        .to_string(),
                    )
                    .ghost()
                    .xsmall()
                    .tooltip(t!("SkeletalEditor.Mesh.NextDetailLevel1IsThe").to_string())
                    .on_click(cx.listener(move |e, _, _, cx| {
                        e.lod = (e.lod + 1) % levels;
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        tools
    }

    /// Show the character in `clip` once it is read.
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
        self.posed_at = self.shell.clock.t;
        self.world = match (&self.rig.rig, &self.clip) {
            (Some(rig), Some((_, a))) => {
                evaluate_world_transforms(&rig.skeleton, &a.clip, self.posed_at)
            }
            (Some(rig), None) => bind_world(&rig.skeleton),
            _ => World::new(),
        };
        self.reshape();
    }

    fn reshape(&mut self) {
        self.curves = match &self.clip {
            Some((_, a)) => curves_at(&a.features.curves, self.posed_at),
            None => Curves::new(),
        };
        let held = self.shapes.iter().map(|(name, v)| (name.clone(), *v));
        self.curves.extend(held);
    }

    fn pick(&mut self, bone: Option<String>) {
        self.hold = bone
            .as_deref()
            .map(|b| self.model.hold(b))
            .unwrap_or_default();
        self.held = bone.iter().map(|b| (b.clone(), 1.0)).collect();
        self.model.selection = bone.map_or(AnimSelection::None, |id| AnimSelection::Bone { id });
    }

    fn scene(&self) -> Scene<'_> {
        let mut scene = Scene {
            message: self.rig.message(),
            ..Scene::default()
        };
        let Some(rig) = &self.rig.rig else {
            return scene;
        };
        let mut actor = Actor::new(&rig.skeleton, &self.world);
        actor.mesh = Some(&self.model.mesh);
        actor.curves = Some(&self.curves);
        actor.lod = self.lod;
        actor.physics = self.physics.as_ref().filter(|_| self.show_physics);
        if let AnimSelection::Bone { id } = &self.model.selection {
            actor.selected = Some(id);
            actor.tint = Some((&self.held, hex(ORANGE)));
        }
        scene.actors.push(actor);
        scene
    }

    // ---- materials --------------------------------------------------------

    /// Where a slot's material is now: its id wins over the path it was saved at.
    fn material(&self, slot: usize) -> Option<String> {
        let slot = self.model.settings().material_slots.get(slot)?;
        let found = slot
            .material_id
            .as_ref()
            .and_then(|id| material_ids::path_for_id(&self.shell.root, id));
        let found = found.map(|path| {
            let path = path.strip_prefix(&self.shell.root).unwrap_or(&path);
            path.to_string_lossy().replace('\\', "/")
        });
        found
            .or_else(|| slot.material.clone())
            .filter(|p| !p.is_empty())
    }

    fn make_pickers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let root = self.shell.root.clone();
        self.pickers = (0..self.model.settings().material_slots.len())
            .map(|slot| {
                let now = self.material(slot).unwrap_or_default();
                let kinds = vec![
                    AssetQuery::extension("mat"),
                    AssetQuery::folder_marker("shader_graph_save.json"),
                ];
                let root = Some(root.clone());
                let picker =
                    cx.new(|cx| AssetPicker::new(now, Vec::new(), root, kinds, window, cx));
                let picked = cx.subscribe_in(
                    &picker,
                    window,
                    move |e, picker, _: &AssetPickedEvent, w, cx| {
                        let path = picker.read(cx).selected_path().to_string();
                        e.wear(slot, Some(path).filter(|p| !p.is_empty()), w, cx);
                    },
                );
                (picker, picked)
            })
            .collect();
    }

    fn wear(
        &mut self,
        slot: usize,
        path: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let root = self.shell.root.clone();
        edit(self, window, cx, |m| {
            let id = path
                .as_ref()
                .map(|p| material_ids::id_for_path(&root, &root.join(Path::new(p))));
            m.set_material(slot, path, id.transpose()?);
            Ok(())
        });
    }

    fn material_rows(&self, ui: &Ui<Self>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let slots = self.model.settings().material_slots.clone();
        if slots.is_empty() {
            return vec![ui.note(
                t!("SkeletalEditor.Mesh.ThisMeshHasNoMaterialSlots").to_string(),
                cx,
            )];
        }
        slots
            .iter()
            .enumerate()
            .zip(&self.pickers)
            .map(|((i, slot), (picker, _))| {
                let path = self.material(i);
                let label = path
                    .as_deref()
                    .map_or(t!("SkeletalEditor.Mesh.None").to_string(), |p| {
                        p.rsplit('/').next().unwrap_or(p).to_string()
                    });
                let button = Button::new(("slot-material", i)).small().outline().tooltip(
                    path.clone()
                        .unwrap_or(t!("SkeletalEditor.Mesh.NoMaterial").to_string()),
                );
                let control = AssetPicker::control(
                    picker.clone(),
                    ("slot-popover", i),
                    Corner::BottomRight,
                    button,
                    label.to_string(),
                );
                let mut controls = vec![control.into_any_element()];
                if path.is_some() {
                    let clear = Button::new(("slot-clear", i))
                        .icon(IconName::Close)
                        .ghost()
                        .xsmall()
                        .tooltip(t!("SkeletalEditor.Mesh.NoMaterial").to_string())
                        .on_click(cx.listener(move |e, _, w, cx| e.wear(i, None, w, cx)));
                    controls.push(clear.into_any_element());
                }
                ui.row(&slot.name, controls, cx)
            })
            .collect()
    }

    // ---- morph targets ----------------------------------------------------

    /// A slider for each, to try it: nothing of it is saved.
    fn morph_section(&self, ui: &Ui<Self>, cx: &mut Context<Self>) -> Option<AnyElement> {
        let names = &self.model.mesh.morph_targets;
        if names.is_empty() {
            return None;
        }
        let mut rows: Vec<AnyElement> = Vec::with_capacity(names.len() + 1);
        for (i, name) in names.iter().enumerate() {
            let now = self.curves.get(name).copied().unwrap_or(0.0);
            let (key, set) = (format!("morph-{i}"), name.clone());
            let slider = ui.slider(
                &key,
                now,
                Num::range(0.0, 1.0),
                move |e, weight, _, cx| {
                    e.shapes.insert(set.clone(), weight);
                    e.reshape();
                    cx.notify();
                },
                cx,
            );
            let mut controls = vec![slider];
            if self.shapes.contains_key(name) {
                let name = name.clone();
                controls.push(Self::let_go(("morph-clear", i), cx, move |shapes| {
                    shapes.remove(&name);
                }));
            }
            rows.push(ui.row(name, controls, cx));
        }
        rows.push(ui.note(
            t!("SkeletalEditor.Mesh.ACurveWithTheSameNameMovesIt").to_string(),
            cx,
        ));
        let title = t!("SkeletalEditor.Mesh.MorphTargets").to_string();
        let clear =
            (!self.shapes.is_empty()).then(|| Self::let_go(("morphs-clear", 0), cx, Curves::clear));
        Some(ui.section(title, clear, rows, cx))
    }

    /// The button that leaves morph targets to the clip again.
    fn let_go(
        id: (&'static str, usize),
        cx: &mut Context<Self>,
        clear: impl Fn(&mut Curves) + 'static,
    ) -> AnyElement {
        Button::new(id)
            .icon(IconName::Close)
            .ghost()
            .xsmall()
            .tooltip(t!("SkeletalEditor.Mesh.LeaveItToTheAnimation").to_string())
            .on_click(cx.listener(move |e, _, _, cx| {
                cx.stop_propagation();
                clear(&mut e.shapes);
                e.reshape();
                cx.notify();
            }))
            .into_any_element()
    }

    // ---- properties -------------------------------------------------------

    fn value(text: String) -> AnyElement {
        div().text_xs().child(text).into_any_element()
    }

    fn bone_properties(
        &self,
        bone: &str,
        ui: &Ui<Self>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let name = self
            .model
            .skeleton
            .as_ref()
            .and_then(|s| s.bone(bone))
            .map(|b| b.name.clone());
        let all = self
            .model
            .mesh
            .lod0()
            .map_or(0, |l| l.vertices.len())
            .max(1);
        let Influence {
            vertices,
            strongest,
        } = self.hold;
        let rows = if vertices == 0 {
            vec![ui.note(
                t!("SkeletalEditor.Mesh.NoSkinFollowsThisBoneIt").to_string(),
                cx,
            )]
        } else {
            let share = 100.0 * vertices as f32 / all as f32;
            vec![
                ui.row(
                    &t!("SkeletalEditor.Mesh.Holds"),
                    vec![Self::value(
                        t!(
                            "SkeletalEditor.Mesh.VerticesVerticesShareOfTheMesh",
                            vertices = vertices,
                            share = format!("{:.0}", share)
                        )
                        .to_string(),
                    )],
                    cx,
                ),
                ui.row(
                    &t!("SkeletalEditor.Mesh.Strongest"),
                    vec![Self::value(format!("{:.0}%", strongest * 100.0))],
                    cx,
                ),
                ui.note(
                    t!("SkeletalEditor.Mesh.TheSkinItHoldsIsOrange").to_string(),
                    cx,
                ),
            ]
        };
        vec![
            ui.heading(
                IconName::SelectPoint3d,
                name.unwrap_or(bone.to_string()),
                t!("SkeletalEditor.Mesh.Bone").to_string(),
                Vec::new(),
                cx,
            ),
            ui.section(t!("SkeletalEditor.Mesh.Skin").to_string(), None, rows, cx),
        ]
    }

    fn mesh_properties(&self, ui: &Ui<Self>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let title = self
            .model
            .path()
            .file_stem()
            .map(|n| n.to_string_lossy().to_string());
        let id = Studio::skeleton(self);
        let status = self
            .shell
            .status_of(SkeletonAssetKind::KIND, id.as_deref(), None);
        let skeleton = ui.reference(
            "mesh-skeleton",
            SkeletonAssetKind::KIND,
            None,
            id,
            &status,
            |e, id, w, cx| {
                edit(e, w, cx, |m| {
                    m.set_skeleton(id);
                    Ok(())
                });
            },
            cx,
        );
        let stats = self.model.mesh.stats();
        let stat = |label: &str, n: usize| ui.row(label, vec![Self::value(n.to_string())], cx);
        let numbers = vec![
            stat(&t!("SkeletalEditor.Mesh.Vertices"), stats.vertices),
            stat(&t!("SkeletalEditor.Mesh.Triangles"), stats.triangles),
            stat(&t!("SkeletalEditor.Mesh.Joints"), stats.joints),
            stat(&t!("SkeletalEditor.Mesh.DetailLevels"), stats.lods),
        ];
        let materials = self.material_rows(ui, cx);
        let morphs = self.morph_section(ui, cx);
        let mut rows = vec![
            ui.heading(
                IconName::Cube,
                title.unwrap_or_default(),
                t!("SkeletalEditor.Mesh.SkeletalMesh").to_string(),
                Vec::new(),
                cx,
            ),
            ui.section(
                t!("SkeletalEditor.Mesh.Mesh").to_string(),
                None,
                vec![ui.row(&t!("SkeletalEditor.Mesh.Skeleton"), vec![skeleton], cx)],
                cx,
            ),
            ui.section(
                t!("SkeletalEditor.Mesh.Materials").to_string(),
                None,
                materials,
                cx,
            ),
        ];
        rows.extend(morphs);
        rows.extend([
            ui.section(
                t!("SkeletalEditor.Mesh.Geometry").to_string(),
                None,
                numbers,
                cx,
            ),
            ui.note(
                t!("SkeletalEditor.Mesh.GeometryAndWeightsComeFromThe").to_string(),
                cx,
            ),
            used_by(self, ui, cx),
        ]);
        rows
    }
}

impl Studio for MeshEditor {
    type Model = MeshModel;
    const KIND: Kind = Kind {
        title: "SkeletalEditor.Mesh.SkeletalMesh2",
        icon: IconName::Cube,
        left: "SkeletalEditor.Mesh.Bones",
        center: "SkeletalEditor.Mesh.Viewport",
        bottom: None,
        assets: false,
    };

    fn unloaded(&self) -> Option<&Unloaded> {
        self.unloaded.as_ref()
    }

    fn model(&self) -> &MeshModel {
        &self.model
    }
    fn model_mut(&mut self) -> &mut MeshModel {
        &mut self.model
    }
    fn shell(&self) -> &Shell<Self> {
        &self.shell
    }
    fn shell_mut(&mut self) -> &mut Shell<Self> {
        &mut self.shell
    }

    fn left(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let query = self.shell.query(cx);
        let skeleton = self.model.skeleton.as_ref();
        let rows = skeleton.map_or(Vec::new(), |s| bones::rows(s, &self.shut, &query));
        let selected = match &self.model.selection {
            AnimSelection::Bone { id } => Some(id.clone()),
            _ => None,
        };
        let spec = TreeSpec {
            selected,
            pick: |e: &mut Self, id, _, _, _| e.pick(Some(id)),
            fold: |e| &mut e.shut,
            trail: Some(Rc::new(|e: &Self, bone, cx| {
                let count = e.model.influence(bone).filter(|n| *n > 0)?;
                let color = cx.theme().muted_foreground;
                Some(
                    div()
                        .text_color(color)
                        .child(count.to_string())
                        .into_any_element(),
                )
            })),
            menu: None,
        };
        let tree = bones::tree(rows, spec, cx);
        let search = self.shell.search.clone();
        v_flex()
            .size_full()
            .children(search.map(|s| fields::search_box(&s, cx)))
            .child(div().flex_1().min_h_0().child(tree))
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

    fn right(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.pickers.len() != self.model.settings().material_slots.len() {
            self.make_pickers(window, cx);
        }
        let ui = Ui::new(self, cx);
        let rows = match self.model.selection.clone() {
            AnimSelection::Bone { id } => self.bone_properties(&id, &ui, cx),
            _ => self.mesh_properties(&ui, cx),
        };
        v_flex()
            .id("mesh-properties")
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
            t!("SkeletalEditor.Mesh.MeshProperties").to_string(),
            |e, _, _| e.pick(None),
        ))
    }

    fn hints(&self) -> Vec<(&'static str, &'static str)> {
        vec![
            (
                "SkeletalEditor.Mesh.ClickABone",
                "SkeletalEditor.Mesh.SeeTheSkinItHolds",
            ),
            ("SkeletalEditor.Mesh.Drag", "SkeletalEditor.Mesh.Orbit"),
            ("SkeletalEditor.Mesh.Space", "SkeletalEditor.Mesh.Play"),
        ]
    }

    fn select_location(&mut self, at: &str, _: &mut Window, _: &mut Context<Self>) {
        self.pick(Some(at.to_string()));
    }

    fn after_change(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.follow(cx);
        for slot in 0..self.pickers.len() {
            let now = self.material(slot).unwrap_or_default();
            self.pickers[slot]
                .0
                .update(cx, |p, _| p.set_selected_path(now));
        }
    }

    fn skeleton(&self) -> Option<String> {
        self.model
            .settings()
            .skeleton
            .as_ref()
            .map(|s| s.as_str().to_string())
    }
}

/// The project's physics rig for a mesh.
fn physics_for(root: &Path, mesh: &str) -> Option<SkeletalPhysicsAsset> {
    let index = engine_fs::open_project_file_index(root).ok().flatten()?;
    let query = engine_fs::FileIndexQuery {
        extension: Some("physasset".into()),
        sort: engine_fs::FileIndexSort::Path,
        ..Default::default()
    };
    index.query(&query).ok()?.into_iter().find_map(|file| {
        let path = index.project_root().join(&file.path);
        let bytes = engine_fs::virtual_fs::read_file(&path).ok()?;
        let asset: SkeletalPhysicsAsset = serde_json::from_slice(&bytes).ok()?;
        (asset.skeletal_mesh.as_str() == mesh).then_some(asset)
    })
}
