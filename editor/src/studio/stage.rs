//! The 3D view every editor shares: posed characters with their bones, marks
//! that can be clicked and dragged, move arrows and rotation rings.
//!
//! An editor says what to show with a [`Scene`] borrowed from its own state and
//! gets a [`StageEv`] back. The stage owns the camera and the GPU surface.
//!
//! | Input                        | Action                              |
//! |------------------------------|-------------------------------------|
//! | Drag / Alt+drag              | Orbit                               |
//! | Middle drag                  | Pan                                 |
//! | Right drag, with WASD        | Look and fly                        |
//! | Alt+right drag, wheel        | Zoom                                |
//! | Click, double-click a bone   | Select, frame                       |

use rust_i18n::t;
use std::collections::HashMap;
use std::sync::Arc;

use gpui::prelude::FluentBuilder;
use gpui::*;
use ui::button::{Button, ButtonVariants};
use ui::{h_flex, ActiveTheme, IconName, PixelsExt, Selectable, Sizable};

use super::surface::{segment_distance, HitKey, Pt, Rgba4};
use crate::core::skmesh::SkeletalMeshAsset;
use crate::core::{AnimationClip, Mat4, Skeleton, Transform, Vec3};
use crate::rendering::viewport::camera::{FlyInput, OrbitCamera};
use crate::rendering::viewport::renderer::{SceneFrame, ViewportRenderer};
use crate::rendering::viewport::scene::{
    build_gizmo, build_scene, GizmoLayout, SceneGeometry, SceneInput, SkinInput, ViewOptions,
};
use crate::rendering::viewport::skinning::{SkinCache, SkinFrame};
use crate::rendering::viewport::types::{
    JointInstance, RibbonSegment, ViewportUniforms, JOINT_KEY, JOINT_SELECTED,
};
use crate::style::{srgb_to_linear, Palette};
use physics_api::SkeletalPhysicsAsset;
use skeletal_assets::morph::weights_of;
use skeletal_assets::runtime::pose::Curves;
use skeletal_assets::sockets::Sockets;

pub type World = HashMap<String, Mat4>;

/// One character on the stage.
pub struct Actor<'a> {
    pub skeleton: &'a Skeleton,
    pub world: &'a World,
    pub mesh: Option<&'a Arc<SkeletalMeshAsset>>,
    /// The pose's curves: those named like a morph target of the mesh are its
    /// weight.
    pub curves: Option<&'a Curves>,
    pub at: Vec3,
    /// The mesh's colour, instead of the neutral one. Alpha below one is a ghost.
    pub color: Option<Rgba4>,
    /// How much of the tint colour each bone's skin takes.
    pub tint: Option<(&'a HashMap<String, f32>, Rgba4)>,
    /// Bones drawn in their own colour (linear).
    pub bone_colors: Option<&'a HashMap<String, [f32; 4]>>,
    pub bones: bool,
    pub pickable: bool,
    pub selected: Option<&'a str>,
    /// The clip and time behind the pose, for onion skin and motion trails.
    pub clip: Option<(&'a AnimationClip, f32)>,
    pub sockets: Option<(&'a Sockets, Option<&'a str>)>,
    /// The mesh's detail level, 0 the finest.
    pub lod: usize,
    /// The colliders and joints to outline on the character.
    pub physics: Option<&'a SkeletalPhysicsAsset>,
}

impl<'a> Actor<'a> {
    pub fn new(skeleton: &'a Skeleton, world: &'a World) -> Self {
        Self {
            skeleton,
            world,
            mesh: None,
            curves: None,
            at: Vec3::ZERO,
            color: None,
            tint: None,
            bone_colors: None,
            bones: true,
            pickable: true,
            selected: None,
            clip: None,
            sockets: None,
            lod: 0,
            physics: None,
        }
    }
}

/// A round handle at a point of the scene.
pub struct Mark {
    pub key: HitKey,
    pub at: Vec3,
    pub color: Rgba4,
    pub size: f32,
    pub active: bool,
    pub label: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Move,
    Rotate,
}

#[derive(Default)]
pub struct Scene<'a> {
    pub actors: Vec<Actor<'a>>,
    pub marks: Vec<Mark>,
    /// Lines between points, in the overlay's colours.
    pub lines: Vec<(Vec3, Vec3, f32, Rgba4)>,
    pub gizmo: Option<(Vec3, Tool)>,
    pub onion: bool,
    /// The path of the selected bone.
    pub trail: bool,
    /// Shown in place of the scene when there is nothing to pose.
    pub message: Option<String>,
    /// Shown small in the corner.
    pub caption: Option<String>,
}

#[derive(Clone, Debug)]
pub enum StageEv {
    /// A click: the actor and bone under it, or nothing.
    Pick(Option<(usize, String)>, Modifiers),
    Click(HitKey),
    /// A mark is dragged to a point in the view plane.
    Drag(HitKey, Vec3),
    /// Move arrows: how far along the axis since the drag began.
    Move(Vec3),
    /// Rotation rings: the axis and degrees since the drag began.
    Rotate(Vec3, f32),
    /// The drag of a mark, arrow or ring begins and ends.
    Begin,
    End,
}

