//! The Assets tab: this skeleton's clips as cards. Hovering scrubs a card,
//! dragging one drops it into the editor, double-clicking opens it.

use rust_i18n::t;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use gpui::prelude::FluentBuilder;
use gpui::*;
use pulsar_reflection::{AnimationSequenceAssetKind, AssetKind, SkeletonAssetKind};
use skeletal_assets::runtime::graph::compile::AssetSource;
use ui::button::{Button, ButtonVariants};
use ui::input::InputState;
use ui::menu::DropdownMenu;
use ui::{h_flex, v_flex, ActiveTheme, IconName, Sizable};

use super::fields;
use super::reading::with_read;
use super::shell::{entry, open_asset, Studio};
use super::surface::AssetDrag;
use crate::anim_editors::graph_preview::ProjectAssets;
use crate::anim_editors::refs::{self, ProjectRefIndex, RefIndex};
use crate::core::asset_index;
use crate::core::assets::AnimSeqAsset;
use crate::core::{evaluate_world_transforms, Skeleton, Vec3};
use skeletal_assets::picker::Compat;

pub struct Card {
    pub id: String,
    pub name: SharedString,
    /// Read when the card is first shown.
    clip: Option<Option<Arc<AnimSeqAsset>>>,
}

/// Clips of one skeleton.
#[derive(Default)]
pub struct Assets {
    pub search: Option<Entity<InputState>>,
    source: Option<ProjectAssets>,
    skeleton_id: Option<String>,
    skeleton: Option<Skeleton>,
    pub cards: Vec<Card>,
    hover: Option<(usize, f32)>,
    /// The skeleton and clips being read for the cards.
    reading: Option<Task<()>>,
}

/// How many clips one read task takes, so cards fill in as they arrive.
const BATCH: usize = 8;

impl Assets {
    /// Follow the editor's skeleton.
    pub fn follow(&mut self, root: &Path, skeleton: Option<String>) {
        if self.source.is_some() && self.skeleton_id == skeleton {
            return;
        }
        let source = ProjectAssets::new(root);
        self.skeleton = None;
        self.reading = None;
        let mut cards: Vec<Card> = ProjectRefIndex::new(root)
            .candidates(AnimationSequenceAssetKind::KIND)
            .into_iter()
            .filter(|c| skeleton.is_none() || c.primary_skeleton == skeleton)
            .map(|c| Card {
                id: c.id,
                name: c.name.into(),
                clip: None,
            })
            .collect();
        cards.sort_by_key(|c| c.name.to_lowercase());
        self.cards = cards;
        self.source = Some(source);
        self.skeleton_id = skeleton;
        self.hover = None;
    }

    /// Read the list again (a clip was made or removed).
    pub fn forget(&mut self) {
        self.source = None;
    }

    /// Fill the cards with what has been read. Returns what to read next, if
    /// nothing is being read now.
    fn take_read(&mut self, shown: &[usize]) -> Vec<(&'static str, String)> {
        let Some(source) = &self.source else {
            return Vec::new();
        };
        let mut wanted = Vec::new();
        if let (None, Some(id)) = (&self.skeleton, &self.skeleton_id) {
            if source.is_read(SkeletonAssetKind::KIND, id) {
                self.skeleton = source.skeleton(id).map(|s| s.skeleton());
            } else {
                wanted.push((SkeletonAssetKind::KIND, id.clone()));
            }
        }
        for i in shown {
            let card = &mut self.cards[*i];
            if card.clip.is_some() {
                continue;
            }
            if source.is_read(AnimationSequenceAssetKind::KIND, &card.id) {
                card.clip = Some(source.sequence(&card.id));
            } else if wanted.len() < BATCH {
                wanted.push((AnimationSequenceAssetKind::KIND, card.id.clone()));
            }
        }
        if self.reading.is_some() {
            wanted.clear();
        }
        wanted
    }
}

/// Where the parts of a stick figure go, as (from, to, width, shade).
type Stick = (Vec3, Vec3, f32, f32);

/// The bones of a posed skeleton as lines for a small picture.
pub fn stick_figure(skeleton: &Skeleton, clip: &AnimSeqAsset, time: f32) -> Vec<Stick> {
    let world = evaluate_world_transforms(skeleton, &clip.clip, time);
    let place: HashMap<&str, Vec3> = world
        .iter()
        .map(|(id, m)| (id.as_str(), m.transform_point(Vec3::ZERO)))
        .collect();
    skeleton
        .bones
        .iter()
        .filter_map(|b| {
            let parent = skeleton.bone(b.parent.as_deref()?)?;
            // A root sits on the ground: no line from there to the hips.
            parent.parent.as_ref()?;
            let id = b.id.to_lowercase();
            let shade = if id.ends_with("_r") || id.contains("right") {
                0.45
            } else {
                0.85
            };
            let width = if ["spine", "neck", "chest"].iter().any(|k| id.contains(k)) {
                5.0
            } else {
                3.0
            };
            Some((
                *place.get(parent.id.as_str())?,
                *place.get(b.id.as_str())?,
                width,
                shade,
            ))
        })
        .collect()
}

