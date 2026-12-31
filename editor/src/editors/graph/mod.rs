//! Animation Graph: the graph runs while it is edited and shows what it does.

use rust_i18n::t;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use gpui::prelude::FluentBuilder;
use gpui::*;
use graphy_gpui::canvas::{system_fonts, CanvasEvent, GraphCanvas};
use graphy_gpui::Action;
use plugin_editor_api::PluginError;
use pulsar_reflection::{AnimationGraphAssetKind, AssetKind};
use serde_json::{json, Value};
use skeletal_assets::anim_graph::catalogue::{node_def, GraphKind, ParamType, PropKind};
use skeletal_assets::anim_graph::rule::SimpleRule;
use skeletal_assets::anim_graph::AnimationGraphAsset;
use skeletal_assets::bone_mask::NamedBoneMask;
use skeletal_assets::runtime::graph::compile::AssetSource;
use skeletal_assets::runtime::graph::machine::Live;
use skeletal_assets::runtime::pose::Curves;
use ui::button::{Button, ButtonVariants};
use ui::menu::{DropdownMenu, PopupMenu};
use ui::timeline::Clock;
use ui::{h_flex, v_flex, ActiveTheme, Icon, IconName, Sizable, StyledExt};

mod canvas;
mod machine;
mod masks;
mod properties;

use self::canvas::{pin_look, to_authored, to_canvas, AnimProfile, Names, ParamTypes};
use self::machine::{Picture, View};
use crate::anim_editors::anim_graph_model::{AnimGraphModel, GraphRef, PLAYERS};
use crate::anim_editors::graph_preview::{GraphPreview, ProjectAssets};
use crate::anim_editors::refs::RefStatus;
use crate::anim_editors::selection::AnimSelection;
use crate::anim_editors::skeleton_masks;
use crate::anim_editors::skin_preview::world_of;
use crate::anim_editors::store::FsStore;
use crate::studio::clock::{tool, LiveView};
use crate::studio::fields::{Num, Ui};
use crate::studio::rig::{self, RigSlot};
use crate::studio::shell::{edit, entry, Kind, Shell, Studio};
use crate::studio::stage::{Actor, Scene, Stage, StageSpec, World};
use crate::studio::surface::{AssetDrag, Canvas2d, CanvasSpec, Pt};

fn graph_theme(cx: &App) -> graphy_render::Theme {
    let t = cx.theme();
    let opaque = |c: Hsla| {
        let c = c.to_rgb();
        [c.r, c.g, c.b, 1.0]
    };
    graphy_render::Theme::from_colors(&graphy_render::ThemeColors {
        background: opaque(t.background),
        canvas: opaque(t.background),
        foreground: opaque(t.foreground),
        muted_foreground: opaque(t.muted_foreground),
        border: opaque(t.border),
        accent: opaque(t.primary),
    })
}

fn pin_color(ty: ParamType) -> Hsla {
    let [r, g, b, a] = pin_look(ty.pin_type()).color;
    Rgba { r, g, b, a }.into()
}

/// One line of the graph list.
struct GraphRow {
    graph: GraphRef,
    name: String,
    depth: usize,
    icon: IconName,
    /// The state it belongs to, which lights it up.
    state: Option<String>,
}

pub struct GraphEditor {
    model: AnimGraphModel,
    shell: Shell<Self>,
    rig: RigSlot,
    stage: Entity<Stage<Self>>,
    canvas: Entity<GraphCanvas>,
    machine: Entity<Canvas2d<Self>>,
    list: Entity<LiveView<Self>>,
    playing: Entity<LiveView<Self>>,
    params: ParamTypes,
    kind: Arc<RwLock<GraphKind>>,
    names: Names,
    /// The generation and graph the canvas shows.
    shown: Option<(u64, GraphRef)>,
    source: ProjectAssets,
    preview: Option<GraphPreview>,
    trouble: Option<String>,
    built: Option<u64>,
    live: Live,
    world: World,
    curves: Curves,
    /// What the preview's parameters were set to.
    values: HashMap<String, Value>,
    ranges: HashMap<String, [f32; 2]>,
    /// The skeleton's masks.
    library: Vec<NamedBoneMask>,
    views: HashMap<String, View>,
    picture: Option<Picture>,
    linking: Option<(String, Pt)>,
    dropping: Option<Pt>,
    grab: Pt,
    _canvas_events: Subscription,
}

crate::editor_model!(AnimGraphModel, AnimationGraphAssetKind::KIND);
studio_panel!(GraphEditor, "animation-graph-editor");
edits_asset!(GraphEditor);

