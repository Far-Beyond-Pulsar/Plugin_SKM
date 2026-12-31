//! Montage: clips on slot tracks, cut into sections that say what plays next,
//! shown over the clip they will interrupt.

use rust_i18n::t;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::*;
use plugin_editor_api::PluginError;
use pulsar_reflection::{
    AnimationMontageAssetKind, AnimationSequenceAssetKind, AssetKind, AssetRef, SkeletonAssetKind,
};
use skeletal_assets::bone_mask::BoneMaskSpec;
use skeletal_assets::montage::{
    AnimationMontageAsset, BlendCurve, InterruptPolicy, MontageRootMotion, DEFAULT_SLOT,
    DEFAULT_SLOT_GROUP,
};
use skeletal_assets::notifies::AnimationNotify;
use skeletal_assets::notify_schema::{AnimationNotifyState, NotifyPayloadSchema};
use skeletal_assets::runtime::graph::compile::AssetSource;
use skeletal_assets::runtime::pose::Curves;
use ui::button::{Button, ButtonVariants};
use ui::menu::PopupMenu;
use ui::{h_flex, v_flex, ActiveTheme, IconName, Selectable, Sizable, StyledExt};

use super::events::{self, Events};
use crate::anim_editors::graph_preview::ProjectAssets;
use crate::anim_editors::montage_model::MontageModel;
use crate::anim_editors::notify_edit::NotifyView;
use crate::anim_editors::refs::ProjectRefIndex;
use crate::anim_editors::selection::AnimSelection;
use crate::anim_editors::skin_preview::{world_of, MontagePreview, Rig};
use crate::anim_editors::store::FsStore;
use crate::core::assets::AnimSeqAsset;
use crate::core::{evaluate_world_transforms, Vec3};
use crate::studio::assets;
use crate::studio::clock::{tool, transport};
use crate::studio::fields::{Item, Num, Ui};
use crate::studio::reading::{unread, with_read};
use crate::studio::rig::{self, RigSlot};
use crate::studio::shell::{edit, entry, open_asset, used_by, Kind, Shell, Studio};
use crate::studio::stage::{Actor, Scene, Stage, StageEv, StageSpec, World};
use crate::studio::surface::{
    alpha, hex, mix, to_hsla, Align, AssetDrag, Canvas2d, CanvasSpec, Ev, HitKey, Painter, Pointer,
    Pt, Rgba4,
};
use ui::timeline::{LaneEv, Lanes, Row, RULER};

const SECTIONS: u32 = 3;
const TRACK: u32 = 10;
/// A montage has no frame rate of its own; time is shown at this one.
const FPS: f32 = 30.0;

fn section_color(place: usize) -> Rgba4 {
    const COLORS: [u32; 6] = [0x3b82f6, 0xf97316, 0xa78bfa, 0x22c55e, 0xeab308, 0xec4899];
    hex(COLORS[place % COLORS.len()])
}

/// What is known of a clip that a segment plays.
struct Clip {
    name: String,
    length: f32,
    /// How much the body moves over the clip, 0 to 1.
    motion: Vec<f32>,
}

#[derive(Default, Clone)]
enum Held {
    #[default]
    None,
    Segment {
        id: String,
        start: f32,
    },
    Trim {
        id: String,
        left: bool,
    },
    Section {
        id: String,
        start: f32,
        low: f32,
        high: f32,
    },
}

pub struct MontageEditor {
    model: MontageModel,
    shell: Shell<Self>,
    rig: RigSlot,
    stage: Entity<Stage<Self>>,
    time: Entity<Canvas2d<Self>>,
    lanes: Lanes,
    source: ProjectAssets,
    /// The clips being read.
    reading: Option<Task<()>>,
    clips: HashMap<String, Clip>,
    /// The clip playing underneath, by id. Not part of the asset.
    base: Option<(String, String)>,
    chose_base: bool,
    preview: Option<MontagePreview>,
    /// Why nothing plays.
    trouble: Option<String>,
    built: Option<u64>,
    world: World,
    curves: Curves,
    /// Weights of the selected slot's bones.
    tint: Option<HashMap<String, f32>>,
    /// Top and height of each row on screen.
    places: Vec<(u32, f32, f32)>,
    held: Held,
    grab: f32,
    /// A clip dragged over the tracks: track, start and length.
    dropping: Option<(usize, f32, f32)>,
}

crate::editor_model!(MontageModel, AnimationMontageAssetKind::KIND);
studio_panel!(MontageEditor, "animation-montage-editor");
edits_asset!(MontageEditor);