pub struct StageSpec<E: 'static> {
    pub scene: for<'a> fn(&'a E) -> Scene<'a>,
    pub event: fn(&mut E, StageEv, &mut Window, &mut Context<E>),
    /// The editor's own tools at the end of the floating toolbar.
    pub tools: fn(&mut E, &mut Context<E>) -> Vec<AnyElement>,
}
impl<E> Clone for StageSpec<E> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<E> std::marker::Copy for StageSpec<E> {}

enum Grab {
    Mark(HitKey, Vec3),
    Axis {
        tool: Tool,
        axis: Vec3,
        /// Screen direction that means "more", and how much per pixel.
        dir: Pt,
        per_pixel: f32,
    },
    Orbit,
    Pan,
    Look,
    Dolly,
    Toolbar(Pt),
}

struct Drag {
    grab: Grab,
    start: Pt,
    last: Pt,
    moved: bool,
}

pub struct Stage<E: 'static> {
    editor: WeakEntity<E>,
    spec: StageSpec<E>,
    pub options: ViewOptions,
    pub names: bool,
    /// Without the toolbar, for a preview in a corner.
    pub bare: bool,
    focus: FocusHandle,
    renderer: ViewportRenderer,
    skins: Vec<SkinCache>,
    surface: Option<WgpuSurfaceHandle>,
    camera: OrbitCamera,
    goal: Option<OrbitCamera>,
    fitted: bool,
    drag: Option<Drag>,
    fly: FlyInput,
    view_proj: Mat4,
    origin: Pt,
    size: Pt,
    joints: Vec<(usize, String, String, Vec3)>,
    marks: Vec<(HitKey, Vec3, f32)>,
    /// Axis index, tool and the segment, for the arrows and rings.
    handles: Vec<(usize, Tool, Vec3, Vec3)>,
    center: Vec3,
    bounds: (Vec3, f32),
    axes: GizmoLayout,
    hover: Option<Hover>,
    toolbar: Pt,
    _observe: Subscription,
}

#[derive(Clone, Debug, PartialEq)]
enum Hover {
    Bone(usize, String),
    Mark(HitKey),
    Axis(usize),
}

const AXES: [Vec3; 3] = [
    Vec3 {
        x: 1.0,
        y: 0.0,
        z: 0.0,
    },
    Vec3 {
        x: 0.0,
        y: 1.0,
        z: 0.0,
    },
    Vec3 {
        x: 0.0,
        y: 0.0,
        z: 1.0,
    },
];

fn linear4(c: Rgba4) -> [f32; 4] {
    [
        srgb_to_linear(c[0]),
        srgb_to_linear(c[1]),
        srgb_to_linear(c[2]),
        c[3],
    ]
}

/// Rotate a bone about a world axis: the new transform relative to its parent.
pub fn rotate_in_world(
    parent: Option<&Mat4>,
    local: &Transform,
    axis: Vec3,
    degrees: f32,
) -> Transform {
    let parent = parent.copied().unwrap_or(Mat4::IDENTITY);
    let a = parent.inverse().transform_vector(axis).normalize();
    let (s, c) = (degrees.to_radians() * 0.5).sin_cos();
    let turn = Transform::from_trs([0.0; 3], [a.x * s, a.y * s, a.z * s, c], [1.0; 3]);
    let mut keep = local.clone();
    keep.translation = Vec3::ZERO;
    keep.scale = Vec3::new(1.0, 1.0, 1.0);
    let mut out = local.clone();
    if let Some(t) = Transform::try_from_matrix(&turn.to_matrix().mul(&keep.to_matrix())) {
        out.rotation = t.rotation;
    }
    out
}

/// Move a bone by a world offset: the new transform relative to its parent.
pub fn move_in_world(parent: Option<&Mat4>, local: &Transform, by: Vec3) -> Transform {
    let mut out = local.clone();
    let by = parent.map_or(by, |p| p.inverse().transform_vector(by));
    out.translation = local.translation.add(by);
    out
}