impl GraphEditor {
    pub fn open(
        path: PathBuf,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Entity<Self>, PluginError> {
        let text = AnimationGraphAsset::default().to_text().unwrap_or_default();
        let model = AnimGraphModel::open(Arc::new(FsStore), &path, &text)
            .map_err(|message| PluginError::Other { message })?;
        let params: ParamTypes = Arc::new(RwLock::new(model.param_types()));
        let kind = Arc::new(RwLock::new(GraphKind::Main));
        let names = Names::default();
        let profile = Arc::new(AnimProfile::new(
            params.clone(),
            kind.clone(),
            names.clone(),
        ));
        let canvas = cx.new(|cx| {
            GraphCanvas::new(
                to_canvas(model.graph()),
                profile,
                system_fonts(),
                graph_theme(cx),
                cx,
            )
            .expect("the bundled canvas font parses")
        });
        Ok(cx.new(|cx| {
            let me = cx.entity();
            let stage = Stage::new(
                &me,
                StageSpec {
                    scene: Self::scene,
                    event: |_, _, _, _| {},
                    tools: |_, _| Vec::new(),
                },
                cx,
            );
            stage.update(cx, |s, _| s.bare = true);
            let machine = Canvas2d::new(
                &me,
                CanvasSpec {
                    id: "state-machine",
                    base: Self::paint_grid,
                    over: Self::paint_machine,
                    event: Self::on_machine,
                    menu: Some(Self::machine_menu),
                    drop: Some(Self::drop_on_machine),
                },
                cx,
            );
            let list = LiveView::new(&me, Self::structure, cx);
            let playing = LiveView::new(&me, Self::now_playing, cx);
            let events = cx.subscribe_in(&canvas, window, Self::on_canvas);
            let mut shell = Shell::new(&path, cx);
            shell.window = Some(window.window_handle());
            plugin_editor_api::track_asset(cx);
            shell.clock = Clock::playing();
            shell.live(&stage);
            shell.live(&machine);
            shell.live(&list);
            shell.live(&playing);
            let source = ProjectAssets::new(&shell.root);
            let mut this = Self {
                model,
                shell,
                rig: RigSlot::default(),
                stage,
                canvas,
                machine,
                list,
                playing,
                params,
                kind,
                names,
                shown: None,
                source,
                preview: None,
                trouble: None,
                built: None,
                live: Live::default(),
                world: World::new(),
                curves: Curves::new(),
                values: HashMap::new(),
                ranges: HashMap::new(),
                library: Vec::new(),
                views: HashMap::new(),
                picture: None,
                linking: None,
                dropping: None,
                grab: (0.0, 0.0),
                _canvas_events: events,
            };
            this.masks_changed();
            this.follow_rig(cx);
            this.show_graph(cx);
            this
        }))
    }

    fn in_machine(&self) -> bool {
        self.model.graph_kind() == GraphKind::StateMachine
    }

    // ---- what plays -------------------------------------------------------

    fn follow_rig(&mut self, cx: &mut Context<Self>) {
        let skeleton = Studio::skeleton(self);
        rig::follow(
            self,
            |e| &mut e.rig,
            skeleton,
            None,
            |e, cx| {
                (e.built, e.preview) = (None, None);
                e.pose(0.0);
                if e.rig.fresh {
                    e.stage.update(cx, |s, _| s.refit());
                }
            },
            cx,
        );
    }

    fn stale(&self) -> bool {
        self.built != Some(self.model.doc.generation()) && !self.model.doc.in_gesture()
    }

    /// Run the graph as it is now. While it has errors the last one that
    /// worked goes on.
    fn rebuild(&mut self) {
        self.built = Some(self.model.doc.generation());
        self.ranges = ranges(self.model.asset(), &self.source);
        let asset = self.model.asset();
        let result = match &mut self.preview {
            Some(preview) => preview.update(asset, &self.source),
            None => GraphPreview::build(asset, &self.source).map(|p| self.preview = Some(p)),
        };
        self.trouble = match result {
            Ok(()) => None,
            Err(errors) => errors.first().map(|d| d.message.clone()),
        };
        if let Some(preview) = &mut self.preview {
            for (name, value) in &self.values {
                let _ = preview.set_parameter(name, value.clone());
            }
        }
    }

    fn pose(&mut self, dt: f32) {
        let Some(rig) = self.rig.rig.clone() else {
            return;
        };
        if self.stale() {
            self.rebuild();
        }
        match &mut self.preview {
            Some(preview) => {
                preview.advance(dt, dt == 0.0);
                self.live = preview.live();
                self.world = world_of(&rig, preview.pose());
                self.curves.clone_from(&preview.pose().curves);
            }
            None => {
                self.live = Live::default();
                self.world = rig::bind_world(&rig.skeleton);
                self.curves.clear();
            }
        }
    }

    fn scene(&self) -> Scene<'_> {
        let caption = self.trouble.as_ref().map(|t| match self.preview {
            Some(_) => t!(
                "SkeletalEditor.GraphMod.PlayingTheLastVersionThatWorked",
                t = t
            )
            .to_string(),
            None => t.clone(),
        });
        let mut scene = Scene {
            message: self.rig.message(),
            caption,
            ..Scene::default()
        };
        if let Some(rig) = &self.rig.rig {
            let mut actor = Actor::new(&rig.skeleton, &self.world);
            actor.mesh = rig.mesh.as_ref();
            actor.curves = Some(&self.curves);
            actor.pickable = false;
            scene.actors.push(actor);
        }
        scene
    }