impl MontageEditor {
    pub fn open(
        path: PathBuf,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Entity<Self>, PluginError> {
        let text = AnimationMontageAsset::default()
            .to_text()
            .unwrap_or_default();
        let model = MontageModel::open(Arc::new(FsStore), &path, &text)
            .map_err(|message| PluginError::Other { message })?;
        Ok(cx.new(|cx| {
            let me = cx.entity();
            let stage = Stage::new(
                &me,
                StageSpec {
                    scene: Self::scene,
                    event: |e, ev, _, _| {
                        if matches!(ev, StageEv::Pick(None, _)) {
                            e.model.selection = AnimSelection::None;
                            e.follow_tint();
                        }
                    },
                    tools: Self::stage_tools,
                },
                cx,
            );
            let time = Canvas2d::new(
                &me,
                CanvasSpec {
                    id: "montage-time",
                    base: Self::paint_time,
                    over: |e: &mut Self, p| e.lanes.over(p, e.shell.clock.t),
                    event: Self::on_time,
                    menu: Some(Self::time_menu),
                    drop: Some(Self::on_drop),
                },
                cx,
            );
            let mut shell = Shell::new(&path, cx);
            shell.window = Some(window.window_handle());
            plugin_editor_api::track_asset(cx);
            shell.live(&stage);
            shell.live(&time);
            let source = ProjectAssets::new(&shell.root);
            let mut this = Self {
                model,
                shell,
                rig: RigSlot::default(),
                stage,
                time,
                lanes: Lanes::new(|| t!("SkeletalEditor.Montage.Frames").to_string(), 200.0),
                source,
                reading: None,
                clips: HashMap::new(),
                base: None,
                chose_base: false,
                preview: None,
                trouble: None,
                built: None,
                world: World::new(),
                curves: Curves::new(),
                tint: None,
                places: Vec::new(),
                held: Held::None,
                grab: 0.0,
                dropping: None,
            };
            this.follow_rig(cx);
            this.catch_up(cx);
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
                e.preview = None;
                e.built = None;
                e.clips.clear();
                e.choose_base();
                e.catch_up(cx);
                if e.rig.fresh {
                    e.stage.update(cx, |s, _| s.refit());
                }
            },
            cx,
        );
    }

    /// Start over an idle, if the character has one.
    fn choose_base(&mut self) {
        if self.chose_base || self.rig.rig.is_none() {
            return;
        }
        self.chose_base = true;
        self.base = assets::sequences(self)
            .into_iter()
            .find(|(_, name)| name.to_lowercase().contains("idle"));
    }

    /// Refresh with what is read, then again when the rest has been.
    fn catch_up(&mut self, cx: &mut Context<Self>) {
        self.refresh();
        let wanted = self.unread_clips();
        if wanted.is_empty() {
            self.reading = None;
            return;
        }
        self.reading = with_read(
            |e| Some(&e.source),
            self,
            wanted,
            cx,
            |e, _| {
                e.built = None;
                e.refresh();
            },
        );
    }

    /// The clips the montage and its base play.
    fn used_clips(&self) -> Vec<String> {
        self.model
            .asset()
            .segments()
            .filter_map(|s| Some(s.sequence.as_ref()?.as_str().to_string()))
            .collect()
    }

    fn unread_clips(&self) -> Vec<(&'static str, String)> {
        let base = self.base.as_ref().map(|b| b.0.clone());
        let wanted = self
            .used_clips()
            .into_iter()
            .chain(base)
            .map(|id| (pulsar_reflection::AnimationSequenceAssetKind::KIND, id))
            .collect();
        unread(&self.source, wanted)
    }

    /// Follow the document: its clips, the preview and the tinted bones.
    fn refresh(&mut self) {
        for id in self.used_clips() {
            self.know(&id);
        }
        let generation = self.model.doc.generation();
        // The preview is built once its clips are read, not before.
        if self.built != Some(generation) && self.unread_clips().is_empty() {
            self.built = Some(generation);
            self.rebuild();
        }
        self.follow_tint();
        self.pose();
    }

    fn know(&mut self, id: &str) {
        if self.clips.contains_key(id)
            || !self
                .source
                .is_read(pulsar_reflection::AnimationSequenceAssetKind::KIND, id)
        {
            return;
        }
        let Some(asset) = self.source.sequence(id) else {
            return;
        };
        self.model
            .durations
            .insert(id.to_string(), asset.clip.duration);
        let Some(rig) = &self.rig.rig else {
            return;
        };
        let clip = Clip {
            name: asset.clip.name.clone(),
            length: asset.clip.duration,
            motion: motion(rig, &asset),
        };
        self.clips.insert(id.to_string(), clip);
    }

    fn rebuild(&mut self) {
        let Some(rig) = self.rig.rig.clone() else {
            return;
        };
        let base = self.base.as_ref().map(|b| b.0.as_str());
        let asset = self.model.asset();
        let made = match &mut self.preview {
            Some(preview) => preview.update(asset, &rig, &self.source, base),
            None => MontagePreview::build(asset, &rig, &self.source, base)
                .map(|preview| self.preview = Some(preview)),
        };
        self.trouble = made.err().map(|errors| {
            let first = errors.first().map(|d| d.message.clone());
            first.unwrap_or_else(|| t!("SkeletalEditor.Montage.TheMontageCannotPlay").to_string())
        });
    }

    fn pose(&mut self) {
        if let (Some(rig), Some(preview)) = (&self.rig.rig, &mut self.preview) {
            let pose = preview.pose_at(self.shell.clock.t);
            self.world = world_of(rig, &pose);
            self.curves.clone_from(&pose.curves);
        } else if let Some(rig) = &self.rig.rig {
            self.world = rig::bind_world(&rig.skeleton);
            self.curves.clear();
        }
    }

    fn follow_tint(&mut self) {
        self.tint = None;
        let (Some(rig), AnimSelection::MontageSlot { track }) =
            (&self.rig.rig, &self.model.selection)
        else {
            return;
        };
        let track = self.model.asset().tracks.iter().find(|t| &t.id == track);
        let Some(track) = track else {
            return;
        };
        let bones = rig.skeleton.bones.iter().map(|b| b.id.clone());
        let weights = match &track.mask {
            Some(mask) => mask
                .weights_in(&rig.skeleton, &rig.runtime.mask_library)
                .unwrap_or_default(),
            None => vec![1.0; rig.skeleton.bones.len()],
        };
        self.tint = Some(bones.zip(weights).collect());
    }

    fn seek(&mut self, t: f32) {
        let (length, _) = self.span();
        self.shell.clock.playing = false;
        self.shell.clock.seek(t, length);
    }

    fn select(&mut self, selection: AnimSelection) {
        self.model.selection = selection;
        self.follow_tint();
    }

    fn scene(&self) -> Scene<'_> {
        let mut scene = Scene {
            message: self.rig.message(),
            caption: self.trouble.clone(),
            ..Scene::default()
        };
        if let Some(rig) = &self.rig.rig {
            let mut actor = Actor::new(&rig.skeleton, &self.world);
            actor.mesh = rig.mesh.as_ref();
            actor.curves = Some(&self.curves);
            actor.pickable = false;
            actor.tint = self.tint.as_ref().map(|t| (t, hex(0x8b5cf6)));
            scene.actors.push(actor);
        }
        scene
    }

    fn stage_tools(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let ui = Ui::new(self, cx);
        let now = self.base.as_ref().map(|b| b.0.clone());
        let name = self.base.as_ref().map_or(
            t!("SkeletalEditor.Montage.ReferencePose").to_string(),
            |b| b.1.clone(),
        );
        let pick = ui.choice(
            "montage-base",
            name,
            move |e, _| {
                let none = [None].into_iter();
                none.chain(assets::sequences(e).into_iter().map(Some))
                    .map(|clip| {
                        let label = clip.as_ref().map_or(
                            t!("SkeletalEditor.Montage.ReferencePose").to_string(),
                            |c| c.1.clone(),
                        );
                        let on = clip.as_ref().map(|c| &c.0) == now.as_ref();
                        Item::new(label, move |e: &mut Self, _, cx| {
                            e.base = clip.clone();
                            e.built = None;
                            e.catch_up(cx);
                            e.pose();
                            cx.notify();
                        })
                        .checked(on)
                    })
                    .collect()
            },
            cx,
        );
        vec![h_flex()
            .gap_1p5()
            .items_center()
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(t!("SkeletalEditor.Montage.PlayingOver").to_string()),
            )
            .child(div().w(px(130.0)).flex().child(pick))
            .into_any_element()]
    }

    // ---- time surface ---------------------------------------------------

    fn mask_name(&self, mask: Option<&BoneMaskSpec>) -> String {
        match mask {
            None => t!("SkeletalEditor.Montage.WholeBody").to_string(),
            Some(m) => m
                .profile
                .clone()
                .unwrap_or_else(|| t!("SkeletalEditor.Montage.OwnMask").to_string()),
        }
    }

    fn paint_time(&mut self, p: &mut Painter) {
        let mut rows = vec![Row::new(
            SECTIONS,
            t!("SkeletalEditor.Montage.Sections").to_string(),
            32.0,
        )
        .color(p.look.fg)
        .add(t!("SkeletalEditor.Montage.StartASectionAtThePlayhead").to_string())];
        for (i, track) in self.model.asset().tracks.iter().enumerate() {
            let on = matches!(&self.model.selection, AnimSelection::MontageSlot { track: t } if *t == track.id);
            rows.push(
                Row::new(TRACK + i as u32, track.slot.clone(), 52.0)
                    .color(hex(0xa78bfa))
                    .right(self.mask_name(track.mask.as_ref()))
                    .selected(on),
            );
        }
        rows.extend(events::rows(self));
        let mut lanes = self.lanes.clone();
        let mut places = Vec::new();
        let this = &*self;
        lanes.paint(
            p,
            this.model.timeline_limit(),
            FPS,
            &rows,
            |p, l, i, y, h| {
                let id = rows[i].id;
                places.push((id, y, h));
                if events::paint(this, p, l, id, y) {
                    return;
                }
                match id {
                    SECTIONS => this.paint_sections(p, l, y, h),
                    _ => this.paint_track(p, l, (id - TRACK) as usize, y, h),
                }
            },
        );
        self.lanes = lanes;
        self.places = places;
        self.paint_blends(p);
        self.paint_jumps(p);
    }

    fn paint_sections(&self, p: &mut Painter, l: &Lanes, y: f32, h: f32) {
        let sections = &self.model.asset().sections;
        let t = self.shell.clock.t;
        for (place, (i, start, end)) in self.model.section_spans().into_iter().enumerate() {
            let s = &sections[i];
            let (a, b) = (l.x(start), l.x(end).max(l.x(start) + 4.0));
            let on = matches!(&self.model.selection, AnimSelection::MontageSection { id } if *id == s.id);
            let color = section_color(place);
            let live = t >= start && t < end;
            let hot = p.hit(
                HitKey::new("section", i as u32, 0),
                a,
                y + 3.0,
                b - a,
                h - 6.0,
                CursorStyle::PointingHand,
            );
            let next = s
                .next
                .as_ref()
                .and_then(|n| sections.iter().find(|o| &o.id == n));
            p.tip(
                t!(
                    "SkeletalEditor.Montage.NameThenName2",
                    name = s.name,
                    name2 = next.map_or_else(
                        || t!("SkeletalEditor.Montage.TheEnd").to_string(),
                        |n| n.name.clone()
                    )
                )
                .to_string(),
            );
            let k = if on {
                0.55
            } else if live {
                0.38
            } else if hot {
                0.3
            } else {
                0.2
            };
            let line = if on { p.look.fg } else { alpha(color, 0.8) };
            p.card(
                a + 1.0,
                y + 4.0,
                (b - a - 2.0).max(2.0),
                h - 8.0,
                4.0,
                mix(p.look.bg, color, k),
                line,
                1.0,
            );
            p.text_in(
                s.name.clone(),
                a + 9.0,
                y + h * 0.5,
                p.look.fg,
                b - a - 16.0,
            );
            if start > 0.0 {
                let edge = HitKey::new("section-edge", i as u32, 0);
                if p.hit(
                    edge,
                    a - 4.0,
                    y + 3.0,
                    8.0,
                    h - 6.0,
                    CursorStyle::ResizeLeftRight,
                ) {
                    p.round(a - 1.0, y + 7.0, 3.0, h - 14.0, 1.5, p.look.fg);
                }
            }
        }
    }

