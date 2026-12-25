//! Which bones each layer of a Layered Blend per Bone takes.

use gpui::*;
use graphy_blueprint::NodeInstance;
use rust_i18n::t;
use serde_json::Value;
use skeletal_assets::bone_mask::BoneMaskSpec;
use ui::button::{Button, ButtonVariants};
use ui::{IconName, Sizable};

use super::GraphEditor;
use crate::anim_editors::bone_mask_edit::{self as masks, BranchField, Preset};
use crate::anim_editors::skeleton_masks::{self, MaskOp};
use crate::studio::fields::{Item, Num, Ui};
use crate::studio::shell::{edit, Studio};

const DEPTHS: [(&str, Option<u32>); 5] = [
    ("SkeletalEditor.GraphMasks.AllBelow", None),
    ("SkeletalEditor.GraphMasks.OnlyIt", Some(0)),
    ("SkeletalEditor.GraphMasks.1Level", Some(1)),
    ("SkeletalEditor.GraphMasks.2Levels", Some(2)),
    ("SkeletalEditor.GraphMasks.3Levels", Some(3)),
];

impl GraphEditor {
    fn edit_mask(
        &mut self,
        node: &str,
        layer: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut BoneMaskSpec) -> Result<(), String>,
    ) {
        let skeleton = self.rig.rig.as_ref().map(|r| r.skeleton.clone());
        let library = self.library.clone();
        edit(self, window, cx, |m| {
            m.edit_mask(node, layer, skeleton.as_ref(), &library, change)
        });
    }

    /// Put a layer's own rule on the skeleton, for other layers to use too.
    fn share_mask(
        &mut self,
        node: &str,
        layer: usize,
        spec: BoneMaskSpec,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = Studio::skeleton(self) else {
            return;
        };
        let mut name = String::new();
        let saved = skeleton_masks::update(&self.shell.root, &id, |a| {
            name = skeleton_masks::apply(
                a,
                MaskOp::Add {
                    name: "Mask".into(),
                    spec,
                },
            )?;
            Ok(())
        });
        match saved {
            Ok(asset) => {
                self.library = asset.masks;
                self.edit_mask(node, layer, window, cx, |s| {
                    masks::use_named(s, &name);
                    Ok(())
                });
            }
            Err(e) => self.shell.status = Some(e),
        }
        cx.notify();
    }

    pub(super) fn mask_sections(
        &self,
        node: &NodeInstance,
        ui: &Ui<Self>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let count = node
            .properties
            .get("count")
            .and_then(Value::as_u64)
            .unwrap_or(1)
            .max(1);
        let specs = masks::read(
            node.properties.get("masks").unwrap_or(&Value::Null),
            count as usize,
        );
        specs
            .iter()
            .enumerate()
            .map(|(layer, spec)| self.mask_section(&node.id, layer, spec, ui, cx))
            .collect()
    }

    fn mask_section(
        &self,
        node: &str,
        layer: usize,
        spec: &BoneMaskSpec,
        ui: &Ui<Self>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = |what: &str| format!("mask-{layer}-{what}");
        let id = node.to_string();
        let current = spec.profile.clone();
        let label = current
            .clone()
            .unwrap_or_else(|| t!("SkeletalEditor.GraphMasks.OnlyHere").to_string());
        let source = ui.choice(
            &key("source"),
            label,
            move |e: &mut Self, _| {
                let own = id.clone();
                let mut items = vec![Item::new(
                    t!("SkeletalEditor.GraphMasks.OnlyHere").to_string(),
                    move |e: &mut Self, w, cx| {
                        let library = e.library.clone();
                        e.edit_mask(&own, layer, w, cx, |s| match s.profile {
                            Some(_) => masks::detach(s, &library),
                            None => Ok(()),
                        });
                    },
                )
                .checked(current.is_none())];
                for mask in &e.library {
                    let (id, name) = (id.clone(), mask.name.clone());
                    items.push(
                        Item::new(mask.name.clone(), move |e: &mut Self, w, cx| {
                            e.edit_mask(&id, layer, w, cx, |s| {
                                masks::use_named(s, &name);
                                Ok(())
                            });
                        })
                        .icon(IconName::User)
                        .checked(current.as_ref() == Some(&mask.name)),
                    );
                }
                items
            },
            cx,
        );
        let mut rows = vec![ui.row(&t!("SkeletalEditor.GraphMasks.Mask"), vec![source], cx)];
        if let Some(rig) = &self.rig.rig {
            let (some, all) = masks::coverage(spec, &rig.skeleton, &self.library);
            rows.push(
                ui.note(
                    t!(
                        "SkeletalEditor.GraphMasks.ReachesSomeOfAllBones",
                        some = some,
                        all = all
                    )
                    .to_string(),
                    cx,
                ),
            );
        }
        if spec.profile.is_none() {
            for (n, branch) in spec.branches.iter().enumerate() {
                rows.push(self.branch_row(node, layer, n, branch, ui, cx));
            }
            let id = node.to_string();
            let rest = ui.slider(
                &key("rest"),
                spec.default_weight,
                Num::range(0.0, 1.0).step(0.01),
                move |e, v, w, cx| {
                    e.edit_mask(&id, layer, w, cx, |s| masks::set_default_weight(s, v));
                },
                cx,
            );
            rows.push(ui.row(&t!("SkeletalEditor.GraphMasks.OtherBones"), vec![rest], cx));
            let (id, start) = (node.to_string(), spec.branches.is_empty());
            let add = ui.choice(
                &key("add"),
                t!("SkeletalEditor.GraphMasks.AddBone").to_string(),
                move |e: &mut Self, _| {
                    e.bones()
                        .into_iter()
                        .map(|(bone, name)| {
                            let id = id.clone();
                            Item::new(name, move |e: &mut Self, w, cx| {
                                e.edit_mask(&id, layer, w, cx, |s| {
                                    match start {
                                        true => {
                                            masks::apply_preset(s, &Preset::Subtree(bone.clone()))
                                        }
                                        false => masks::add_branch(s, &bone),
                                    }
                                    Ok(())
                                });
                            })
                        })
                        .collect()
                },
                cx,
            );
            let (id, rule) = (node.to_string(), spec.clone());
            let share = Button::new(SharedString::from(key("share")))
                .label(t!("SkeletalEditor.GraphMasks.Share").to_string())
                .ghost()
                .xsmall()
                .tooltip(t!("SkeletalEditor.GraphMasks.KeepThisMaskOnTheSkeleton").to_string())
                .on_click(
                    cx.listener(move |e, _, w, cx| e.share_mask(&id, layer, rule.clone(), w, cx)),
                )
                .into_any_element();
            rows.push(ui.row("", vec![add, share], cx));
        }
        ui.section(
            t!("SkeletalEditor.GraphMasks.LayerLayer", layer = layer + 1).to_string(),
            None,
            rows,
            cx,
        )
    }

    fn branch_row(
        &self,
        node: &str,
        layer: usize,
        n: usize,
        branch: &skeletal_assets::bone_mask::MaskBranch,
        ui: &Ui<Self>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = |what: &str| format!("mask-{layer}-{n}-{what}");
        let name = self.bones().into_iter().find(|b| b.0 == branch.bone);
        let name = name.map_or(branch.bone.clone(), |b| b.1);
        let (id, depth) = (node.to_string(), branch.depth);
        let label = DEPTHS.iter().find(|d| d.1 == depth).map_or_else(
            || t!("SkeletalEditor.GraphMasks.Some").to_string(),
            |d| t!(d.0).to_string(),
        );
        let reach = ui.choice(
            &key("depth"),
            label,
            move |_, _| {
                DEPTHS
                    .iter()
                    .map(|&(label, value)| {
                        let id = id.clone();
                        Item::new(t!(label).to_string(), move |e: &mut Self, w, cx| {
                            e.edit_mask(&id, layer, w, cx, |s| {
                                masks::set_branch(s, n, BranchField::Depth(value))
                            });
                        })
                        .checked(value == depth)
                    })
                    .collect()
            },
            cx,
        );
        let id = node.to_string();
        let weight = ui.number(
            &key("weight"),
            branch.weight,
            Num::range(0.0, 1.0).step(0.01),
            move |e, v, w, cx| {
                e.edit_mask(&id, layer, w, cx, |s| {
                    masks::set_branch(s, n, BranchField::Weight(v))
                });
            },
            cx,
        );
        let id = node.to_string();
        let remove = Button::new(SharedString::from(key("remove")))
            .icon(IconName::Close)
            .ghost()
            .xsmall()
            .tooltip(t!("SkeletalEditor.GraphMasks.Remove").to_string())
            .on_click(cx.listener(move |e, _, w, cx| {
                e.edit_mask(&id, layer, w, cx, |s| {
                    masks::remove_branch(s, n);
                    Ok(())
                });
            }))
            .into_any_element();
        ui.row(&name, vec![reach, weight, remove], cx)
    }
}