    /// The preview's value of a parameter.
    fn value(&self, name: &str) -> Value {
        let default = || {
            self.model
                .asset()
                .parameter(name)
                .map(|p| p.default.clone())
        };
        let set = self.values.get(name).cloned();
        set.or_else(default).unwrap_or(Value::Null)
    }

    fn try_value(&mut self, name: &str, value: Value, cx: &mut Context<Self>) {
        if let Some(preview) = &mut self.preview {
            let _ = preview.set_parameter(name, value.clone());
        }
        self.values.insert(name.to_string(), value);
        cx.notify();
    }

    fn range(&self, name: &str) -> [f32; 2] {
        self.ranges.get(name).copied().unwrap_or([0.0, 1.0])
    }

    // ---- the graph canvas -------------------------------------------------

    /// Show the open graph, unless the canvas already does.
    fn show_graph(&mut self, cx: &mut Context<Self>) {
        if let GraphRef::Sub(id) = self.model.active() {
            if self.model.asset().subgraph(id).is_none() {
                self.model.open_graph(GraphRef::Main);
            }
        }
        let now = (self.model.doc.generation(), self.model.active().clone());
        if self.shown.as_ref() == Some(&now) {
            return;
        }
        let other = self.shown.as_ref().map(|s| &s.1) != Some(&now.1);
        self.shown = Some(now);
        if self.in_machine() {
            return;
        }
        let mut names = HashMap::new();
        let skeleton = Studio::skeleton(self);
        for node in self.model.graph().nodes.values() {
            for p in node_def(&node.node_type).map_or(&[][..], |d| d.props) {
                let id = node.properties.get(p.name).and_then(Value::as_str);
                if let (PropKind::SubGraph(_), Some(sub)) = (p.kind, id) {
                    let name = self.model.asset().subgraph(sub).map(|s| s.name.clone());
                    names.extend(name.map(|n| (sub.to_string(), n)));
                    continue;
                }
                let (PropKind::Asset(kind), Some(id)) = (p.kind, id.filter(|s| !s.is_empty()))
                else {
                    continue;
                };
                let name = match self.shell.status_of(kind, Some(id), skeleton.as_deref()) {
                    RefStatus::Ok { name } | RefStatus::Incompatible { name, .. } => name,
                    _ => t!("SkeletalEditor.GraphMod.MissingAsset").to_string(),
                };
                names.insert(id.to_string(), name);
            }
        }
        *self.names.write().unwrap_or_else(|e| e.into_inner()) = names;
        *self.kind.write().unwrap_or_else(|e| e.into_inner()) = self.model.graph_kind();
        *self.params.write().unwrap_or_else(|e| e.into_inner()) = self.model.param_types();
        let doc = to_canvas(self.model.graph());
        self.canvas.update(cx, |c, cx| {
            c.set_graph(doc, cx);
            if other {
                frame(c, cx);
            }
        });
    }

    fn on_canvas(
        &mut self,
        _: &Entity<GraphCanvas>,
        event: &CanvasEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.notify();
        match event {
            CanvasEvent::Edited { label, .. } => {
                let graph = to_authored(self.canvas.read(cx).graph());
                self.model.replace_graph(graph, label, None);
                // The canvas already shows it.
                self.shown = Some((self.model.doc.generation(), self.model.active().clone()));
            }
            CanvasEvent::Rejected(why) | CanvasEvent::Request(Action::ConnectionRefused(why)) => {
                self.shell.status = Some(why.clone());
            }
            CanvasEvent::SelectionChanged => {
                let nodes = &self.canvas.read(cx).controller().selection.nodes;
                let first = nodes.iter().next().cloned();
                match first {
                    Some(id) => drop(self.model.select_node(&id)),
                    None if matches!(self.model.selection, AnimSelection::GraphNode { .. }) => {
                        self.model.selection = AnimSelection::None;
                    }
                    None => {}
                }
            }
            CanvasEvent::Request(Action::OpenGraph(target)) => {
                let target = GraphRef::Sub(target.graph_id.clone());
                // The double click lands while the canvas is updating.
                cx.defer_in(window, move |e, w, cx| e.go(target, w, cx));
            }
            CanvasEvent::Request(Action::NodeActivated(id)) => {
                let id = id.clone();
                cx.defer_in(window, move |e, w, cx| e.enter(&id, w, cx));
            }
            CanvasEvent::NodePicked {
                definition,
                graph_pos,
                source,
            } => {
                let (ty, at) = (definition.clone(), (graph_pos.x, graph_pos.y));
                let from = source.as_ref().map(|s| (s.node.clone(), s.pin.clone()));
                cx.defer_in(window, move |e, w, cx| {
                    edit(e, w, cx, |m| m.add_wired(&ty, at, from).map(|_| ()));
                });
            }
            CanvasEvent::ViewChanged | CanvasEvent::Request(_) => {}
        }
    }