    fn paint_track(&self, p: &mut Painter, l: &Lanes, i: usize, y: f32, h: f32) {
        let track = &self.model.asset().tracks[i];
        for (n, seg) in track.segments.iter().enumerate() {
            let (start, end) = self.model.segment_span(seg);
            let clip = seg
                .sequence
                .as_ref()
                .and_then(|s| self.clips.get(s.as_str()));
            let (a, b) = (l.x(start), l.x(end).max(l.x(start) + 26.0));
            if b < l.gutter || a > p.w {
                continue;
            }
            let w = b - a;
            let on = matches!(&self.model.selection, AnimSelection::MontageSegment { id, .. } if *id == seg.id);
            let (track, place) = (i as u32, n as u32);
            let hot = p.hit(
                HitKey::new("segment", track, place),
                a,
                y + 4.0,
                w,
                h - 8.0,
                CursorStyle::OpenHand,
            );
            let name = match (clip, &seg.sequence) {
                (Some(c), _) => c.name.clone(),
                (None, Some(_)) => t!("SkeletalEditor.Montage.MissingClip").to_string(),
                (None, None) => t!("SkeletalEditor.Montage.NoClip").to_string(),
            };
            p.tip(format!(
                "{name}, {:.2} s at {:.2}\u{d7}",
                end - start,
                seg.play_rate
            ));
            let (edge, fill) = match clip {
                Some(_) => (
                    hex(0x7c6bc4),
                    hex(if on {
                        0x3b2f6b
                    } else if hot {
                        0x2f2757
                    } else {
                        0x241f42
                    }),
                ),
                None => (p.look.red, mix(p.look.bg, p.look.red, 0.2)),
            };
            let line = if on { p.look.fg } else { edge };
            p.card(a, y + 4.0, w, h - 8.0, 5.0, fill, line, 1.0);
            let from = (a.max(l.gutter) - a).max(2.0);
            let to = (b.min(p.w) - a).min(w - 2.0);
            if let Some(clip) = clip {
                let tail = seg.clip_end.unwrap_or(clip.length).min(clip.length);
                let span = (tail - seg.clip_start).max(1e-3);
                let last = clip.motion.len().saturating_sub(1) as f32;
                let mut x = from;
                while x < to {
                    let into = x / l.pps * seg.play_rate;
                    let u = (seg.clip_start + into % span) / clip.length.max(1e-3);
                    let e = clip
                        .motion
                        .get((u * last).round() as usize)
                        .copied()
                        .unwrap_or(0.0);
                    let tall = (e * 20.0).max(1.0);
                    p.fill(
                        a + x,
                        y + h - 5.0 - tall,
                        2.0,
                        tall,
                        alpha(hex(0xa78bfa), 0.34),
                    );
                    x += 3.0;
                }
                for turn in 1..seg.loop_count.min(64) {
                    let x = a + turn as f32 * span / seg.play_rate * l.pps;
                    p.fill(x.round(), y + 5.0, 1.0, h - 10.0, alpha(p.look.fg, 0.35));
                }
            }
            p.text_in(name.to_string(), a + 9.0, y + 16.0, hex(0xede9fe), w - 62.0);
            if w > 96.0 {
                let rate = format!("{:.2}\u{d7}", seg.play_rate);
                p.label(
                    rate,
                    (b - 9.0, y + 16.0),
                    11.0,
                    hex(0xa99fd6),
                    false,
                    Align::Right,
                    None,
                );
            }
            for (side, x) in [("trim-left", a), ("trim-right", b)] {
                let over = p.hit(
                    HitKey::new(side, track, place),
                    x - 5.0,
                    y + 4.0,
                    10.0,
                    h - 8.0,
                    CursorStyle::ResizeLeftRight,
                );
                p.tip(t!("SkeletalEditor.Montage.Trim").to_string());
                if on || over {
                    p.round(x - 2.0, y + h * 0.5 - 8.0, 4.0, 16.0, 2.0, p.look.fg);
                }
            }
        }
        if let Some((_, t, length)) = self.dropping.filter(|d| d.0 == i) {
            let (a, w) = (l.x(t), length * l.pps);
            let c = p.look.orange;
            p.card(a, y + 4.0, w, h - 8.0, 5.0, alpha(c, 0.18), c, 1.5);
        }
    }

    /// Where the montage fades in and out, over the rows.
    fn paint_blends(&self, p: &mut Painter) {
        let a = self.model.asset();
        let l = &self.lanes;
        let length = self.model.length();
        if length <= 0.0 {
            return;
        }
        let leave = length - a.blend_out_time.unwrap_or(0.0).max(0.0);
        let (top, h, look) = (RULER, p.h, p.look);
        let (shade, line) = (alpha(look.bg, 0.6), alpha(look.fg, 0.6));
        let inside = (l.x(0.0), l.x(a.blend_in.duration));
        let outside = (l.x(leave), l.x(leave + a.blend_out.duration));
        p.clipped(l.gutter, top, p.w - l.gutter, h - top, |p| {
            p.triangle((inside.0, top), (inside.1, top), (inside.0, h), shade);
            p.line((inside.1, top), (inside.0, h), line, 1.0);
            p.triangle((outside.0, top), (outside.1, top), (outside.1, h), shade);
            p.line((outside.0, top), (outside.1, h), line, 1.0);
            let handles = [
                (
                    0,
                    inside.1,
                    t!(
                        "SkeletalEditor.Montage.BlendInDurationS",
                        duration = format!("{:.2}", a.blend_in.duration)
                    )
                    .to_string(),
                ),
                (
                    2,
                    outside.1,
                    t!(
                        "SkeletalEditor.Montage.BlendOutEndsDurationSLong",
                        duration = format!("{:.2}", a.blend_out.duration)
                    )
                    .to_string(),
                ),
                (
                    1,
                    outside.0,
                    t!("SkeletalEditor.Montage.BlendOutStarts").to_string(),
                ),
            ];
            for (n, x, tip) in handles {
                let hot = p.hit(
                    HitKey::new("blend", n, 0),
                    x - 6.0,
                    top,
                    12.0,
                    10.0,
                    CursorStyle::ResizeLeftRight,
                );
                p.tip(tip);
                let c = if hot { look.orange } else { look.fg };
                p.triangle((x - 5.0, top), (x + 5.0, top), (x, top + 8.0), c);
            }
        });
    }

    /// Sections that do not simply play on into the next.
    fn paint_jumps(&self, p: &mut Painter) {
        let spans = self.model.section_spans();
        let sections = &self.model.asset().sections;
        let l = &self.lanes;
        p.clipped(l.gutter, 0.0, p.w - l.gutter, RULER + 4.0, |p| {
            for (place, (i, _, end)) in spans.iter().enumerate() {
                let Some(next) = &sections[*i].next else {
                    continue;
                };
                let to = spans.iter().position(|s| &sections[s.0].id == next);
                let Some(to) = to.filter(|to| *to != place + 1) else {
                    continue;
                };
                let (a, b) = (l.x(*end) - 3.0, l.x(spans[to].1) + 3.0);
                let y = RULER;
                let c = section_color(place);
                let points: Vec<Pt> = (0..=18)
                    .map(|k| {
                        let u = k as f32 / 18.0;
                        let v = 1.0 - u;
                        let x =
                            a * (v * v * v + 3.0 * v * v * u) + b * (3.0 * v * u * u + u * u * u);
                        (x, y - 22.0 * 3.0 * u * v)
                    })
                    .collect();
                p.path(&points, c, 2.0);
                p.triangle((b - 4.0, y - 5.0), (b + 4.0, y - 5.0), (b, y + 2.0), c);
            }
        });
    }

