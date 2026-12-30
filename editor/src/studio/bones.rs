//! The bone tree every editor with a skeleton shows on the left.

use rust_i18n::t;
use std::collections::HashSet;
use std::rc::Rc;

use gpui::prelude::FluentBuilder;
use gpui::*;
use ui::menu::context_menu::ContextMenuExt;
use ui::menu::PopupMenu;
use ui::{h_flex, ActiveTheme, Icon, IconName};
use ui_common::tokens;

use super::shell::Studio;
use crate::core::Skeleton;

/// One visible bone.
#[derive(Clone, Debug, PartialEq)]
pub struct BoneRow {
    pub id: String,
    pub name: String,
    pub depth: usize,
    /// Whether it is unfolded; `None` without children.
    pub open: Option<bool>,
}

/// The rows to show: folded parts left out, or a flat list while searching.
pub fn rows(skeleton: &Skeleton, shut: &HashSet<String>, query: &str) -> Vec<BoneRow> {
    let mut hidden_below: Option<usize> = None;
    let parents: HashSet<&str> = skeleton
        .bones
        .iter()
        .filter_map(|b| b.parent.as_deref())
        .collect();
    let mut out = Vec::new();
    for (bone, depth) in skeleton.depth_first() {
        if !query.is_empty() {
            let hit =
                bone.name.to_lowercase().contains(query) || bone.id.to_lowercase().contains(query);
            if hit {
                out.push(BoneRow {
                    id: bone.id.clone(),
                    name: bone.name.clone(),
                    depth: 0,
                    open: None,
                });
            }
            continue;
        }
        if hidden_below.is_some_and(|d| depth > d) {
            continue;
        }
        hidden_below = None;
        let folded = shut.contains(&bone.id);
        if folded {
            hidden_below = Some(depth);
        }
        out.push(BoneRow {
            id: bone.id.clone(),
            name: bone.name.clone(),
            depth,
            open: parents.contains(bone.id.as_str()).then_some(!folded),
        });
    }
    out
}

type Trail<E> = Rc<dyn Fn(&E, &str, &App) -> Option<AnyElement>>;
type BoneMenu<E> = Rc<dyn Fn(PopupMenu, String, WeakEntity<E>) -> PopupMenu>;

/// How an editor uses the tree.
pub struct TreeSpec<E: Studio> {
    pub selected: Option<String>,
    pub pick: fn(&mut E, String, Modifiers, &mut Window, &mut Context<E>),
    pub fold: fn(&mut E) -> &mut HashSet<String>,
    /// What stands at the right end of a bone's row.
    pub trail: Option<Trail<E>>,
    pub menu: Option<BoneMenu<E>>,
}

/// The tree. Only the rows on screen are built.
pub fn tree<E: Studio>(rows: Vec<BoneRow>, spec: TreeSpec<E>, cx: &mut Context<E>) -> AnyElement {
    let rows = Rc::new(rows);
    let count = rows.len();
    let spec = Rc::new(spec);
    if count == 0 {
        return div()
            .p_3()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(t!("SkeletalEditor.Bones.NoBonesHere").to_string())
            .into_any_element();
    }
    uniform_list(
        "bone-tree",
        count,
        cx.processor(move |this: &mut E, range: std::ops::Range<usize>, _, cx| {
            range
                .filter_map(|i| rows.get(i))
                .map(|row| line(this, row, &spec, cx))
                .collect::<Vec<_>>()
        }),
    )
    .size_full()
    .into_any_element()
}

fn line<E: Studio>(
    this: &E,
    row: &BoneRow,
    spec: &Rc<TreeSpec<E>>,
    cx: &mut Context<E>,
) -> AnyElement {
    let theme = cx.theme().clone();
    let on = spec.selected.as_deref() == Some(row.id.as_str());
    let (id, fold_id, menu_id) = (row.id.clone(), row.id.clone(), row.id.clone());
    let (pick, fold) = (spec.pick, spec.fold);
    let me = cx.entity().downgrade();
    let trail = spec.trail.as_ref().and_then(|t| t(this, &row.id, cx));
    let line = h_flex()
        .id(SharedString::from(format!("bone-{}", row.id)))
        .w_full()
        .h(px(26.0))
        .pl(rems(0.5 + row.depth as f32))
        .pr_2()
        .gap_1p5()
        .items_center()
        .text_xs()
        .border_1()
        .border_color(transparent_black())
        .when(!on, |r| r.hover(|s| s.bg(theme.secondary)))
        .when(on, |r| {
            r.bg(theme.list_active)
                .border_color(theme.list_active_border)
        })
        .child(match row.open {
            Some(open) => div()
                .id(SharedString::from(format!("fold-{}", row.id)))
                .cursor_pointer()
                .child(
                    Icon::new(if open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .size(tokens::ICON_BUTTON)
                    .text_color(theme.muted_foreground),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let shut = fold(this);
                    if !shut.remove(&fold_id) {
                        shut.insert(fold_id.clone());
                    }
                    cx.stop_propagation();
                    cx.notify();
                }))
                .into_any_element(),
            None => div().w(px(14.0)).flex_shrink_0().into_any_element(),
        })
        .child(
            Icon::new(IconName::SelectPoint3d)
                .size(tokens::ICON_BUTTON)
                .text_color(theme.muted_foreground),
        )
        .child(div().flex_1().min_w_0().truncate().child(row.name.clone()))
        .children(trail)
        .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
            pick(this, id.clone(), e.modifiers(), window, cx);
            cx.notify();
        }));
    match spec.menu.clone() {
        Some(menu) => line
            .context_menu(move |popup, _, _| menu(popup, menu_id.clone(), me.clone()))
            .into_any_element(),
        None => line.into_any_element(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui::*` brings its own `test`.
    use crate::core::Transform;
    use core::prelude::v1::test;
    use skeletal_assets::skeleton::Bone;

    fn skeleton() -> Skeleton {
        let bone = |id: &str, parent: Option<&str>| Bone {
            id: id.into(),
            name: id.to_uppercase(),
            parent: parent.map(Into::into),
            bind_transform: Transform::default(),
        };
        Skeleton {
            bones: vec![
                bone("root", None),
                bone("hip", Some("root")),
                bone("leg", Some("hip")),
            ],
        }
    }

    #[test]
    fn folding_hides_what_is_below_and_search_flattens() {
        let s = skeleton();
        let shut = HashSet::from(["hip".to_string()]);
        let shown = rows(&s, &shut, "");
        assert_eq!(shown.len(), 2);
        assert_eq!(shown[1].open, Some(false));
        let found = rows(&s, &shut, "leg");
        assert_eq!((found.len(), found[0].depth), (1, 0));
    }
}