    fn drop_on_graph(&mut self, asset: &AssetDrag, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, ty, prop)) = PLAYERS.iter().find(|p| p.0 == asset.kind) else {
            return;
        };
        let at = self
            .canvas
            .read(cx)
            .window_to_graph(window.mouse_position());
        let id = asset.id.to_string();
        edit(self, window, cx, |m| {
            m.as_one(&t!("SkeletalEditor.GraphMod.AddPlayer"), |m| {
                let node = m.add_node(ty, (at.x, at.y))?;
                m.set_property(&node, prop, json!(id))
            })
        });
    }

    // ---- going about ------------------------------------------------------

    fn go(&mut self, target: GraphRef, _: &mut Window, cx: &mut Context<Self>) {
        self.model.end_gesture();
        if self.model.open_graph(target) {
            self.show_graph(cx);
        }
        cx.notify();
    }

    /// Open the graph inside a node, making it if there is none.
    fn enter(&mut self, node: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Ok(target) = self.model.ensure_subgraph(node) {
            self.go(target, window, cx);
        }
    }

    /// Up to the graph this one is in, with what opens it selected.
    fn up(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let GraphRef::Sub(id) = self.model.active().clone() else {
            return false;
        };
        let (parent, node) = self
            .model
            .owner_of(&id)
            .unwrap_or((GraphRef::Main, String::new()));
        self.go(parent, window, cx);
        self.pick(&node, cx);
        true
    }

    fn pick(&mut self, node: &str, cx: &mut Context<Self>) {
        if self.model.select_node(node) && !self.in_machine() {
            let id = node.to_string();
            self.canvas.update(cx, |c, cx| c.select_nodes([id], cx));
        }
    }

    fn fit(&mut self, cx: &mut Context<Self>) {
        if self.in_machine() {
            self.fit_machine();
        } else {
            self.canvas.update(cx, frame);
        }
        cx.notify();
    }

    fn add(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        if self.in_machine() {
            let place = self.machine_middle(cx);
            self.offer_states(at, place, window, cx);
        } else {
            self.canvas.update(cx, |c, cx| {
                let size = c.viewport();
                let at = graphy_render::Vec2::new(size.x * 0.35, size.y * 0.25);
                let place = c.window_to_graph(c.local_to_window(at));
                c.open_picker(at, place, None, cx);
            });
        }
    }

    // ---- panels -----------------------------------------------------------

    /// Every graph worth a line: rules that fit on their arrow are left out.
    fn graphs(&self) -> Vec<GraphRow> {
        let asset = self.model.asset();
        let mut rows = vec![GraphRow {
            graph: GraphRef::Main,
            name: t!("SkeletalEditor.GraphMod.MainGraph").to_string(),
            depth: 0,
            icon: IconName::GitBranch,
            state: None,
        }];
        let mut next = 0;
        while next < rows.len() && rows.len() < 512 {
            let (depth, graph) = (rows[next].depth + 1, rows[next].graph.clone());
            next += 1;
            let graph = match &graph {
                GraphRef::Main => &asset.main,
                GraphRef::Sub(id) => match asset.subgraph(id) {
                    Some(s) => &s.graph,
                    None => continue,
                },
            };
            let mut inside: Vec<GraphRow> = Vec::new();
            for node in graph.nodes.values() {
                for p in node_def(&node.node_type).map_or(&[][..], |d| d.props) {
                    let id = node.properties.get(p.name).and_then(Value::as_str);
                    let (PropKind::SubGraph(kind), Some(sub)) =
                        (p.kind, id.and_then(|id| asset.subgraph(id)))
                    else {
                        continue;
                    };
                    let rule = kind == GraphKind::TransitionRule;
                    let known = rows
                        .iter()
                        .chain(&inside)
                        .any(|r| r.graph == GraphRef::Sub(sub.id.clone()));
                    let open = *self.model.active() == GraphRef::Sub(sub.id.clone());
                    if known || (rule && !open && SimpleRule::read(&sub.graph).is_some()) {
                        continue;
                    }
                    let state = (kind == GraphKind::StatePose).then(|| node.id.clone());
                    inside.push(GraphRow {
                        graph: GraphRef::Sub(sub.id.clone()),
                        name: match state {
                            Some(_) => self.model.node_name(graph, &node.id),
                            None => sub.name.clone(),
                        },
                        depth,
                        icon: match kind {
                            GraphKind::StateMachine => IconName::Network,
                            GraphKind::StatePose => IconName::User,
                            _ => IconName::GitBranch,
                        },
                        state,
                    });
                }
            }
            inside.sort_by_key(|r| (r.state.is_none(), r.name.to_lowercase()));
            rows.splice(next..next, inside);
        }
        rows
    }

    fn weight_of(&self, state: &str) -> f32 {
        let live = self.live.states.iter().find(|s| s.node == state);
        live.map_or(0.0, |s| s.weight)
    }

    /// The left panel: graphs and parameters, with what is active lit.
    fn structure(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let line = |id: (&'static str, usize), on: bool| {
            h_flex()
                .id(id)
                .w_full()
                .h(px(26.0))
                .px_2()
                .gap_2()
                .items_center()
                .text_xs()
                .cursor_pointer()
                .bg(if on {
                    theme.list_active
                } else {
                    theme.transparent
                })
                .when(!on, |r| r.hover(|s| s.bg(theme.secondary)))
        };
        let title = |text: String| {
            h_flex()
                .w_full()
                .h(px(30.0))
                .px_2()
                .items_center()
                .text_xs()
                .font_semibold()
                .child(div().flex_1().child(text))
        };
        let active = self.model.active().clone();
        let graphs: Vec<_> = self
            .graphs()
            .into_iter()
            .enumerate()
            .map(|(i, row)| {
                let glow = row.state.as_deref().map_or(0.0, |s| self.weight_of(s));
                let target = row.graph.clone();
                line(("graph", i), row.graph == active)
                    .pl(px(8.0 + 14.0 * row.depth as f32))
                    .on_click(cx.listener(move |e, _, w, cx| e.go(target.clone(), w, cx)))
                    .child(
                        Icon::new(row.icon)
                            .size(px(14.0))
                            .text_color(theme.muted_foreground),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(row.name))
                    .child(
                        div()
                            .size(px(7.0))
                            .rounded_full()
                            .bg(theme.blue.opacity(glow)),
                    )
            })
            .collect();
        let picked = match &self.model.selection {
            AnimSelection::GraphParameter { name } => Some(name.clone()),
            _ => None,
        };
        let params: Vec<_> = self
            .model
            .asset()
            .parameters
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let shown = match self.value(&p.name) {
                    Value::Bool(on) => {
                        if on {
                            t!("SkeletalEditor.GraphMod.On").to_string()
                        } else {
                            t!("SkeletalEditor.GraphMod.Off").to_string()
                        }
                    }
                    Value::Number(n) => {
                        let n = n.as_f64().unwrap_or(0.0);
                        format!("{}", (n * 100.0).round() / 100.0)
                    }
                    _ => String::new(),
                };
                let name = p.name.clone();
                line(("parameter", i), picked.as_ref() == Some(&p.name))
                    .on_click(cx.listener(move |e, _, _, cx| {
                        e.model.selection = AnimSelection::GraphParameter { name: name.clone() };
                        cx.notify();
                    }))
                    .child(div().size(px(9.0)).rounded_full().bg(pin_color(p.ty)))
                    .child(div().flex_1().min_w_0().truncate().child(p.name.clone()))
                    .child(div().text_color(theme.muted_foreground).child(shown))
            })
            .collect();
        let me = cx.entity().downgrade();
        let add = Button::new("parameter-add")
            .icon(IconName::Plus)
            .ghost()
            .xsmall()
            .tooltip(t!("SkeletalEditor.GraphMod.AddParameter").to_string())
            .popup_menu(move |mut menu, _, _| {
                for (label, ty) in [
                    ("SkeletalEditor.GraphMod.Number", ParamType::Float),
                    ("SkeletalEditor.GraphMod.OnOrOff", ParamType::Bool),
                    ("SkeletalEditor.GraphMod.WholeNumber", ParamType::Int),
                    ("SkeletalEditor.GraphMod.Vector", ParamType::Vector),
                ] {
                    menu = menu.item(entry(&me, t!(label).to_string(), move |e, w, cx| {
                        edit(e, w, cx, |m| {
                            let taken = |n: &str| m.asset().parameter(n).is_some();
                            let name = (1..).map(|i| format!("Param{i}")).find(|n| !taken(n));
                            m.add_parameter(&name.unwrap_or_default(), ty).map(|_| ())
                        });
                    }));
                }
                menu
            });
        v_flex()
            .id("graph-structure")
            .size_full()
            .overflow_y_scroll()
            .py_1()
            .children(graphs)
            .child(
                title(t!("SkeletalEditor.GraphMod.Parameters").to_string())
                    .mt_2()
                    .border_t_1()
                    .border_color(theme.border)
                    .child(add),
            )
            .children(params)
            .child(
                div()
                    .p_2()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(
                        t!("SkeletalEditor.GraphMod.GameplaySetsTheseEveryFrameThe").to_string(),
                    ),
            )
            .into_any_element()
    }

    /// Bars of the share each active state has.
    fn now_playing(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let mut rows = Vec::new();
        for (_, kind, graph) in self.model.asset().graphs() {
            if kind != GraphKind::StateMachine {
                continue;
            }
            let mut states: Vec<_> = graph
                .nodes
                .values()
                .filter(|n| n.node_type == "sm.state")
                .map(|n| (self.model.node_name(graph, &n.id), self.weight_of(&n.id)))
                .collect();
            states.sort_by(|a, b| a.0.cmp(&b.0));
            rows.extend(states);
        }
        if rows.is_empty() {
            let text = t!("SkeletalEditor.GraphMod.ThisGraphHasNoStateMachine").to_string();
            return div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(text)
                .into_any_element();
        }
        v_flex()
            .w_full()
            .gap_2()
            .children(rows.into_iter().map(|(name, weight)| {
                v_flex()
                    .gap_1()
                    .child(
                        h_flex().text_xs().child(div().flex_1().child(name)).child(
                            div()
                                .text_color(theme.muted_foreground)
                                .child(format!("{:.0}%", weight * 100.0)),
                        ),
                    )
                    .child(
                        div()
                            .h(px(3.0))
                            .w_full()
                            .rounded_full()
                            .bg(theme.secondary)
                            .child(
                                div()
                                    .h_full()
                                    .rounded_full()
                                    .bg(theme.blue)
                                    .w(relative(weight)),
                            ),
                    )
            }))
            .into_any_element()
    }

    fn bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let crumbs = self.model.breadcrumb();
        let last = crumbs.len() - 1;
        let path = crumbs
            .into_iter()
            .enumerate()
            .flat_map(|(i, (graph, name))| {
                let arrow = (i > 0).then(|| {
                    Icon::new(IconName::ChevronRight)
                        .size(px(12.0))
                        .text_color(theme.muted_foreground)
                        .into_any_element()
                });
                let crumb = Button::new(("crumb", i))
                    .label(name)
                    .ghost()
                    .xsmall()
                    .when(i < last, |b| b.text_color(theme.muted_foreground))
                    .on_click(cx.listener(move |e, _, w, cx| e.go(graph.clone(), w, cx)));
                arrow.into_iter().chain([crumb.into_any_element()])
            });
        let path: Vec<AnyElement> = path.collect();
        h_flex()
            .w_full()
            .h(px(36.0))
            .flex_shrink_0()
            .px_2()
            .gap_1()
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .children(path)
            .child(div().flex_1())
            .child(
                Button::new("graph-add")
                    .icon(IconName::Plus)
                    .label(if self.in_machine() {
                        t!("SkeletalEditor.GraphMod.State").to_string()
                    } else {
                        t!("SkeletalEditor.GraphMod.Node").to_string()
                    })
                    .ghost()
                    .small()
                    .tooltip(t!("SkeletalEditor.GraphMod.AddTab").to_string())
                    .on_click(cx.listener(|e, click: &ClickEvent, w, cx| {
                        e.add(click.position(), w, cx);
                        cx.notify();
                    })),
            )
            .child(tool(
                "graph-fit",
                IconName::ScaleFrameEnlarge,
                t!("SkeletalEditor.GraphMod.FitGraphF").to_string(),
                cx,
                |e, _, cx| e.fit(cx),
            ))
            .into_any_element()
    }

    /// The character running this graph, with its parameters.
    fn preview_card(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let ui = Ui::new(self, cx);
        let params: Vec<_> = self
            .model
            .asset()
            .parameters
            .iter()
            .map(|p| (p.name.clone(), p.ty))
            .collect();
        let rows: Vec<AnyElement> = params
            .into_iter()
            .map(|(name, ty)| {
                let (key, set) = (format!("live-{name}"), name.clone());
                let value = self.value(&name);
                let number = value.as_f64().unwrap_or(0.0) as f32;
                let [lo, hi] = self.range(&name);
                let control = match ty {
                    ParamType::Bool => ui.switch(
                        &key,
                        value.as_bool().unwrap_or(false),
                        move |e, on, _, cx| e.try_value(&set, json!(on), cx),
                    ),
                    ParamType::Float => ui.slider(
                        &key,
                        number,
                        Num::range(lo, hi),
                        move |e, v, _, cx| e.try_value(&set, json!(v), cx),
                        cx,
                    ),
                    ParamType::Int => ui.slider(
                        &key,
                        number,
                        Num::range(lo, hi),
                        move |e, v, _, cx| e.try_value(&set, json!(v.round() as i64), cx),
                        cx,
                    ),
                    ParamType::Vector => {
                        let at =
                            |i: usize| value.get(i).and_then(Value::as_f64).unwrap_or(0.0) as f32;
                        let v = [at(0), at(1), at(2)];
                        let parts = (0..3).map(|i| {
                            let (set, key) = (set.clone(), format!("{key}-{i}"));
                            ui.number(
                                &key,
                                v[i],
                                crate::studio::fields::NUM.axis(i),
                                move |e, x, _, cx| {
                                    let mut v = v;
                                    v[i] = x;
                                    e.try_value(&set, json!(v), cx)
                                },
                                cx,
                            )
                        });
                        h_flex().flex_1().gap_1().children(parts).into_any_element()
                    }
                };
                ui.row(&name, vec![control], cx)
            })
            .collect();
        let playing = self.shell.clock.playing;
        v_flex()
            .absolute()
            .right(px(10.0))
            .bottom(px(10.0))
            .w(px(330.0))
            .max_w(relative(0.46))
            .h(px(380.0))
            .max_h(relative(0.64))
            .occlude()
            .overflow_hidden()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .shadow_lg()
            .child(
                h_flex()
                    .h(px(32.0))
                    .flex_shrink_0()
                    .px_2()
                    .gap_1()
                    .items_center()
                    .border_b_1()
                    .border_color(theme.border)
                    .text_xs()
                    .child(Icon::new(IconName::Eye).size(px(14.0)))
                    .child(
                        div()
                            .flex_1()
                            .child(t!("SkeletalEditor.GraphMod.LivePreview").to_string()),
                    )
                    .child(tool(
                        "card-restart",
                        IconName::Refresh,
                        t!("SkeletalEditor.GraphMod.StartOver").to_string(),
                        cx,
                        |e, _, _| {
                            (e.preview, e.built) = (None, None);
                        },
                    ))
                    .child(tool(
                        "card-play",
                        if playing {
                            IconName::Pause
                        } else {
                            IconName::Play
                        },
                        t!("SkeletalEditor.GraphMod.PlayOrPauseSpace").to_string(),
                        cx,
                        |e, _, _| e.shell.clock.playing ^= true,
                    )),
            )
            .child(div().flex_1().min_h(px(80.0)).child(self.stage.clone()))
            .when(!rows.is_empty(), |card| {
                card.child(
                    v_flex()
                        .id("live-parameters")
                        .max_h(px(150.0))
                        .flex_shrink_0()
                        .overflow_y_scroll()
                        .px_3()
                        .py_2()
                        .gap_1()
                        .border_t_1()
                        .border_color(theme.border)
                        .children(rows),
                )
            })
            .into_any_element()
    }
}