fn picture(sticks: Vec<Stick>, color: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let flat = |p: Vec3| (p.x * 0.75 + p.z * 0.66, p.y);
            let points = || sticks.iter().flat_map(|s| [flat(s.0), flat(s.1)]);
            let (mut lo, mut hi) = ((f32::MAX, f32::MAX), (f32::MIN, f32::MIN));
            for (x, y) in points() {
                lo = (lo.0.min(x), lo.1.min(y));
                hi = (hi.0.max(x), hi.1.max(y));
            }
            let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
            let k =
                ((h - 14.0) / (hi.1 - lo.1).max(0.01)).min((w - 14.0) / (hi.0 - lo.0).max(0.01));
            let at = |p: Vec3| {
                let (x, y) = flat(p);
                bounds.origin
                    + point(
                        px(w * 0.5 + (x - (lo.0 + hi.0) * 0.5) * k),
                        px(h - 7.0 - (y - lo.1) * k),
                    )
            };
            for (a, b, width, shade) in &sticks {
                let mut line = PathBuilder::stroke(px(*width));
                line.move_to(at(*a));
                line.line_to(at(*b));
                if let Ok(path) = line.build() {
                    window.paint_path(path, color.opacity(*shade));
                }
            }
        },
    )
    .size_full()
}

struct Ghost(SharedString);
impl Render for Ghost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded(px(5.0))
            .bg(cx.theme().blue)
            .text_xs()
            .text_color(gpui::white())
            .child(self.0.clone())
    }
}

/// The sequences that fit the editor's skeleton: id and name.
pub fn sequences<E: Studio>(this: &E) -> Vec<(String, String)> {
    of_kind(this, AnimationSequenceAssetKind::KIND)
}

/// Picks the clip a character is shown in: the reference pose or one of its
/// skeleton's clips. `now` is the id and name of the one picked.
pub fn pose_menu<E: Studio>(
    this: &E,
    now: Option<(String, String)>,
    pick: fn(&mut E, Option<&str>, &mut Context<E>),
    cx: &mut Context<E>,
) -> AnyElement {
    let me = cx.entity().downgrade();
    let label = now
        .as_ref()
        .map_or(t!("SkeletalEditor.Assets.Reference").to_string(), |n| {
            n.1.clone()
        });
    let label = t!("SkeletalEditor.Assets.PoseLabel", label = label).to_string();
    let clips = sequences(this);
    Button::new("pose-pick")
        .label(label)
        .icon(IconName::User)
        .ghost()
        .small()
        .tooltip(t!("SkeletalEditor.Assets.WhatTheCharacterIsShownIn").to_string())
        .popup_menu(move |menu, _, _| {
            let rest = entry(
                &me,
                t!("SkeletalEditor.Assets.ReferencePose").to_string(),
                move |e, _, cx| pick(e, None, cx),
            );
            clips.iter().fold(
                menu.item(rest.checked(now.is_none())),
                |menu, (id, name)| {
                    let (on, id) = (now.as_ref().is_some_and(|n| n.0 == *id), id.clone());
                    let item = entry(&me, name.clone(), move |e, _, cx| pick(e, Some(&id), cx));
                    menu.item(item.checked(on))
                },
            )
        })
        .into_any_element()
}

/// The assets of a kind that fit the editor's skeleton: id and name.
pub fn of_kind<E: Studio>(this: &E, kind: &'static str) -> Vec<(String, String)> {
    let index = ProjectRefIndex::new(&this.shell().root);
    let skeleton = Studio::skeleton(this);
    refs::picker_entries(&index, kind, skeleton.as_deref())
        .into_iter()
        .filter(|e| !matches!(e.compat, Compat::Incompatible { .. }))
        .map(|e| (e.candidate.id.clone(), e.candidate.name.clone()))
        .collect()
}

/// The tab's content.
pub fn panel<E: Studio>(this: &mut E, window: &mut Window, cx: &mut Context<E>) -> AnyElement {
    gallery(this, None, window, cx)
}

/// A clip card was clicked.
pub type PickClip<E> = fn(&mut E, &str, &mut Window, &mut Context<E>);