    /// Times a dragged thing snaps to: every edge but its own.
    fn edges(&self, skip: &str) -> Vec<f32> {
        let a = self.model.asset();
        let segments = a.segments().filter(|s| s.id != skip);
        let sections = a.sections.iter().filter(|s| s.id != skip);
        let mut out = vec![0.0, self.shell.clock.t];
        out.extend(segments.flat_map(|s| {
            let (from, to) = self.model.segment_span(s);
            [from, to]
        }));
        out.extend(sections.map(|s| s.start));
        out
    }

    fn track_at(&self, y: f32) -> Option<usize> {
        let row = self.places.iter().find(|r| y >= r.1 && y < r.1 + r.2)?;
        let track = row.0.checked_sub(TRACK)? as usize;
        (track < self.model.asset().tracks.len()).then_some(track)
    }

    fn on_time(
        &mut self,
        key: HitKey,
        ev: Ev,
        e: Pointer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(ev, Ev::Wheel(..) | Ev::Pan) {
            self.lanes.event(key, ev, e);
            return;
        }
        cx.notify();
        if events::event(self, key, ev, e, window, cx) {
        } else if matches!(key.kind, "segment" | "trim-left" | "trim-right") {
            self.on_segment(key, ev, e, window, cx);
        } else if matches!(key.kind, "section" | "section-edge") {
            self.on_section(key, ev, e, window, cx);
        } else if key.kind == "blend" {
            self.on_blend(key.a, ev, e, window, cx);
        } else if let Some(ev) = self.lanes.event(key, ev, e) {
            if !events::lane_event(self, ev, window, cx) {
                self.on_lane(ev, window, cx);
            }
        }
        if matches!(ev, Ev::Drop | Ev::Click | Ev::Double) {
            self.held = Held::None;
            self.model.end_gesture();
        }
        self.follow_tint();
    }