/// The span of values worth trying for each parameter: what its author said,
/// or what the graph's rules and blend spaces do with it.
fn ranges(asset: &AnimationGraphAsset, source: &dyn AssetSource) -> HashMap<String, [f32; 2]> {
    let mut out: HashMap<String, [f32; 2]> = HashMap::new();
    let mut reach = |name: &str, lo: f32, hi: f32| {
        let r = out.entry(name.to_string()).or_insert([0.0, 0.0]);
        *r = [r[0].min(lo), r[1].max(hi)];
    };
    for (_, _, g) in asset.graphs() {
        for wire in &g.connections {
            let (Some(from), Some(to)) = (
                g.nodes.get(&wire.source_node),
                g.nodes.get(&wire.target_node),
            ) else {
                continue;
            };
            let Some(name) = from.properties.get("parameter").and_then(Value::as_str) else {
                continue;
            };
            match to.node_type.as_str() {
                "math.compare" => {
                    let b = to
                        .properties
                        .get("b")
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0) as f32;
                    reach(name, b.min(0.0) * 2.0, b.max(0.0) * 2.0);
                }
                "anim.blend_space_player" => {
                    let id = to.properties.get("blend_space").and_then(Value::as_str);
                    let Some(space) = id.and_then(|id| source.blend_space(id)) else {
                        continue;
                    };
                    let axis = match wire.target_pin.as_str() {
                        "x" => Some(&space.x_axis),
                        "y" => space.y_axis.as_ref(),
                        _ => None,
                    };
                    if let Some(axis) = axis {
                        reach(name, axis.min, axis.max);
                    }
                }
                _ => {}
            }
        }
    }
    for p in &asset.parameters {
        let r = out.entry(p.name.clone()).or_insert([0.0, 0.0]);
        let v = p.default.as_f64().unwrap_or(0.0) as f32;
        *r = p.range.unwrap_or([r[0].min(v), r[1].max(v)]);
        if r[1] - r[0] < 1e-6 {
            r[1] = r[0] + 1.0;
        }
    }
    out
}