/// The clips as cards; with `pick`, one of them is the chosen one.
pub fn gallery<E: Studio>(
    this: &mut E,
    pick: Option<(Option<String>, PickClip<E>)>,
    _window: &mut Window,
    cx: &mut Context<E>,
) -> AnyElement {
    let skeleton = this.skeleton();
    let root = this.shell().root.clone();
    let theme = cx.theme().clone();
    let assets = &mut this.shell_mut().assets;
    assets.follow(&root, skeleton);
    let query = assets
        .search
        .as_ref()
        .map(|s| s.read(cx).value().to_lowercase())
        .unwrap_or_default();
    let shown: Vec<usize> = (0..assets.cards.len())
        .filter(|i| query.is_empty() || assets.cards[*i].name.to_lowercase().contains(&query))
        .collect();
    let wanted = assets.take_read(&shown);
    if !wanted.is_empty() {
        let task = with_read(
            |e: &E| e.shell().assets.source.as_ref(),
            this,
            wanted,
            cx,
            |e, _| e.shell_mut().assets.reading = None,
        );
        this.shell_mut().assets.reading = task;
    }
    let listed = asset_index::is_indexed(&root);
    let assets = &this.shell().assets;
    let cards: Vec<AnyElement> = shown
        .iter()
        .map(|&i| {
            let card = &assets.cards[i];
            let clip = card.clip.clone().flatten();
            let duration = clip.as_ref().map_or(0.0, |c| c.clip.duration);
            let k = assets.hover.filter(|h| h.0 == i).map_or(0.25, |h| h.1);
            let sticks = match (&assets.skeleton, &clip) {
                (Some(s), Some(c)) => stick_figure(s, c, k * duration * 0.999),
                _ => Vec::new(),
            };
            let drag = AssetDrag {
                id: card.id.clone(),
                name: card.name.clone(),
                kind: AnimationSequenceAssetKind::KIND,
                duration,
            };
            let id = card.id.clone();
            let on = pick.as_ref().is_some_and(|p| p.0.as_ref() == Some(&id));
            let pick = pick.as_ref().map(|p| p.1);
            v_flex()
                .id(("clip", i))
                .min_w_0()
                .h(px(112.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(if on { theme.blue } else { theme.border })
                .overflow_hidden()
                .when(pick.is_none(), |c| c.cursor_grab())
                .when(pick.is_some(), |c| c.cursor_pointer())
                .hover(|s| s.border_color(theme.blue))
                .child(
                    div()
                        .w_full()
                        .h(px(86.0))
                        .bg(theme.secondary)
                        .child(picture(sticks, theme.foreground)),
                )
                .child(
                    h_flex()
                        .w_full()
                        .px_2()
                        .py_1()
                        .gap_1()
                        .text_xs()
                        .child(div().flex_1().min_w_0().truncate().child(card.name.clone()))
                        .child(
                            div()
                                .text_color(theme.muted_foreground)
                                .child(match card.clip {
                                    Some(_) => format!("{duration:.2} s"),
                                    None => "\u{2026}".to_string(),
                                }),
                        ),
                )
                .child(
                    canvas(
                        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                        {
                            let me = cx.entity().downgrade();
                            move |bounds, hitbox: Hitbox, window, _| {
                                window.on_mouse_event(
                                    move |e: &MouseMoveEvent, phase, window, cx| {
                                        if phase != DispatchPhase::Bubble
                                            || !hitbox.is_hovered(window)
                                        {
                                            return;
                                        }
                                        let k = f32::from(e.position.x - bounds.origin.x)
                                            / f32::from(bounds.size.width).max(1.0);
                                        let _ = me.update(cx, |this, cx| {
                                            this.shell_mut().assets.hover =
                                                Some((i, k.clamp(0.0, 1.0)));
                                            cx.notify();
                                        });
                                    },
                                );
                            }
                        },
                    )
                    .absolute()
                    .inset_0()
                    .size_full(),
                )
                .on_drag(drag, |d, _, _, cx| {
                    let name = d.name.clone();
                    cx.new(|_| Ghost(name))
                })
                .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
                    if let Some(pick) = pick {
                        pick(this, &id, window, cx);
                        cx.notify();
                    }
                    if e.click_count() >= 2 {
                        let index = ProjectRefIndex::new(&this.shell().root);
                        if let Some(path) = index.locate_path(AnimationSequenceAssetKind::KIND, &id)
                        {
                            open_asset(path, window, cx);
                        }
                    }
                }))
                .into_any_element()
        })
        .collect();
    let search = assets.search.clone();
    v_flex()
        .size_full()
        .children(search.map(|s| fields::search_box(&s, cx)))
        .child(
            div()
                .id("clip-cards")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p_2()
                .when(cards.is_empty(), |d| {
                    d.child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(if listed {
                                t!("SkeletalEditor.Assets.NoClipsForThisSkeletonYet").to_string()
                            } else {
                                t!("SkeletalEditor.Assets.ReadingClips").to_string()
                            }),
                    )
                })
                .child(div().w_full().grid().grid_cols(2).gap_2().children(cards)),
        )
        .into_any_element()
}