    fn on_lane(&mut self, ev: LaneEv, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            LaneEv::Seek(t) => self.seek(t),
            LaneEv::Add(SECTIONS) => self.cut_section(window, cx),
            LaneEv::Pick(id) if id >= TRACK => {
                let track = self.model.asset().tracks.get((id - TRACK) as usize);
                if let Some(track) = track.map(|t| t.id.clone()) {
                    self.model.select_slot(&track);
                }
            }
            LaneEv::Empty(_) => self.model.selection = AnimSelection::None,
            _ => {}
        }
    }

    fn cut_section(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let t = self.shell.clock.t;
        edit(self, window, cx, |m| m.cut_section(t).map(|_| ()));
    }

    fn split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let t = self.shell.clock.t;
        edit(self, window, cx, |m| m.split_at(t).map(|_| ()));
    }

    fn on_segment(
        &mut self,
        key: HitKey,
        ev: Ev,
        e: Pointer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(ev, Ev::Down) {
            let track = self.model.asset().tracks.get(key.a as usize);
            let found = track.and_then(|t| Some((t.id.clone(), t.segments.get(key.b as usize)?)));
            let Some((track, seg)) = found else {
                return;
            };
            let (start, end) = self.model.segment_span(seg);
            let id = seg.id.clone();
            self.held = match key.kind {
                "segment" => Held::Segment {
                    id: id.clone(),
                    start,
                },
                side => Held::Trim {
                    id: id.clone(),
                    left: side == "trim-left",
                },
            };
            self.grab = if key.kind == "trim-right" { end } else { start };
            self.model.select_segment(&track, &id);
        }
        if matches!(ev, Ev::Double) {
            self.open_clip(window, cx);
        }
        if !matches!(ev, Ev::Drag) {
            return;
        }
        let moved = (e.at.0 - e.start.0) / self.lanes.pps;
        match self.held.clone() {
            Held::Segment { id, start } => {
                let near = self.edges(&id);
                let seg = self.model.asset().segments().find(|s| s.id == id);
                let Some((a, b)) = seg.map(|s| self.model.segment_span(s)) else {
                    return;
                };
                let length = b - a;
                let to = start + moved;
                // Either end may meet an edge; the start wins.
                let by_start = self.lanes.snapped(to, &near);
                let by_end = self.lanes.snapped(to + length, &near);
                let meets = |t: f32| near.iter().any(|n| (n - t).abs() < 1e-4);
                let to = if meets(by_end) && !meets(by_start) {
                    by_end - length
                } else {
                    by_start
                };
                let track = self.track_at(e.at.1);
                let track = track.map(|i| self.model.asset().tracks[i].id.clone());
                edit(self, window, cx, |m| {
                    m.move_segment(&id, to.max(0.0), track.as_deref(), false);
                    Ok(())
                });
            }
            Held::Trim { id, left } => {
                let near = self.edges(&id);
                let to = self.lanes.snapped(self.grab + moved, &near);
                edit(self, window, cx, |m| m.trim_edge(&id, left, to));
            }
            _ => {}
        }
    }

    fn on_section(
        &mut self,
        key: HitKey,
        ev: Ev,
        e: Pointer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(ev, Ev::Down) {
            let spans = self.model.section_spans();
            let Some(place) = spans.iter().position(|s| s.0 == key.a as usize) else {
                return;
            };
            let (i, start, end) = spans[place];
            let id = self.model.asset().sections[i].id.clone();
            self.model.select_section(&id);
            self.held = Held::Section {
                id,
                start,
                low: place.checked_sub(1).map_or(0.0, |p| spans[p].1) + 0.03,
                high: end - 0.03,
            };
        }
        if let (
            Held::Section {
                id,
                start,
                low,
                high,
            },
            "section-edge",
            Ev::Drag,
        ) = (self.held.clone(), key.kind, ev)
        {
            let to = start + (e.at.0 - e.start.0) / self.lanes.pps;
            let to = self
                .lanes
                .snapped(to, &self.edges(&id))
                .clamp(low, high.max(low));
            edit(self, window, cx, |m| {
                m.move_section(&id, to);
                Ok(())
            });
        }
    }

    fn on_blend(
        &mut self,
        handle: u32,
        ev: Ev,
        e: Pointer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(ev, Ev::Down) {
            self.select(AnimSelection::None);
        }
        if !matches!(ev, Ev::Drag) {
            return;
        }
        let t = self.lanes.t(e.at.0);
        let length = self.model.length();
        let a = self.model.asset();
        let lead = a.blend_out_time.unwrap_or(0.0).max(0.0);
        let (curve_in, curve_out) = (a.blend_in.curve, a.blend_out.curve);
        edit(self, window, cx, |m| match handle {
            0 => m.set_blend(true, t.clamp(0.0, length), curve_in),
            1 => m.set_blend_out_time(Some((length - t).clamp(0.0, length))),
            _ => m.set_blend(false, (t - (length - lead)).clamp(0.0, length), curve_out),
        });
    }

    fn time_menu(
        &mut self,
        key: HitKey,
        _: Pointer,
        menu: PopupMenu,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> PopupMenu {
        let me = cx.entity().downgrade();
        let menu = match key.kind {
            "segment" | "trim-left" | "trim-right" => {
                let track = self.model.asset().tracks.get(key.a as usize);
                let ids = track
                    .and_then(|t| Some((t.id.clone(), t.segments.get(key.b as usize)?.id.clone())));
                if let Some((track, id)) = ids {
                    self.model.select_segment(&track, &id);
                }
                menu.item(entry(
                    &me,
                    t!("SkeletalEditor.Montage.OpenTheSequence").to_string(),
                    |e, w, cx| e.open_clip(w, cx),
                ))
                .item(entry(
                    &me,
                    t!("SkeletalEditor.Montage.SplitAtThePlayhead").to_string(),
                    |e, w, cx| e.split(w, cx),
                ))
            }
            "section" | "section-edge" => {
                let id = self
                    .model
                    .asset()
                    .sections
                    .get(key.a as usize)
                    .map(|s| s.id.clone());
                if let Some(id) = id {
                    self.model.select_section(&id);
                }
                menu
            }
            _ => {
                return menu
                    .item(entry(
                        &me,
                        t!("SkeletalEditor.Montage.SectionAtThePlayhead").to_string(),
                        |e, w, cx| e.cut_section(w, cx),
                    ))
                    .item(entry(
                        &me,
                        t!("SkeletalEditor.Montage.AddSlotTrack").to_string(),
                        |e, w, cx| e.add_track(w, cx),
                    ))
            }
        };
        cx.notify();
        menu.item(entry(
            &me,
            t!("SkeletalEditor.Montage.Delete").to_string(),
            |e, w, cx| e.delete(w, cx),
        ))
    }

    fn on_drop(
        &mut self,
        asset: &AssetDrag,
        at: Pt,
        done: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dropping = None;
        if asset.kind != AnimationSequenceAssetKind::KIND || at.0 < self.lanes.gutter {
            return;
        }
        let near = self.edges("");
        let t = self.lanes.snapped(self.lanes.t(at.0), &near).max(0.0);
        let none = self.model.asset().tracks.is_empty();
        let Some(track) = self.track_at(at.1).or(none.then_some(0)) else {
            return;
        };
        if !done {
            self.dropping = Some((track, t, asset.duration));
            return;
        }
        let Some(clip) = AssetRef::<AnimationSequenceAssetKind>::parse(&asset.id) else {
            return;
        };
        self.know(&asset.id);
        edit(self, window, cx, |m| {
            if none {
                m.add_track(DEFAULT_SLOT, DEFAULT_SLOT_GROUP)?;
            }
            let track = m.asset().tracks[track].id.clone();
            m.add_segment_at(&track, Some(clip), t).map(|_| ())
        });
    }

    fn add_track(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let group = self.model.asset().group.clone();
        edit(self, window, cx, |m| {
            let taken = |n: &str| m.asset().tracks.iter().any(|t| t.slot == n);
            let name = (1..)
                .map(|i| match i {
                    1 => DEFAULT_SLOT.to_string(),
                    i => format!("Slot{i}"),
                })
                .find(|n| !taken(n))
                .unwrap_or_default();
            let id = m.add_track(&name, &group)?;
            m.select_slot(&id);
            Ok(())
        });
    }

    fn open_clip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let AnimSelection::MontageSegment { id, .. } = &self.model.selection else {
            return;
        };
        let seg = self.model.asset().segments().find(|s| s.id == *id);
        let path = seg.and_then(|s| {
            let index = ProjectRefIndex::new(&self.shell.root);
            index.locate_path(
                AnimationSequenceAssetKind::KIND,
                s.sequence.as_ref()?.as_str(),
            )
        });
        if let Some(path) = path {
            open_asset(path, window, cx);
        }
    }

    // ---- panels ---------------------------------------------------------

    /// "Then play": the section that follows.
    fn then(&self, ui: &Ui<Self>, key: String, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let sections = &self.model.asset().sections;
        let section = &sections[i];
        let next = section.next.clone();
        let who = section.id.clone();
        let label = next
            .as_ref()
            .and_then(|n| sections.iter().find(|s| &s.id == n))
            .map_or(t!("SkeletalEditor.Montage.End").to_string(), |s| {
                s.name.clone()
            });
        ui.choice(
            &key,
            label,
            move |e, _| {
                let sections = &e.model.asset().sections;
                let spans = e.model.section_spans();
                let options = spans.iter().enumerate().map(|(place, s)| {
                    let s = &sections[s.0];
                    let name = if s.id == who {
                        format!("{} (loop)", s.name)
                    } else {
                        s.name.clone()
                    };
                    (Some(s.id.clone()), name, section_color(place))
                });
                options
                    .chain([(
                        None,
                        t!("SkeletalEditor.Montage.End").to_string(),
                        hex(0x737373),
                    )])
                    .map(|(id, name, color)| {
                        let (who, on) = (who.clone(), id == next);
                        Item::new(name, move |e: &mut Self, w, cx| {
                            edit(e, w, cx, |m| m.link_section(&who, id.as_deref()));
                        })
                        .color(color)
                        .checked(on)
                    })
                    .collect()
            },
            cx,
        )
    }

    fn section_properties(
        &self,
        i: usize,
        ui: &Ui<Self>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let section = &self.model.asset().sections[i];
        let (a, b) = (section.id.clone(), section.id.clone());
        let name = ui.text(
            "section-name",
            &section.name,
            &t!("SkeletalEditor.Montage.Name"),
            move |e, v, w, cx| {
                edit(e, w, cx, |m| m.rename_section(&a, &v));
            },
            cx,
        );
        let seconds = Num::range(0.0, self.model.length()).step(0.005).unit("s");
        let start = ui.number(
            "section-start",
            section.start,
            seconds,
            move |e, v, w, cx| {
                edit(e, w, cx, |m| {
                    m.move_section(&b, v);
                    Ok(())
                });
            },
            cx,
        );
        let then = self.then(ui, "section-then".into(), i, cx);
        let order = self.model.play_order(&section.id);
        let walked = self.model.asset().section_walk(&section.id);
        let last = walked.last().copied().unwrap_or_default();
        let last = self.model.asset().sections.iter().find(|s| s.id == last);
        let back = last.and_then(|l| l.next.as_ref()).and_then(|n| {
            let s = self.model.asset().sections.iter().find(|s| &s.id == n)?;
            Some(t!("SkeletalEditor.Montage.BackToName", name = s.name).to_string())
        });
        let arrow = "  \u{2192}  ";
        let order = format!(
            "{}{arrow}{}",
            order.join(arrow),
            back.unwrap_or("end".into())
        );
        vec![
            ui.heading(
                IconName::Bookmark,
                section.name.clone(),
                t!("SkeletalEditor.Montage.Section").to_string(),
                vec![ui.trash(cx)],
                cx,
            ),
            ui.section(
                t!("SkeletalEditor.Montage.Section").to_string(),
                None,
                vec![
                    ui.row(&t!("SkeletalEditor.Montage.Name"), vec![name], cx),
                    ui.row(&t!("SkeletalEditor.Montage.StartsAt"), vec![start], cx),
                    ui.row(&t!("SkeletalEditor.Montage.ThenPlay"), vec![then], cx),
                ],
                cx,
            ),
            ui.section(
                t!("SkeletalEditor.Montage.PlaysAs").to_string(),
                None,
                vec![ui.note(order, cx)],
                cx,
            ),
        ]
    }

    fn segment_properties(
        &self,
        id: &str,
        ui: &Ui<Self>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let a = self.model.asset();
        let found = a
            .tracks
            .iter()
            .find_map(|t| Some((t, t.segments.iter().find(|s| s.id == id)?)));
        let Some((track, seg)) = found else {
            return Vec::new();
        };
        let clip = seg
            .sequence
            .as_ref()
            .and_then(|s| self.clips.get(s.as_str()));
        let length = clip.map_or(60.0, |c| c.length);
        let who = || id.to_string();
        let current = seg.sequence.as_ref().map(|s| s.as_str().to_string());
        let kind = AnimationSequenceAssetKind::KIND;
        let skeleton = Studio::skeleton(self);
        let status = self
            .shell
            .status_of(kind, current.as_deref(), skeleton.as_deref());
        let me = who();
        let sequence = ui.reference(
            "segment-clip",
            kind,
            skeleton,
            current,
            &status,
            move |e, clip, w, cx| {
                edit(e, w, cx, |m| {
                    m.set_segment_sequence(&me, clip.as_deref().and_then(AssetRef::parse));
                    Ok(())
                });
            },
            cx,
        );
        let me = who();
        let start = ui.number(
            "segment-start",
            seg.start,
            Num::range(0.0, 3600.0).step(0.005).unit("s"),
            move |e, v, w, cx| {
                edit(e, w, cx, |m| {
                    m.move_segment(&me, v, None, false);
                    Ok(())
                });
            },
            cx,
        );
        let end = seg.clip_end.unwrap_or(length).min(length);
        let from = seg.clip_start;
        let part = Num::range(0.0, length).step(0.005).unit("s");
        let me = who();
        let use_from = ui.number(
            "segment-from",
            from,
            part,
            move |e, v, w, cx| {
                edit(e, w, cx, |m| {
                    m.trim_segment(&me, v.min(end - 0.05).max(0.0), Some(end))
                });
            },
            cx,
        );
        let me = who();
        let use_to = ui.number(
            "segment-to",
            end,
            part,
            move |e, v, w, cx| {
                edit(e, w, cx, |m| {
                    m.trim_segment(&me, from, Some(v.max(from + 0.05)))
                });
            },
            cx,
        );
        let me = who();
        let speed = ui.slider(
            "segment-rate",
            seg.play_rate,
            Num::range(0.25, 3.0).step(0.01).unit("\u{d7}"),
            move |e, v, w, cx| {
                edit(e, w, cx, |m| m.set_segment_rate(&me, v));
            },
            cx,
        );
        let me = who();
        let times = ui.number(
            "segment-loops",
            seg.loop_count as f32,
            Num::range(1.0, 100.0).step(0.05),
            move |e, v, w, cx| {
                edit(e, w, cx, |m| m.set_segment_loops(&me, v.round() as u32));
            },
            cx,
        );
        let mut rows = vec![
            ui.row(&t!("SkeletalEditor.Montage.Sequence"), vec![sequence], cx),
            ui.row(&t!("SkeletalEditor.Montage.Start"), vec![start], cx),
            ui.row(
                &t!("SkeletalEditor.Montage.UseFromTo"),
                vec![use_from, use_to],
                cx,
            ),
            ui.row(&t!("SkeletalEditor.Montage.Speed"), vec![speed], cx),
            ui.row(&t!("SkeletalEditor.Montage.PlayTimes"), vec![times], cx),
        ];
        if seg.loop_count > 1 {
            let me = who();
            let restart = ui.switch(
                "segment-restart",
                seg.restart_states_on_loop,
                move |e, v, w, cx| {
                    edit(e, w, cx, |m| m.set_segment_restart_states(&me, v));
                },
            );
            rows.push(ui.row(
                &t!("SkeletalEditor.Montage.RepeatStates"),
                vec![restart],
                cx,
            ));
        }
        let open = Button::new("segment-open")
            .icon(IconName::OpenInWindow)
            .ghost()
            .xsmall()
            .tooltip(t!("SkeletalEditor.Montage.OpenTheSequence").to_string())
            .on_click(cx.listener(|e, _, w, cx| e.open_clip(w, cx)))
            .into_any_element();
        let name = clip.map_or(t!("SkeletalEditor.Montage.Clip").to_string(), |c| {
            c.name.clone()
        });
        vec![
            ui.heading(
                IconName::Movie,
                name,
                t!("SkeletalEditor.Montage.ClipOnSlot", slot = track.slot).to_string(),
                vec![open, ui.trash(cx)],
                cx,
            ),
            ui.section(
                t!("SkeletalEditor.Montage.Clip").to_string(),
                None,
                rows,
                cx,
            ),
        ]
    }

    fn slot_properties(&self, id: &str, ui: &Ui<Self>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(track) = self.model.asset().tracks.iter().find(|t| t.id == id) else {
            return Vec::new();
        };
        let (me, group) = (id.to_string(), track.group.clone());
        let name = ui.text(
            "slot-name",
            &track.slot,
            &t!("SkeletalEditor.Montage.Slot"),
            move |e, v, w, cx| {
                edit(e, w, cx, |m| m.rename_track(&me, &v, &group));
            },
            cx,
        );
        let (me, slot) = (id.to_string(), track.slot.clone());
        let group = ui.text(
            "slot-group",
            &track.group,
            &t!("SkeletalEditor.Montage.Group"),
            move |e, v, w, cx| {
                edit(e, w, cx, |m| m.rename_track(&me, &slot, &v));
            },
            cx,
        );
        let (me, now) = (id.to_string(), track.mask.clone());
        let affects = ui.choice(
            "slot-mask",
            self.mask_name(track.mask.as_ref()),
            move |e, _| {
                let masks = e.rig.rig.iter().flat_map(|r| &r.runtime.mask_library);
                let named = masks.map(|m| Some(m.name.clone()));
                [None]
                    .into_iter()
                    .chain(named)
                    .map(|name| {
                        let on = name.as_ref() == now.as_ref().and_then(|m| m.profile.as_ref())
                            && (name.is_some() || now.is_none());
                        let me = me.clone();
                        let label = name
                            .clone()
                            .unwrap_or_else(|| t!("SkeletalEditor.Montage.WholeBody").to_string());
                        Item::new(label, move |e: &mut Self, w, cx| {
                            let library =
                                e.rig.rig.as_ref().map(|r| r.runtime.mask_library.clone());
                            let library = library.unwrap_or_default();
                            edit(e, w, cx, |m| {
                                m.set_track_mask(&me, name.as_deref(), &library)
                            });
                        })
                        .checked(on)
                    })
                    .collect()
            },
            cx,
        );
        vec![
            ui.heading(
                IconName::MultiWindow,
                track.slot.clone(),
                t!("SkeletalEditor.Montage.SlotTrack").to_string(),
                vec![ui.trash(cx)],
                cx,
            ),
            ui.section(
                t!("SkeletalEditor.Montage.Slot").to_string(),
                None,
                vec![
                    ui.row(&t!("SkeletalEditor.Montage.Name"), vec![name], cx),
                    ui.row(&t!("SkeletalEditor.Montage.Group"), vec![group], cx),
                    ui.row(&t!("SkeletalEditor.Montage.Affects"), vec![affects], cx),
                ],
                cx,
            ),
            ui.note(
                t!("SkeletalEditor.Montage.ASlotNodeWithThisName").to_string(),
                cx,
            ),
        ]
    }

    fn montage_properties(&self, ui: &Ui<Self>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let a = self.model.asset();
        let name = ui.text(
            "montage-name",
            &a.name,
            &t!("SkeletalEditor.Montage.Name"),
            |e, v, w, cx| {
                edit(e, w, cx, |m| {
                    m.rename(&v);
                    Ok(())
                });
            },
            cx,
        );
        let skeleton = Studio::skeleton(self);
        let status = self
            .shell
            .status_of(SkeletonAssetKind::KIND, skeleton.as_deref(), None);
        let skeleton = ui.reference(
            "montage-skeleton",
            SkeletonAssetKind::KIND,
            None,
            skeleton,
            &status,
            |e, id, w, cx| {
                edit(e, w, cx, |m| {
                    m.doc.apply(&t!("SkeletalEditor.Montage.SetSkeleton"), |a| {
                        a.skeleton = id.as_deref().and_then(AssetRef::parse);
                    });
                    Ok(())
                });
            },
            cx,
        );
        let second = Num::range(0.0, 1.0).step(0.005).unit("s");
        let (blend_in, blend_out) = (a.blend_in, a.blend_out);
        let fade_in = ui.slider(
            "blend-in",
            blend_in.duration,
            second,
            move |e, v, w, cx| {
                edit(e, w, cx, |m| m.set_blend(true, v, blend_in.curve));
            },
            cx,
        );
        let fade_out = ui.slider(
            "blend-out",
            blend_out.duration,
            second,
            move |e, v, w, cx| {
                edit(e, w, cx, |m| m.set_blend(false, v, blend_out.curve));
            },
            cx,
        );
        let lead = ui.slider(
            "blend-lead",
            a.blend_out_time.unwrap_or(0.0).max(0.0),
            second,
            |e, v, w, cx| {
                edit(e, w, cx, |m| m.set_blend_out_time((v > 0.0).then_some(v)));
            },
            cx,
        );
        const CURVES: [(&str, BlendCurve); 4] = [
            ("SkeletalEditor.Montage.Smooth", BlendCurve::EaseInOut),
            ("SkeletalEditor.Montage.Linear", BlendCurve::Linear),
            ("SkeletalEditor.Montage.SlowStart", BlendCurve::EaseIn),
            ("SkeletalEditor.Montage.SlowEnd", BlendCurve::EaseOut),
        ];
        let curve = |key: &str, first: bool, cx: &mut Context<Self>| {
            let now = if first { blend_in } else { blend_out };
            pick(
                ui,
                key,
                &CURVES,
                now.curve,
                move |m, c| m.set_blend(first, now.duration, c),
                cx,
            )
        };
        let (curve_in, curve_out) = (curve("curve-in", true, cx), curve("curve-out", false, cx));
        let group = ui.text(
            "montage-group",
            &a.group,
            &t!("SkeletalEditor.Montage.Group"),
            |e, v, w, cx| {
                edit(e, w, cx, |m| m.set_group(&v));
            },
            cx,
        );
        let busy = pick(
            ui,
            "montage-busy",
            &[
                (
                    "SkeletalEditor.Montage.ReplaceWhatIsPlaying",
                    InterruptPolicy::ReplaceGroup,
                ),
                (
                    "SkeletalEditor.Montage.DoNotPlay",
                    InterruptPolicy::RejectIfBusy,
                ),
                (
                    "SkeletalEditor.Montage.PlayIfHigherPriority",
                    InterruptPolicy::StartIfHigherPriority,
                ),
                (
                    "SkeletalEditor.Montage.PlayAlongside",
                    InterruptPolicy::Overlap,
                ),
            ],
            a.interrupt,
            |m, v| {
                m.set_interrupt(v);
                Ok(())
            },
            cx,
        );
        let priority = ui.number(
            "montage-priority",
            a.priority as f32,
            Num::range(-1000.0, 1000.0).step(0.1),
            |e, v, w, cx| {
                edit(e, w, cx, |m| {
                    m.set_priority(v.round() as i32);
                    Ok(())
                });
            },
            cx,
        );
        let root = pick(
            ui,
            "montage-root",
            &[
                (
                    "SkeletalEditor.Montage.FromThisMontage",
                    MontageRootMotion::Montage,
                ),
                (
                    "SkeletalEditor.Montage.FromTheGraph",
                    MontageRootMotion::Graph,
                ),
                ("SkeletalEditor.Montage.None", MontageRootMotion::Ignore),
            ],
            a.root_motion,
            |m, v| {
                m.set_root_motion(v);
                Ok(())
            },
            cx,
        );
        vec![
            ui.heading(
                IconName::MultiWindow,
                a.name.clone(),
                t!("SkeletalEditor.Montage.Montage").to_string(),
                Vec::new(),
                cx,
            ),
            ui.section(
                t!("SkeletalEditor.Montage.Montage").to_string(),
                None,
                vec![
                    ui.row(&t!("SkeletalEditor.Montage.Name"), vec![name], cx),
                    ui.row(&t!("SkeletalEditor.Montage.Skeleton"), vec![skeleton], cx),
                ],
                cx,
            ),
            ui.section(
                t!("SkeletalEditor.Montage.Blending").to_string(),
                None,
                vec![
                    ui.row(&t!("SkeletalEditor.Montage.BlendIn"), vec![fade_in], cx),
                    ui.row("", vec![curve_in], cx),
                    ui.row(&t!("SkeletalEditor.Montage.BlendOut"), vec![fade_out], cx),
                    ui.row("", vec![curve_out], cx),
                    ui.row(&t!("SkeletalEditor.Montage.BeforeTheEnd"), vec![lead], cx),
                ],
                cx,
            ),
            ui.section(
                t!("SkeletalEditor.Montage.WhenPlayed").to_string(),
                None,
                vec![
                    ui.row(&t!("SkeletalEditor.Montage.Group"), vec![group], cx),
                    ui.row(&t!("SkeletalEditor.Montage.IfBusy"), vec![busy], cx),
                    ui.row(&t!("SkeletalEditor.Montage.Priority"), vec![priority], cx),
                    ui.row(&t!("SkeletalEditor.Montage.RootMotion"), vec![root], cx),
                ],
                cx,
            ),
            used_by(self, ui, cx),
        ]
    }
}