impl Studio for GraphEditor {
    type Model = AnimGraphModel;
    const KIND: Kind = Kind {
        title: "SkeletalEditor.GraphMod.AnimationGraph",
        icon: IconName::GitBranch,
        left: "SkeletalEditor.GraphMod.Graphs",
        center: "SkeletalEditor.GraphMod.Graph",
        bottom: None,
        assets: true,
    };

    fn model(&self) -> &AnimGraphModel {
        &self.model
    }
    fn model_mut(&mut self) -> &mut AnimGraphModel {
        &mut self.model
    }
    fn shell(&self) -> &Shell<Self> {
        &self.shell
    }
    fn shell_mut(&mut self) -> &mut Shell<Self> {
        &mut self.shell
    }

    fn left(&mut self, _: &mut Window, _: &mut Context<Self>) -> AnyElement {
        self.list.clone().into_any_element()
    }

    fn center(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let graph = if self.in_machine() {
            self.machine.clone().into_any_element()
        } else {
            self.canvas.clone().into_any_element()
        };
        let machine = self.in_machine();
        v_flex()
            .size_full()
            .child(self.bar(cx))
            .child(
                div()
                    .id("graph-area")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(graph)
                    .when(!machine, |area| {
                        area.on_drop(
                            cx.listener(|e, asset: &AssetDrag, w, cx| {
                                e.drop_on_graph(asset, w, cx)
                            }),
                        )
                    })
                    .child(self.preview_card(cx)),
            )
            .into_any_element()
    }