impl<E: 'static> Stage<E> {
    pub fn new(editor: &Entity<E>, spec: StageSpec<E>, cx: &mut App) -> Entity<Self> {
        cx.new(|cx| Self {
            editor: editor.downgrade(),
            spec,
            options: ViewOptions {
                physics: false,
                motion_path: false,
                ..ViewOptions::default()
            },
            names: false,
            bare: false,
            focus: cx.focus_handle(),
            renderer: ViewportRenderer::new(),
            skins: Vec::new(),
            surface: None,
            camera: OrbitCamera::default(),
            goal: None,
            fitted: false,
            drag: None,
            fly: FlyInput::default(),
            view_proj: Mat4::IDENTITY,
            origin: (0.0, 0.0),
            size: (1.0, 1.0),
            joints: Vec::new(),
            marks: Vec::new(),
            handles: Vec::new(),
            center: Vec3::ZERO,
            bounds: (Vec3::ZERO, 1.0),
            axes: GizmoLayout::default(),
            hover: None,
            toolbar: (10.0, 10.0),
            _observe: cx.observe(editor, |_, _, cx| cx.notify()),
        })
    }

    pub fn frame_all(&mut self) {
        let mut goal = self.camera;
        goal.frame_sphere(self.bounds.0, self.bounds.1);
        self.goal = Some(goal);
    }

    /// Frame everything again when the next scene is known.
    pub fn refit(&mut self) {
        self.fitted = false;
    }

    fn frame_bone(&mut self, at: Vec3) {
        let mut goal = self.camera;
        goal.frame_sphere(at, (self.bounds.1 * 0.25).max(0.2));
        self.goal = Some(goal);
    }

    fn project(&self, p: Vec3) -> Option<Pt> {
        let (x, y, _, w) = self.view_proj.transform_clip(p);
        (w > 0.0).then(|| {
            (
                (x / w * 0.5 + 0.5) * self.size.0.max(1.0),
                (0.5 - y / w * 0.5) * self.size.1.max(1.0),
            )
        })
    }

    fn local(&self, p: Point<Pixels>) -> Pt {
        (p.x.as_f32() - self.origin.0, p.y.as_f32() - self.origin.1)
    }

    /// World units per pixel at the depth of a point.
    fn scale_at(&self, p: Vec3) -> f32 {
        let (right, _) = self.camera.right_up();
        match (self.project(p), self.project(p.add(right.scale(0.1)))) {
            (Some(a), Some(b)) => 0.1 / (b.0 - a.0).hypot(b.1 - a.1).max(1e-3),
            _ => self.camera.distance * 0.001,
        }
    }

    fn hit(&self, at: Pt) -> Option<Hover> {
        let mark = self
            .marks
            .iter()
            .filter_map(|(key, p, r)| {
                let q = self.project(*p)?;
                let d = (q.0 - at.0).hypot(q.1 - at.1);
                (d <= r * 0.5 + 5.0).then_some((*key, d))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((key, _)) = mark {
            return Some(Hover::Mark(key));
        }
        let axis = self
            .handles
            .iter()
            .filter_map(|(axis, _, a, b)| {
                let d = segment_distance(at, self.project(*a)?, self.project(*b)?);
                (d <= 7.0).then_some((*axis, d))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((axis, _)) = axis {
            return Some(Hover::Axis(axis));
        }
        self.joints
            .iter()
            .filter_map(|(actor, id, _, p)| {
                let q = self.project(*p)?;
                let d = (q.0 - at.0).hypot(q.1 - at.1);
                (d <= 14.0).then_some((*actor, id, d))
            })
            .min_by(|a, b| a.2.total_cmp(&b.2))
            .map(|(actor, id, _)| Hover::Bone(actor, id.clone()))
    }

    fn send(&self, ev: StageEv, window: &mut Window, cx: &mut App) {
        let event = self.spec.event;
        let _ = self.editor.update(cx, |e, cx| {
            event(e, ev, window, cx);
            cx.notify();
        });
    }

    /// The arrow or ring of `axis` under the pointer, as something to drag.
    fn grab_axis(&self, axis: usize, at: Pt) -> Option<Grab> {
        let (tool, a, b) = self
            .handles
            .iter()
            .filter(|h| h.0 == axis)
            .filter_map(|(_, tool, a, b)| {
                let (p, q) = (self.project(*a)?, self.project(*b)?);
                Some((*tool, p, q, segment_distance(at, p, q)))
            })
            .min_by(|x, y| x.3.total_cmp(&y.3))
            .map(|(t, a, b, _)| (t, a, b))?;
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let length = dx.hypot(dy).max(1e-3);
        let world: f32 = self
            .handles
            .iter()
            .filter(|h| h.0 == axis)
            .map(|h| h.3.sub(h.2).length())
            .next()?;
        let radius = self.scale_at(self.center) * RING_PX;
        let per_pixel = match tool {
            Tool::Move => world / length,
            Tool::Rotate => (world / length) / radius * 180.0 / std::f32::consts::PI,
        };
        Some(Grab::Axis {
            tool,
            axis: AXES[axis],
            dir: (dx / length, dy / length),
            per_pixel: per_pixel.min(match tool {
                Tool::Move => 0.05,
                Tool::Rotate => 2.0,
            }),
        })
    }

    fn down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        self.goal = None;
        let at = self.local(e.position);
        let grab = match e.button {
            MouseButton::Middle => Grab::Pan,
            MouseButton::Right if e.modifiers.alt => Grab::Dolly,
            MouseButton::Right => Grab::Look,
            _ if e.modifiers.alt => Grab::Orbit,
            _ => {
                if let Some(axis) = self.axes.hit(at) {
                    let mut goal = self.camera;
                    goal.snap_to(axis);
                    self.goal = Some(goal);
                    cx.notify();
                    return;
                }
                match self.hit(at) {
                    Some(Hover::Mark(key)) => {
                        let at = self.marks.iter().find(|m| m.0 == key).map(|m| m.1);
                        Grab::Mark(key, at.unwrap_or(Vec3::ZERO))
                    }
                    Some(Hover::Axis(axis)) => self.grab_axis(axis, at).unwrap_or(Grab::Orbit),
                    Some(Hover::Bone(_, id)) if e.click_count >= 2 => {
                        if let Some(p) = self.joints.iter().find(|j| j.1 == id).map(|j| j.3) {
                            self.frame_bone(p);
                        }
                        Grab::Orbit
                    }
                    _ => Grab::Orbit,
                }
            }
        };
        self.drag = Some(Drag {
            grab,
            start: at,
            last: at,
            moved: false,
        });
        cx.notify();
    }

    fn moved(
        &mut self,
        e: &MouseMoveEvent,
        inside: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let at = self.local(e.position);
        let Some(mut drag) = self.drag.take() else {
            let hover = inside.then(|| self.hit(at)).flatten();
            if hover != self.hover {
                self.hover = hover;
                cx.notify();
            }
            return;
        };
        if e.pressed_button.is_none() {
            self.finish(drag, e.modifiers, window, cx);
            return;
        }
        if !drag.moved && (at.0 - drag.start.0).hypot(at.1 - drag.start.1) < 3.0 {
            self.drag = Some(drag);
            return;
        }
        if !drag.moved {
            drag.moved = true;
            if matches!(drag.grab, Grab::Mark(..) | Grab::Axis { .. }) {
                self.send(StageEv::Begin, window, cx);
            }
        }
        let (dx, dy) = (at.0 - drag.last.0, at.1 - drag.last.1);
        let total = (at.0 - drag.start.0, at.1 - drag.start.1);
        drag.last = at;
        match &mut drag.grab {
            Grab::Orbit => self.camera.orbit(dx, dy),
            Grab::Pan => self.camera.pan(dx, dy),
            Grab::Look => self.camera.look(dx, dy),
            Grab::Dolly => self.camera.dolly(dy),
            Grab::Toolbar(from) => {
                self.toolbar = (
                    (from.0 + total.0).clamp(0.0, (self.size.0 - 60.0).max(0.0)),
                    (from.1 + total.1).clamp(0.0, (self.size.1 - 40.0).max(0.0)),
                );
            }
            Grab::Mark(key, from) => {
                let (right, up) = self.camera.right_up();
                let k = self.scale_at(*from);
                let to = from
                    .add(right.scale(total.0 * k))
                    .add(up.scale(-total.1 * k));
                let ev = StageEv::Drag(*key, to);
                self.send(ev, window, cx);
            }
            Grab::Axis {
                tool,
                axis,
                dir,
                per_pixel,
            } => {
                let amount = (total.0 * dir.0 + total.1 * dir.1) * *per_pixel;
                let ev = match tool {
                    Tool::Move => StageEv::Move(axis.scale(amount)),
                    Tool::Rotate => StageEv::Rotate(*axis, amount),
                };
                self.send(ev, window, cx);
            }
        }
        self.drag = Some(drag);
        cx.notify();
    }

    fn finish(&mut self, drag: Drag, mods: Modifiers, window: &mut Window, cx: &mut Context<Self>) {
        self.fly = FlyInput::default();
        match (&drag.grab, drag.moved) {
            (Grab::Mark(..) | Grab::Axis { .. }, true) => self.send(StageEv::End, window, cx),
            (Grab::Mark(key, _), false) => self.send(StageEv::Click(*key), window, cx),
            (Grab::Orbit, false) if !mods.alt => {
                let hit = match self.hit(drag.start) {
                    Some(Hover::Bone(actor, id)) => Some((actor, id)),
                    _ => None,
                };
                self.send(StageEv::Pick(hit, mods), window, cx);
            }
            _ => {}
        }
        cx.notify();
    }

    fn fly_key(&mut self, key: &str, down: bool) -> bool {
        match key {
            "w" => self.fly.forward = down,
            "s" => self.fly.backward = down,
            "a" => self.fly.left = down,
            "d" => self.fly.right = down,
            "e" => self.fly.up = down,
            "q" => self.fly.down = down,
            _ => return false,
        }
        true
    }

    /// Ease toward the goal and fly. Whether anything still moves.
    fn animate(&mut self) -> bool {
        let looking = matches!(self.drag.as_ref().map(|d| &d.grab), Some(Grab::Look));
        let mut moving = looking && self.camera.fly(&self.fly);
        if let Some(goal) = self.goal {
            const EASE: f32 = 0.22;
            let yaw = ((goal.yaw_deg - self.camera.yaw_deg + 540.0).rem_euclid(360.0)) - 180.0;
            let c = &mut self.camera;
            c.yaw_deg += yaw * EASE;
            c.pitch_deg += (goal.pitch_deg - c.pitch_deg) * EASE;
            c.distance += (goal.distance - c.distance) * EASE;
            c.target = c.target.lerp(goal.target, EASE);
            let settled = yaw.abs() < 0.05
                && (goal.pitch_deg - c.pitch_deg).abs() < 0.05
                && (goal.distance - c.distance).abs() < 0.002
                && goal.target.sub(c.target).length() < 0.0005;
            if settled {
                self.camera = goal;
                self.goal = None;
            }
            moving = true;
        }
        moving || looking
    }

    /// Arrows or rings at the gizmo's place, sized for the screen.
    fn push_gizmo(&mut self, geo: &mut SceneGeometry, at: Vec3, tool: Tool, p: &Palette) {
        self.center = at;
        let radius = self.scale_at(at) * RING_PX;
        for (axis, dir) in AXES.into_iter().enumerate() {
            let hot = self.hover == Some(Hover::Axis(axis));
            let color = if hot {
                p.warning
            } else {
                [p.axis_x, p.axis_y, p.axis_z][axis]
            };
            let width = if hot { 4.0 } else { 2.4 };
            let mut line = |a: Vec3, b: Vec3, w: f32| {
                geo.ribbons.push(
                    RibbonSegment::solid(a.to_array(), b.to_array(), w, color).with_bias(0.5),
                );
            };
            match tool {
                Tool::Move => {
                    let end = at.add(dir.scale(radius));
                    line(at, end, width);
                    let side = AXES[(axis + 1) % 3].scale(radius * 0.07);
                    let back = at.add(dir.scale(radius * 0.84));
                    line(end, back.add(side), width);
                    line(end, back.sub(side), width);
                    self.handles.push((axis, tool, at, end));
                }
                Tool::Rotate => {
                    let (u, v) = (AXES[(axis + 1) % 3], AXES[(axis + 2) % 3]);
                    let point = |i: usize| {
                        let (s, c) = (std::f32::consts::TAU * i as f32 / 48.0).sin_cos();
                        at.add(u.scale(c * radius)).add(v.scale(s * radius))
                    };
                    for i in 0..48 {
                        let (a, b) = (point(i), point(i + 1));
                        line(a, b, width);
                        self.handles.push((axis, tool, a, b));
                    }
                }
            }
        }
    }

    fn build(&mut self, editor: &E, palette: &Palette) -> (SceneGeometry, Vec<SkinFrame>, Overlay) {
        let scene = (self.spec.scene)(editor);
        let mut all = SceneGeometry::default();
        let mut skins = Vec::new();
        self.joints.clear();
        self.marks.clear();
        self.handles.clear();
        self.skins
            .resize_with(scene.actors.len(), SkinCache::default);
        let empty = AnimationClip::bind_pose();
        let trails = HashMap::new();
        let mut spheres: Vec<(Vec3, f32)> = Vec::new();
        for (i, actor) in scene.actors.iter().enumerate() {
            let moved: World;
            let world = if actor.at == Vec3::ZERO {
                actor.world
            } else {
                let shift = Mat4::from_translation(actor.at);
                moved = actor
                    .world
                    .iter()
                    .map(|(id, m)| (id.clone(), shift.mul(m)))
                    .collect();
                &moved
            };
            let mut view = self.options;
            view.bones &= actor.bones;
            view.joints = view.bones;
            view.mesh_lod = actor.lod;
            view.physics = actor.physics.is_some();
            view.onion_skin = scene.onion && actor.clip.is_some();
            view.motion_path = scene.trail && actor.clip.is_some();
            let (clip, time) = actor.clip.unwrap_or((&empty, 0.0));
            let skin = self.skins[i].get(actor.mesh, 0);
            let morphs = match (actor.mesh, actor.curves) {
                (Some(mesh), Some(curves)) if !mesh.morph_targets.is_empty() => {
                    weights_of(mesh, |name| curves.get(name).copied().unwrap_or(0.0))
                }
                _ => Vec::new(),
            };
            let hovered = match &self.hover {
                Some(Hover::Bone(a, id)) if *a == i => Some(id.as_str()),
                _ => None,
            };
            let mut geo = build_scene(&SceneInput {
                skeleton: actor.skeleton,
                sockets: actor.sockets,
                clip,
                time,
                range: (0.0, clip.duration),
                selected: actor.selected,
                hovered,
                view,
                palette,
                tracers: actor.bone_colors.map(|colors| (&trails, colors)),
                skin: skin.as_ref().filter(|_| view.mesh).map(|mesh| SkinInput {
                    mesh,
                    weights_of: None,
                    morphs: &morphs,
                }),
                physics: actor.physics,
                world_override: Some(world),
            });
            if let Some(mut frame) = geo.skin.take() {
                if let Some(color) = actor.color {
                    frame.uniforms.color = linear4(color);
                }
                if let Some((weights, color)) = actor.tint {
                    frame.tint(weights, linear4(color));
                }
                skins.push(frame);
            }
            all.mesh.append(&mut geo.mesh);
            all.ghost.append(&mut geo.ghost);
            all.ribbons.append(&mut geo.ribbons);
            all.joints.append(&mut geo.joints);
            all.min_y = if i == 0 {
                geo.min_y
            } else {
                all.min_y.min(geo.min_y)
            };
            if geo.radius > 0.0 {
                spheres.push((geo.center, geo.radius));
            }
            if actor.pickable {
                for (id, p) in geo.joint_positions {
                    let name = actor
                        .skeleton
                        .bone(&id)
                        .map_or_else(|| id.clone(), |b| b.name.clone());
                    self.joints.push((i, id, name, p));
                }
            }
        }
        if let Some(first) = spheres.first().copied() {
            let (mut lo, mut hi) = (first.0, first.0);
            for (c, r) in &spheres {
                lo = Vec3::new(lo.x.min(c.x - r), lo.y.min(c.y - r), lo.z.min(c.z - r));
                hi = Vec3::new(hi.x.max(c.x + r), hi.y.max(c.y + r), hi.z.max(c.z + r));
            }
            if spheres.len() == 1 {
                (all.center, all.radius) = first;
            } else {
                all.center = lo.lerp(hi, 0.5);
                all.radius = hi.sub(lo).length() * 0.36;
            }
        }
        for (a, b, width, color) in &scene.lines {
            all.ribbons.push(
                RibbonSegment::solid(a.to_array(), b.to_array(), *width, linear4(*color))
                    .with_bias(0.3),
            );
        }
        let mut overlay = Overlay {
            message: scene.message.clone(),
            caption: scene.caption.clone(),
            labels: Vec::new(),
            empty: scene.actors.is_empty(),
        };
        for mark in &scene.marks {
            let hot = self.hover == Some(Hover::Mark(mark.key));
            let size = mark.size + if hot { 3.0 } else { 0.0 };
            all.joints.push(JointInstance {
                center: mark.at.to_array(),
                size,
                color: linear4(mark.color),
                style: if mark.active {
                    JOINT_SELECTED
                } else {
                    JOINT_KEY
                },
            });
            self.marks.push((mark.key, mark.at, size));
            if let Some(label) = mark
                .label
                .clone()
                .filter(|_| hot || mark.active || self.names)
            {
                overlay.labels.push((mark.at, label, Some(mark.color)));
            }
        }
        if let Some((at, tool)) = scene.gizmo {
            self.push_gizmo(&mut all, at, tool, palette);
        }
        for (i, id, name, p) in &self.joints {
            let hovered = self.hover == Some(Hover::Bone(*i, id.clone()));
            let selected = scene.actors[*i].selected == Some(id.as_str());
            if hovered || selected || self.names {
                overlay.labels.push((*p, name.clone(), None));
            }
        }
        (all, skins, overlay)
    }

    fn toolbar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let tools = self.spec.tools;
        let extra = self
            .editor
            .update(cx, |e, cx| tools(e, cx))
            .unwrap_or_default();
        let toggle = |id: &'static str,
                      icon: IconName,
                      tip: String,
                      on: bool,
                      flip: fn(&mut Self),
                      cx: &mut Context<Self>| {
            Button::new(id)
                .icon(icon)
                .ghost()
                .xsmall()
                .selected(on)
                .tooltip(tip)
                .on_click(cx.listener(move |this, _, _, cx| {
                    flip(this);
                    cx.notify();
                }))
        };
        let o = self.options;
        h_flex()
            .absolute()
            .left(px(self.toolbar.0))
            .top(px(self.toolbar.1))
            .h(px(32.0))
            .px_1()
            .gap_0p5()
            .items_center()
            .occlude()
            .rounded(theme.radius)
            .bg(theme.background.opacity(0.9))
            .border_1()
            .border_color(theme.border)
            .shadow_md()
            .child(
                div()
                    .w(px(12.0))
                    .text_center()
                    .text_xs()
                    .cursor_grab()
                    .text_color(theme.muted_foreground)
                    .child("\u{22ee}")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, e: &MouseDownEvent, _, cx| {
                            let at = this.local(e.position);
                            this.drag = Some(Drag {
                                grab: Grab::Toolbar(this.toolbar),
                                start: at,
                                last: at,
                                moved: false,
                            });
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    ),
            )
            .child(toggle(
                "v-mesh",
                IconName::User,
                t!("SkeletalEditor.Stage.Mesh").to_string(),
                o.mesh,
                |s| s.options.mesh ^= true,
                cx,
            ))
            .child(toggle(
                "v-bones",
                IconName::SelectPoint3d,
                t!("SkeletalEditor.Stage.Bones").to_string(),
                o.bones,
                |s| s.options.bones ^= true,
                cx,
            ))
            .child(toggle(
                "v-names",
                IconName::Label,
                t!("SkeletalEditor.Stage.BoneNames").to_string(),
                self.names,
                |s| s.names ^= true,
                cx,
            ))
            .child(toggle(
                "v-grid",
                IconName::DotsGrid3x3,
                t!("SkeletalEditor.Stage.GroundGrid").to_string(),
                o.grid,
                |s| s.options.grid ^= true,
                cx,
            ))
            .child(super::clock::rule(cx))
            .child(toggle(
                "v-frame",
                IconName::Maximize,
                t!("SkeletalEditor.Stage.FrameEverythingF").to_string(),
                false,
                |s| s.frame_all(),
                cx,
            ))
            .when(!extra.is_empty(), |bar| bar.child(super::clock::rule(cx)))
            .children(extra)
            .into_any_element()
    }
}

/// Radius of the rings and length of the arrows on screen.
const RING_PX: f32 = 62.0;

struct Overlay {
    message: Option<String>,
    caption: Option<String>,
    labels: Vec<(Vec3, String, Option<Rgba4>)>,
    empty: bool,
}

impl<E: 'static> Focusable for Stage<E> {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl<E: 'static> Render for Stage<E> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(editor) = self.editor.upgrade() else {
            return div().size_full().into_any_element();
        };
        if self.animate() {
            let me = cx.entity().downgrade();
            window.on_next_frame(move |_, cx| {
                let _ = me.update(cx, |_, cx| cx.notify());
            });
        }
        let palette = Palette::from_theme(cx.theme());
        let (geo, skins, overlay) = self.build(editor.read(cx), &palette);
        self.bounds = (geo.center, geo.radius.max(0.25));
        self.camera.set_scene_bounds(self.bounds.0, self.bounds.1);
        if let Some(goal) = &mut self.goal {
            goal.set_scene_bounds(self.bounds.0, self.bounds.1);
        }
        if !self.fitted && geo.radius > 0.0 {
            self.camera.frame_sphere(geo.center, geo.radius * 1.05);
            self.fitted = true;
        }
        let shadow = geo.shadow(&palette);
        self.axes = build_gizmo(
            &self.camera,
            self.size.0.max(1.0),
            self.size.1.max(1.0),
            &palette,
        )
        .layout;
        let theme = cx.theme().clone();
        let labels: Vec<AnyElement> = overlay
            .labels
            .iter()
            .filter_map(|(p, text, color)| {
                let (x, y) = self.project(*p)?;
                Some(
                    div()
                        .absolute()
                        .left(px(x + 11.0))
                        .top(px(y - 10.0))
                        .px_1p5()
                        .rounded(px(4.0))
                        .bg(theme.background.opacity(0.78))
                        .text_size(px(11.0))
                        .text_color(color.map_or(theme.foreground, super::surface::to_hsla))
                        .child(text.clone())
                        .into_any_element(),
                )
            })
            .collect();
        let toolbar = (!self.bare).then(|| self.toolbar(cx));
        let options = self.options;
        let me = cx.entity();
        let driver = {
            let (pre, paint) = (me.clone(), me.clone());
            canvas(
                move |bounds, window, cx| {
                    let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
                    pre.update(cx, |this, cx| {
                        this.origin = (bounds.origin.x.as_f32(), bounds.origin.y.as_f32());
                        this.size = (bounds.size.width.as_f32(), bounds.size.height.as_f32());
                        if this.surface.as_ref().is_some_and(|s| s.is_device_lost()) {
                            this.surface = None;
                            this.renderer = ViewportRenderer::new();
                        }
                        let pending = match &this.surface {
                            Some(surface) => surface.is_resize_pending(),
                            None => {
                                let k = window.scale_factor();
                                this.surface = window
                                    .create_wgpu_surface(
                                        ((this.size.0 * k) as u32).max(64),
                                        ((this.size.1 * k) as u32).max(64),
                                        wgpu::TextureFormat::Bgra8UnormSrgb,
                                    )
                                    .filter(|s| !s.is_device_lost());
                                true
                            }
                        };
                        if pending {
                            let me = cx.entity().downgrade();
                            window.on_next_frame(move |_, cx| {
                                let _ = me.update(cx, |_, cx| cx.notify());
                            });
                        }
                    });
                    hitbox
                },
                move |_, hitbox, window, cx| {
                    paint.update(cx, |this, _| {
                        this.present(&geo, &skins, options, &palette, shadow);
                    });
                    let this = paint.read(cx);
                    let cursor = match (&this.drag, &this.hover) {
                        (Some(_), _) => CursorStyle::ClosedHand,
                        (_, Some(Hover::Bone(..))) => CursorStyle::PointingHand,
                        (_, Some(_)) => CursorStyle::OpenHand,
                        _ => CursorStyle::Arrow,
                    };
                    window.set_cursor_style(cursor, &hitbox);
                    let moves = paint.clone();
                    window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                        if phase == DispatchPhase::Bubble {
                            let inside = hitbox.is_hovered(window);
                            moves.update(cx, |this, cx| {
                                if inside || this.drag.is_some() || this.hover.is_some() {
                                    this.moved(e, inside, window, cx);
                                }
                            });
                        }
                    });
                    let ups = paint.clone();
                    window.on_mouse_event(move |e: &MouseUpEvent, phase, window, cx| {
                        if phase == DispatchPhase::Bubble {
                            ups.update(cx, |this, cx| {
                                if let Some(drag) = this.drag.take() {
                                    this.finish(drag, e.modifiers, window, cx);
                                }
                            });
                        }
                    });
                },
            )
            .absolute()
            .inset_0()
            .size_full()
        };
        div()
            .id("animation-stage")
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(theme.background)
            .track_focus(&self.focus)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::down))
            .on_scroll_wheel(cx.listener(|this, e: &ScrollWheelEvent, _, cx| {
                let d = e.delta.pixel_delta(px(40.0)).y.as_f32() / 40.0;
                this.goal = None;
                this.camera
                    .set_distance(this.camera.distance * (1.0 - d * 0.1));
                cx.notify();
                cx.stop_propagation();
            }))
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                let key = e.keystroke.key.as_str();
                let flying = matches!(this.drag.as_ref().map(|d| &d.grab), Some(Grab::Look));
                if flying && this.fly_key(key, true) {
                } else if key == "f" && !e.keystroke.modifiers.modified() {
                    this.frame_all();
                } else {
                    return;
                }
                cx.stop_propagation();
                cx.notify();
            }))
            .on_key_up(cx.listener(|this, e: &KeyUpEvent, _, _| {
                this.fly_key(e.keystroke.key.as_str(), false);
            }))
            .children(self.surface.clone().map(|s| {
                wgpu_surface(s)
                    .defer_resize_until_mouse_up(true)
                    .absolute()
                    .inset_0()
            }))
            .child(driver)
            .children(labels)
            .when_some(overlay.message, |el, message| {
                el.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .when(!overlay.empty, |m| m.items_end().pb_8())
                        .child(message),
                )
            })
            .when_some(overlay.caption, |el, caption| {
                el.child(
                    div()
                        .absolute()
                        .left_2p5()
                        .bottom_2()
                        .text_size(px(11.0))
                        .text_color(theme.muted_foreground)
                        .child(caption),
                )
            })
            .children(toolbar)
            .into_any_element()
    }
}