/// A choice between the values of a small enum.
fn pick<T: std::marker::Copy + PartialEq + 'static>(
    ui: &Ui<MontageEditor>,
    key: &str,
    options: &[(&'static str, T)],
    now: T,
    set: impl Fn(&mut MontageModel, T) -> Result<(), String> + Clone + 'static,
    cx: &mut Context<MontageEditor>,
) -> AnyElement {
    let label = options
        .iter()
        .find(|o| o.1 == now)
        .map_or_else(String::new, |o| t!(o.0).to_string());
    let options = options.to_vec();
    ui.choice(
        key,
        label,
        move |_, _| {
            options
                .iter()
                .map(|&(label, value)| {
                    let set = set.clone();
                    Item::new(
                        t!(label).to_string(),
                        move |e: &mut MontageEditor, w, cx| {
                            edit(e, w, cx, |m| set(m, value));
                        },
                    )
                    .checked(value == now)
                })
                .collect()
        },
        cx,
    )
}

/// How far the joints travel from one moment to the next, over the clip.
fn motion(rig: &Rig, asset: &AnimSeqAsset) -> Vec<f32> {
    const STEPS: usize = 64;
    let places = |i: usize| {
        let t = asset.clip.duration * i as f32 / STEPS as f32;
        evaluate_world_transforms(&rig.skeleton, &asset.clip, t)
    };
    let mut before = places(0);
    let mut out: Vec<f32> = (1..=STEPS)
        .map(|i| {
            let now = places(i);
            let moved = now
                .iter()
                .filter_map(|(id, m)| {
                    let (a, b) = (
                        m.transform_point(Vec3::ZERO),
                        before.get(id)?.transform_point(Vec3::ZERO),
                    );
                    Some(((a.x - b.x).powi(2) + (a.y - b.y).powi(2) + (a.z - b.z).powi(2)).sqrt())
                })
                .sum();
            before = now;
            moved
        })
        .collect();
    let most = out.iter().copied().fold(1e-4, f32::max);
    out.iter_mut().for_each(|v| *v /= most);
    out
}

impl Events for MontageEditor {
    fn notifies(&self) -> &[AnimationNotify] {
        &self.model.asset().notifies
    }
    fn states(&self) -> &[AnimationNotifyState] {
        &self.model.asset().notify_states
    }
    fn schemas(&self) -> &[NotifyPayloadSchema] {
        &self.model.asset().notify_schemas
    }
    fn event_selection(&self) -> &AnimSelection {
        &self.model.selection
    }
    fn select_event(&mut self, id: &str) {
        self.model.select_notify(id);
    }
    fn lanes_ref(&self) -> &Lanes {
        &self.lanes
    }
    fn grab(&mut self) -> &mut f32 {
        &mut self.grab
    }
    fn change_events<R>(
        model: &mut MontageModel,
        label: &str,
        gesture: Option<&str>,
        edit: impl FnOnce(&mut NotifyView<'_>, f32) -> (bool, R),
    ) -> R {
        model.notify_edit(label, gesture, edit)
    }
    fn snaps(&self) -> Vec<f32> {
        self.edges("")
    }
}

impl Studio for MontageEditor {
    type Model = MontageModel;
    const KIND: Kind = Kind {
        title: "SkeletalEditor.Montage.Montage",
        icon: IconName::MultiWindow,
        left: "SkeletalEditor.Montage.Sections",
        center: "SkeletalEditor.Montage.Viewport",
        bottom: Some(("SkeletalEditor.Montage.Timeline", 262.0)),
        assets: true,
    };

    fn model(&self) -> &MontageModel {
        &self.model
    }
    fn model_mut(&mut self) -> &mut MontageModel {
        &mut self.model
    }
    fn shell(&self) -> &Shell<Self> {
        &self.shell
    }
    fn shell_mut(&mut self) -> &mut Shell<Self> {
        &mut self.shell
    }

    fn left(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.follow_rig(cx);
        let ui = Ui::new(self, cx);
        let theme = cx.theme().clone();
        let cards: Vec<AnyElement> = self
            .model
            .section_spans()
            .into_iter()
            .enumerate()
            .map(|(place, (i, start, end))| {
                let section = &self.model.asset().sections[i];
                let on = matches!(&self.model.selection, AnimSelection::MontageSection { id } if *id == section.id);
                let id = section.id.clone();
                let then = self.then(&ui, format!("then-{id}"), i, cx);
                v_flex()
                    .id(("section", i))
                    .w_full()
                    .p_2()
                    .gap_1p5()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(if on { theme.ring } else { theme.border })
                    .bg(if on { theme.secondary } else { theme.background })
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.secondary))
                    .on_click(cx.listener(move |e, _, _, cx| {
                        e.select(AnimSelection::MontageSection { id: id.clone() });
                        e.seek(start);
                        cx.notify();
                    }))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(div().size(px(9.0)).rounded(px(3.0)).bg(to_hsla(section_color(place))))
                            .child(div().flex_1().min_w_0().truncate().text_sm().font_semibold().child(section.name.clone()))
                            .child(div().text_xs().text_color(theme.muted_foreground).child(format!("{:.2} s", end - start))),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(div().text_xs().text_color(theme.muted_foreground).child("then"))
                            .child(then),
                    )
                    .into_any_element()
            })
            .collect();
        v_flex()
            .id("montage-sections")
            .size_full()
            .overflow_y_scroll()
            .p_2()
            .gap_1p5()
            .children(cards)
            .child(
                Button::new("section-add")
                    .icon(IconName::Plus)
                    .label(t!("SkeletalEditor.Montage.SectionAtPlayhead").to_string())
                    .outline()
                    .small()
                    .on_click(cx.listener(|e, _, w, cx| e.cut_section(w, cx))),
            )
            .child(ui.note(
                t!("SkeletalEditor.Montage.GameplayCanJumpToASection").to_string(),
                cx,
            ))
            .into_any_element()
    }

    fn center(&mut self, _: &mut Window, _: &mut Context<Self>) -> AnyElement {
        self.stage.clone().into_any_element()
    }

    fn right(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let ui = Ui::new(self, cx);
        let rows = events::properties(self, &ui, cx).unwrap_or_else(|| {
            match self.model.selection.clone() {
                AnimSelection::MontageSection { id } => {
                    let place = self.model.asset().sections.iter().position(|s| s.id == id);
                    place.map_or(Vec::new(), |i| self.section_properties(i, &ui, cx))
                }
                AnimSelection::MontageSegment { id, .. } => self.segment_properties(&id, &ui, cx),
                AnimSelection::MontageSlot { track } => self.slot_properties(&track, &ui, cx),
                _ => Vec::new(),
            }
        });
        let rows = if rows.is_empty() {
            self.montage_properties(&ui, cx)
        } else {
            rows
        };
        v_flex()
            .id("montage-properties")
            .size_full()
            .overflow_y_scroll()
            .children(rows)
            .into_any_element()
    }

    fn bottom(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let tools = vec![
            tool(
                "split",
                IconName::Scissor,
                t!("SkeletalEditor.Montage.SplitTheClipsUnderThePlayhead").to_string(),
                cx,
                |e, w, cx| e.split(w, cx),
            )
            .label(t!("SkeletalEditor.Montage.Split").to_string())
            .into_any_element(),
            tool(
                "snap",
                IconName::Magnet,
                t!("SkeletalEditor.Montage.SnapToFramesAndEdges").to_string(),
                cx,
                |e, _, _| e.lanes.snap ^= true,
            )
            .selected(self.lanes.snap)
            .into_any_element(),
            div().flex_1().into_any_element(),
            tool(
                "track",
                IconName::Plus,
                t!("SkeletalEditor.Montage.AddASlotTrack").to_string(),
                cx,
                |e, w, cx| e.add_track(w, cx),
            )
            .label(t!("SkeletalEditor.Montage.Track").to_string())
            .into_any_element(),
            tool(
                "fit",
                IconName::ScaleFrameEnlarge,
                t!("SkeletalEditor.Montage.FitTheWholeMontage").to_string(),
                cx,
                |e, _, _| e.lanes.fit(),
            )
            .into_any_element(),
        ];
        v_flex()
            .size_full()
            .child(transport(self, tools, cx))
            .child(div().flex_1().min_h_0().child(self.time.clone()))
            .into_any_element()
    }

    fn span(&self) -> (f32, f32) {
        let total = self.preview.as_ref().map(|p| p.total());
        (total.unwrap_or_else(|| self.model.length()), FPS)
    }

    /// The runtime moves the playhead: it follows the links between sections.
    fn run(&mut self, dt: f32) -> f32 {
        let (length, _) = self.span();
        let clock = &mut self.shell.clock;
        let Some(preview) = self.preview.as_mut().filter(|_| clock.playing) else {
            return clock.advance(dt, length);
        };
        let step = dt * clock.rate;
        preview.pose_at(clock.t);
        match preview.play(step) {
            Some(t) => clock.t = t.min(length),
            None if clock.looping => clock.t = 0.0,
            None => {
                clock.t = length;
                clock.playing = false;
            }
        }
        step
    }

    fn tick(&mut self, _: f32, _: &mut Window, _: &mut Context<Self>) {
        self.pose();
    }

    fn menu(&self, menu: PopupMenu, me: WeakEntity<Self>) -> PopupMenu {
        menu.item(entry(
            &me,
            t!("SkeletalEditor.Montage.SplitAtThePlayhead").to_string(),
            |e, w, cx| e.split(w, cx),
        ))
        .item(entry(
            &me,
            t!("SkeletalEditor.Montage.Delete").to_string(),
            |e, w, cx| e.delete(w, cx),
        ))
        .separator()
        .item(entry(
            &me,
            t!("SkeletalEditor.Montage.AddSlotTrack").to_string(),
            |e, w, cx| e.add_track(w, cx),
        ))
        .item(entry(
            &me,
            t!("SkeletalEditor.Montage.SectionAtThePlayhead").to_string(),
            |e, w, cx| e.cut_section(w, cx),
        ))
        .item(entry(
            &me,
            t!("SkeletalEditor.Montage.AddNotifyAtThePlayhead").to_string(),
            |e, w, cx| events::add(e, false, e.shell.clock.t, w, cx),
        ))
        .item(entry(
            &me,
            t!("SkeletalEditor.Montage.AddNotifyStateAtThePlayhead").to_string(),
            |e, w, cx| events::add(e, true, e.shell.clock.t, w, cx),
        ))
        .separator()
        .item(entry(
            &me,
            t!("SkeletalEditor.Montage.MontageSettings").to_string(),
            |e, _, _| e.select(AnimSelection::None),
        ))
    }

    fn hints(&self) -> Vec<(&'static str, &'static str)> {
        vec![
            (
                "SkeletalEditor.Montage.DragClipEdge",
                "SkeletalEditor.Montage.Trim2",
            ),
            (
                "SkeletalEditor.Montage.S",
                "SkeletalEditor.Montage.SplitAtPlayhead",
            ),
            (
                "SkeletalEditor.Montage.DragFromAssets",
                "SkeletalEditor.Montage.AddAClip",
            ),
            (
                "SkeletalEditor.Montage.DoubleClickLane",
                "SkeletalEditor.Montage.AddEvent",
            ),
        ]
    }

    fn key(&mut self, key: &Keystroke, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if key.key != "s" || key.modifiers.modified() {
            return false;
        }
        self.split(window, cx);
        true
    }

    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selection = self.model.selection.clone();
        edit(self, window, cx, |m| {
            match selection {
                AnimSelection::MontageSegment { id, .. } => {
                    m.delete_segment(&id);
                }
                AnimSelection::MontageSlot { track } => {
                    m.delete_track(&track);
                }
                AnimSelection::MontageSection { id } => {
                    m.delete_section(&id);
                }
                AnimSelection::Notify { id } | AnimSelection::NotifyState { id } => {
                    m.notify_edit(&t!("SkeletalEditor.Montage.DeleteEvent"), None, |v, _| {
                        (v.delete(&id), ())
                    });
                }
                _ => {}
            }
            m.selection = AnimSelection::None;
            Ok(())
        });
    }

    fn select_location(&mut self, at: &str, _: &mut Window, _: &mut Context<Self>) {
        let track = self
            .model
            .asset()
            .tracks
            .iter()
            .find(|t| t.id == at || t.segments.iter().any(|s| s.id == at))
            .map(|t| t.id.clone());
        match track {
            Some(track) if track == at => {
                self.model.select_slot(at);
            }
            Some(track) => {
                self.model.select_segment(&track, at);
            }
            None => {
                let _ = self.model.select_section(at) || self.model.select_notify(at);
            }
        }
        self.follow_tint();
    }

    fn after_change(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.follow_rig(cx);
        self.catch_up(cx);
        let (length, _) = self.span();
        let t = self.shell.clock.t;
        self.shell.clock.seek(t, length);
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
        self.rig.forget();
        self.built = None;
    }
}