    fn right(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let ui = Ui::new(self, cx);
        let rows = self.properties(&ui, cx);
        v_flex()
            .id("graph-properties")
            .size_full()
            .overflow_y_scroll()
            .children(rows)
            .into_any_element()
    }

    fn run(&mut self, dt: f32) -> f32 {
        let clock = &self.shell.clock;
        if clock.playing {
            dt * clock.rate
        } else {
            0.0
        }
    }

    fn moving(&self) -> bool {
        self.stale() && self.rig.rig.is_some()
    }

    fn tick(&mut self, dt: f32, _: &mut Window, _: &mut Context<Self>) {
        self.pose(dt);
    }

    fn menu(&self, menu: PopupMenu, me: WeakEntity<Self>) -> PopupMenu {
        menu.item(entry(
            &me,
            t!("SkeletalEditor.GraphMod.DeleteSelected").to_string(),
            |e, w, cx| e.delete(w, cx),
        ))
        .separator()
        .item(entry(
            &me,
            t!("SkeletalEditor.GraphMod.UpOneGraph").to_string(),
            |e, w, cx| {
                e.up(w, cx);
            },
        ))
        .item(entry(
            &me,
            t!("SkeletalEditor.GraphMod.FitGraph").to_string(),
            |e, _, cx| e.fit(cx),
        ))
        .item(entry(
            &me,
            t!("SkeletalEditor.GraphMod.GraphSettings").to_string(),
            |e, _, _| e.model.selection = AnimSelection::None,
        ))
    }