impl<E: 'static> Stage<E> {
    fn present(
        &mut self,
        geo: &SceneGeometry,
        skins: &[SkinFrame],
        options: ViewOptions,
        palette: &Palette,
        shadow: [f32; 4],
    ) {
        let Some(surface) = self.surface.clone().filter(|s| !s.is_resize_pending()) else {
            return;
        };
        let Some((view, (w, h))) = surface.back_view_with_size() else {
            return;
        };
        self.view_proj = self.camera.view_proj(w as f32 / h.max(1) as f32);
        let uniforms = ViewportUniforms::new(
            palette,
            self.view_proj,
            self.camera.eye().to_array(),
            [w as f32, h as f32],
            (self.camera.distance * 8.0).max(30.0),
            shadow,
        );
        let gizmo = build_gizmo(&self.camera, w as f32, h as f32, palette);
        self.renderer.render_frame(
            surface.device(),
            surface.queue(),
            &view,
            w,
            h,
            surface.format(),
            &SceneFrame {
                uniforms: &uniforms,
                mesh: &geo.mesh,
                skins,
                ghost: &geo.ghost,
                ribbons: &geo.ribbons,
                joints: &geo.joints,
                gizmo_ribbons: &gizmo.ribbons,
                gizmo_bubbles: &gizmo.bubbles,
                show_grid: options.grid,
                xray: options.xray,
            },
        );
        drop(view);
        surface.swap_buffers();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui::*` brings its own `test`.
    use core::prelude::v1::test;

    #[test]
    fn rotating_in_world_turns_the_bone_about_that_axis() {
        let parent = Mat4::from_euler_xyz_deg(Vec3::new(0.0, 90.0, 0.0));
        let local = Transform {
            rotation: Vec3::new(20.0, 0.0, 10.0),
            ..Transform::default()
        };
        let before = parent.mul(&local.to_matrix());
        let turned = rotate_in_world(Some(&parent), &local, AXES[0], 30.0);
        let after = parent.mul(&turned.to_matrix());
        let want = Mat4::from_euler_xyz_deg(Vec3::new(30.0, 0.0, 0.0)).mul(&before);
        assert!(after.approx_eq(&want, 1e-3), "{after:?} {want:?}");
    }

    #[test]
    fn moving_in_world_undoes_the_parent() {
        let parent = Mat4::from_euler_xyz_deg(Vec3::new(0.0, 0.0, 90.0));
        let out = move_in_world(Some(&parent), &Transform::default(), AXES[0]);
        let p = parent.mul(&out.to_matrix()).transform_point(Vec3::ZERO);
        assert!(p.sub(AXES[0]).length() < 1e-4);
    }
}