    fn hints(&self) -> Vec<(&'static str, &'static str)> {
        let first = match self.in_machine() {
            true => (
                "SkeletalEditor.GraphMod.DragBorderOfAState",
                "SkeletalEditor.GraphMod.NewTransition",
            ),
            false => (
                "SkeletalEditor.GraphMod.DragAPin",
                "SkeletalEditor.GraphMod.Connect",
            ),
        };
        vec![
            ("SkeletalEditor.GraphMod.Tab", "SkeletalEditor.GraphMod.Add"),
            (
                "SkeletalEditor.GraphMod.DoubleClick",
                "SkeletalEditor.GraphMod.Open",
            ),
            first,
            (
                "SkeletalEditor.GraphMod.Backspace",
                "SkeletalEditor.GraphMod.UpOneGraph2",
            ),
            (
                "SkeletalEditor.GraphMod.MiddleDrag",
                "SkeletalEditor.GraphMod.Pan",
            ),
            (
                "SkeletalEditor.GraphMod.Wheel",
                "SkeletalEditor.GraphMod.Zoom",
            ),
        ]
    }

    fn key(&mut self, key: &Keystroke, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match key.key.as_str() {
            "tab" => self.add(window.mouse_position(), window, cx),
            "f" => self.fit(cx),
            "backspace" => return self.up(window, cx),
            _ => return false,
        }
        true
    }

    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.model.selection.clone() {
            AnimSelection::GraphNode { id } => {
                edit(self, window, cx, |m| m.delete_node(&id));
            }
            AnimSelection::GraphParameter { name } => {
                edit(self, window, cx, |m| m.delete_parameter(&name));
            }
            _ => {}
        }
    }

    /// `graph/node`, a graph's id or a parameter's id.
    fn select_location(&mut self, at: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (graph, node) = at.rsplit_once('/').unwrap_or((at, ""));
        let asset = self.model.asset();
        if let Some(p) = asset.parameters.iter().find(|p| p.id == at) {
            self.model.selection = AnimSelection::GraphParameter {
                name: p.name.clone(),
            };
            return;
        }
        let target = match asset.subgraph(graph) {
            Some(sub) => GraphRef::Sub(sub.id.clone()),
            None if graph == "main" => GraphRef::Main,
            None => return,
        };
        self.go(target, window, cx);
        self.pick(node, cx);
        if !self.in_machine() {
            let node = node.to_string();
            self.canvas.update(cx, |c, cx| c.center_on(&node, cx));
        }
    }

    fn after_change(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.follow_rig(cx);
        self.show_graph(cx);
        self.pose(0.0);
    }

    fn after_remote(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.masks_changed();
        self.after_change(window, cx);
    }

    fn skeleton(&self) -> Option<String> {
        self.model
            .asset()
            .skeleton
            .as_ref()
            .map(|s| s.as_str().to_string())
    }

    fn mask_skeleton(&self) -> Option<String> {
        Studio::skeleton(self)
    }

    fn masks_changed(&mut self) {
        let id = Studio::skeleton(self);
        self.library = id.map_or(Vec::new(), |id| {
            skeleton_masks::library(&self.shell.root, &id)
        });
        self.source = ProjectAssets::new(&self.shell.root);
        self.built = None;
        self.shown = None;
    }
}

/// Show the whole graph, lifted clear of the preview in the corner when there
/// is room above it.
fn frame(c: &mut GraphCanvas, cx: &mut Context<GraphCanvas>) {
    c.frame_all(cx);
    let (pan, zoom) = c.view();
    let Some(bounds) = c.scene().bounds() else {
        return;
    };
    let top = (bounds.min.y + pan.y) * zoom;
    let lift = (top - 60.0).min(c.viewport().y * 0.2);
    if lift > 0.0 {
        c.set_view(
            graphy_render::Vec2::new(pan.x, pan.y - lift / zoom),
            zoom,
            cx,
        );
    }
}
