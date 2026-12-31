//! What is selected, as fields: a transition with its rule, a state, a
//! parameter, any other node from its catalogue entry, or the graph itself.

use gpui::*;
use graphy_blueprint::NodeInstance;
use pulsar_reflection::{
    AnimationSequenceAssetKind, AssetKind, AssetRef, BlendSpaceAssetKind, SkeletonAssetKind,
};
use rust_i18n::t;
use serde_json::{json, Value};
use skeletal_assets::anim_graph::catalogue::{node_def, GraphKind, ParamType, PropDef, PropKind};
use skeletal_assets::anim_graph::rule::{RuleSource, SimpleRule, COMPARISONS};
use skeletal_assets::anim_graph::Motion;
use ui::button::{Button, ButtonVariants};
use ui::{ActiveTheme, IconName, Sizable};
use ui_common::tokens;

use super::{pin_color, GraphEditor};
use crate::anim_editors::anim_graph_model::{GraphRef, Plays};
use crate::anim_editors::refs::ProjectRefIndex;
use crate::anim_editors::selection::AnimSelection;
use crate::studio::assets::of_kind;
use crate::studio::fields::{Item, Num, Ui, NUM};
use crate::studio::shell::{edit, open_asset, used_by, Studio};

/// `reset_on_entry` as "Reset on entry".
fn sentence(name: &str) -> String {
    let text = name.replace('_', " ");
    let mut chars = text.chars();
    chars
        .next()
        .map_or(String::new(), |c| c.to_uppercase().chain(chars).collect())
}

const CURVES: [(&str, &str); 4] = [
    ("ease_in_out", "SkeletalEditor.GraphProperties.EaseInAndOut"),
    ("ease_in", "SkeletalEditor.GraphProperties.EaseIn"),
    ("ease_out", "SkeletalEditor.GraphProperties.EaseOut"),
    ("linear", "SkeletalEditor.GraphProperties.Linear"),
];
const INTERRUPTS: [(&str, &str); 4] = [
    ("none", "SkeletalEditor.GraphProperties.Nothing"),
    (
        "source",
        "SkeletalEditor.GraphProperties.ExitsOfTheOldState",
    ),
    (
        "target",
        "SkeletalEditor.GraphProperties.ExitsOfTheNewState",
    ),
    ("both", "SkeletalEditor.GraphProperties.Either"),
];
const LOOPS: [(&str, &str); 3] = [
    ("loop", "SkeletalEditor.GraphProperties.Always"),
    ("once", "SkeletalEditor.GraphProperties.PlayOnce"),
    ("inherit", "SkeletalEditor.GraphProperties.AsTheAssetSays"),
];

impl GraphEditor {
    pub(super) fn properties(&mut self, ui: &Ui<Self>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        match self.model.selection.clone() {
            AnimSelection::GraphNode { id } => {
                let Some(node) = self.model.graph().nodes.get(&id).cloned() else {
                    return self.graph_properties(ui, cx);
                };
                match node.node_type.as_str() {
                    "sm.transition" => self.transition_properties(&node, ui, cx),
                    "sm.state" => self.state_properties(&node, ui, cx),
                    _ => self.node_properties(&node, ui, cx),
                }
            }
            AnimSelection::GraphParameter { name } => self.parameter_properties(&name, ui, cx),
            _ => self.graph_properties(ui, cx),
        }
    }

    fn set(
        &mut self,
        node: &str,
        prop: &str,
        value: Value,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.model.property(node, prop) != Some(&value) {
            edit(self, w, cx, |m| m.set_property(node, prop, value));
        }
    }

    /// Bones by id and name, in the skeleton's order.
    pub(super) fn bones(&self) -> Vec<(String, String)> {
        let rig = self.rig.rig.as_ref();
        let bones = rig.map_or(&[][..], |r| &r.skeleton.bones[..]);
        bones
            .iter()
            .map(|b| (b.id.clone(), b.name.clone()))
            .collect()
    }

    fn one_of(
        &self,
        node: &NodeInstance,
        prop: &'static str,
        options: &'static [(&'static str, &'static str)],
        ui: &Ui<Self>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let now = node
            .properties
            .get(prop)
            .and_then(Value::as_str)
            .unwrap_or(options[0].0)
            .to_string();
        let label = options
            .iter()
            .find(|o| o.0 == now)
            .map_or_else(String::new, |o| t!(o.1).to_string());
        let id = node.id.clone();
        ui.choice(
            &format!("prop-{prop}"),
            label,
            move |_, _| {
                options
                    .iter()
                    .map(|&(value, label)| {
                        let id = id.clone();
                        Item::new(t!(label).to_string(), move |e: &mut Self, w, cx| {
                            e.set(&id, prop, json!(value), w, cx)
                        })
                        .checked(value == now)
                    })
                    .collect()
            },
            cx,
        )
    }

    fn warnings(&self, id: &str, cx: &App) -> Vec<AnyElement> {
        let own = |d: &&skeletal_assets::diagnostics::Diagnostic| {
            d.location.as_deref().and_then(|l| l.rsplit('/').next()) == Some(id)
        };
        let theme = cx.theme();
        let problems = self.shell.derived.problems.iter().filter(own);
        problems
            .map(|d| {
                div()
                    .m_2()
                    .px_2()
                    .py_1p5()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.yellow.opacity(0.4))
                    .bg(theme.yellow.opacity(0.08))
                    .text_xs()
                    .child(d.message.clone())
                    .into_any_element()
            })
            .collect()
    }

    fn open_button(
        &self,
        key: &'static str,
        label: String,
        node: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = node.to_string();
        Button::new(key)
            .icon(IconName::GitBranch)
            .label(label)
            .outline()
            .small()
            .on_click(cx.listener(move |e, _, w, cx| e.enter(&id, w, cx)))
            .into_any_element()
    }

    // ---- transitions ------------------------------------------------------

    fn transition_properties(
        &self,
        node: &NodeInstance,
        ui: &Ui<Self>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let g = self.model.graph();
        let ends = self
            .model
            .transitions()
            .into_iter()
            .find(|t| t.id == node.id);
        let title = match &ends {
            Some(t) => format!(
                "{} \u{2192} {}",
                self.model.node_name(g, &t.from),
                self.model.node_name(g, &t.to)
            ),
            None => t!("SkeletalEditor.GraphProperties.LooseTransition").to_string(),
        };
        let mut out = vec![ui.heading(
            IconName::ArrowRight,
            title,
            t!("SkeletalEditor.GraphProperties.Transition").to_string(),
            vec![ui.trash(cx)],
            cx,
        )];
        out.extend(self.warnings(&node.id, cx));
        out.push(ui.section(
            t!("SkeletalEditor.GraphProperties.When").to_string(),
            None,
            self.rule_rows(&node.id, ui, cx),
            cx,
        ));
        let number = |key: &str| {
            node.properties
                .get(key)
                .and_then(Value::as_f64)
                .unwrap_or(0.0) as f32
        };
        let id = node.id.clone();
        let duration = ui.slider(
            "transition-duration",
            number("duration"),
            Num::range(0.0, 1.0).step(0.005).unit("s"),
            move |e, v, w, cx| e.set(&id, "duration", json!(v), w, cx),
            cx,
        );
        let id = node.id.clone();
        let order = ui.number(
            "transition-priority",
            number("priority"),
            Num::range(0.0, 1000.0).step(0.05),
            move |e, v, w, cx| e.set(&id, "priority", json!(v.round() as i64), w, cx),
            cx,
        );
        out.push(ui.section(
            t!("SkeletalEditor.GraphProperties.Blend").to_string(),
            None,
            vec![
                ui.row(
                    &t!("SkeletalEditor.GraphProperties.Duration"),
                    vec![duration],
                    cx,
                ),
                ui.row(
                    &t!("SkeletalEditor.GraphProperties.Curve"),
                    vec![self.one_of(node, "curve", &CURVES, ui, cx)],
                    cx,
                ),
                ui.row(
                    &t!("SkeletalEditor.GraphProperties.InterruptedBy"),
                    vec![self.one_of(node, "interrupt", &INTERRUPTS, ui, cx)],
                    cx,
                ),
                ui.row(&t!("SkeletalEditor.GraphProperties.Order"), vec![order], cx),
                ui.note(
                    t!("SkeletalEditor.GraphProperties.WhenSeveralRulesAreTrueThe").to_string(),
                    cx,
                ),
            ],
            cx,
        ));
        out
    }

    fn rule_rows(
        &self,
        transition: &str,
        ui: &Ui<Self>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let rule = self
            .model
            .rule_graph(transition)
            .map(|g| (g, SimpleRule::read(g)));
        let open = self.open_button(
            "rule-open",
            t!("SkeletalEditor.GraphProperties.OpenAsAGraph").to_string(),
            transition,
            cx,
        );
        let rule = match rule {
            Some((_, Some(rule))) => Some(rule),
            Some((g, None)) if !skeletal_assets::anim_graph::rule::is_empty(g) => {
                return vec![
                    ui.note(
                        t!("SkeletalEditor.GraphProperties.ARuleGraphDecidesThis").to_string(),
                        cx,
                    ),
                    ui.row("", vec![open], cx),
                ];
            }
            _ => None,
        };
        let source = rule.as_ref().map(|r| match r {
            SimpleRule::Compare { source, .. } | SimpleRule::Flag { source, .. } => source.clone(),
        });
        let name = |s: &RuleSource| match s {
            RuleSource::Parameter(name) => name.clone(),
            RuleSource::StateTime => t!("SkeletalEditor.GraphProperties.TimeInState").to_string(),
            RuleSource::TimeLeft => t!("SkeletalEditor.GraphProperties.TimeLeftInClip").to_string(),
            RuleSource::Finished => t!("SkeletalEditor.GraphProperties.ClipFinished").to_string(),
        };
        let (id, now) = (transition.to_string(), source.clone());
        let label = source.as_ref().map_or(
            t!("SkeletalEditor.GraphProperties.PickWhatDecides").to_string(),
            name,
        );
        let what = ui.choice(
            "rule-source",
            label,
            move |e: &mut Self, _| {
                let params = e.model.asset().parameters.iter();
                let params = params.filter(|p| p.ty != ParamType::Vector);
                let mut all: Vec<(RuleSource, Option<Hsla>)> = params
                    .map(|p| (RuleSource::Parameter(p.name.clone()), Some(pin_color(p.ty))))
                    .collect();
                for source in [
                    RuleSource::Finished,
                    RuleSource::TimeLeft,
                    RuleSource::StateTime,
                ] {
                    all.push((source, None));
                }
                all.into_iter()
                    .map(|(source, color)| {
                        let (id, on) = (id.clone(), now.as_ref() == Some(&source));
                        let label = name(&source);
                        let item = Item::new(label, move |e: &mut Self, w, cx| {
                            let rule = e.model.rule_about(source.clone());
                            edit(e, w, cx, |m| m.set_rule(&id, &rule));
                        })
                        .checked(on);
                        match color.map(Rgba::from) {
                            Some(c) => item.color([c.r, c.g, c.b, c.a]),
                            None => item,
                        }
                    })
                    .collect()
            },
            cx,
        );
        let mut rows = vec![ui.row(&t!("SkeletalEditor.GraphProperties.LookAt"), vec![what], cx)];
        match rule {
            Some(SimpleRule::Compare { source, op, value }) => {
                let sign = COMPARISONS.iter().find(|c| c.0 == op).map_or("", |c| c.2);
                let (id, from, was) = (transition.to_string(), source.clone(), op.clone());
                let compare = ui.choice(
                    "rule-op",
                    sign,
                    move |_, _| {
                        COMPARISONS
                            .iter()
                            .map(|&(op, sign, label)| {
                                let (id, source) = (id.clone(), from.clone());
                                Item::new(label, move |e: &mut Self, w, cx| {
                                    let rule = SimpleRule::Compare {
                                        source: source.clone(),
                                        op: op.into(),
                                        value,
                                    };
                                    edit(e, w, cx, |m| m.set_rule(&id, &rule));
                                })
                                .detail(sign)
                                .checked(op == was)
                            })
                            .collect()
                    },
                    cx,
                );
                let step = match &source {
                    RuleSource::Parameter(name) => {
                        let [lo, hi] = self.range(name);
                        ((hi - lo) / 200.0).max(0.001)
                    }
                    _ => 0.01,
                };
                let unit = if matches!(source, RuleSource::Parameter(_)) {
                    ""
                } else {
                    "s"
                };
                let id = transition.to_string();
                let value = ui.number(
                    "rule-value",
                    value,
                    NUM.step(step).unit(unit),
                    move |e, value, w, cx| {
                        let rule = SimpleRule::Compare {
                            source: source.clone(),
                            op: op.clone(),
                            value,
                        };
                        edit(e, w, cx, |m| m.set_rule(&id, &rule));
                    },
                    cx,
                );
                rows.push(ui.row(
                    &t!("SkeletalEditor.GraphProperties.Is"),
                    vec![compare, value],
                    cx,
                ));
            }
            Some(SimpleRule::Flag { source, on }) => {
                let id = transition.to_string();
                let is = ui.choice(
                    "rule-on",
                    if on {
                        t!("SkeletalEditor.GraphProperties.On").to_string()
                    } else {
                        t!("SkeletalEditor.GraphProperties.Off").to_string()
                    },
                    move |_, _| {
                        [
                            ("SkeletalEditor.GraphProperties.On", true),
                            ("SkeletalEditor.GraphProperties.Off", false),
                        ]
                        .into_iter()
                        .map(|(label, to)| {
                            let (id, source) = (id.clone(), source.clone());
                            Item::new(t!(label).to_string(), move |e: &mut Self, w, cx| {
                                let rule = SimpleRule::Flag {
                                    source: source.clone(),
                                    on: to,
                                };
                                edit(e, w, cx, |m| m.set_rule(&id, &rule));
                            })
                            .checked(on == to)
                        })
                        .collect()
                    },
                    cx,
                );
                rows.push(ui.row(&t!("SkeletalEditor.GraphProperties.Is"), vec![is], cx));
            }
            None => {}
        }
        rows.push(ui.row("", vec![open], cx));
        rows
    }

    // ---- states -----------------------------------------------------------

    fn state_properties(
        &mut self,
        node: &NodeInstance,
        ui: &Ui<Self>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let name = self.model.node_name(self.model.graph(), &node.id);
        let id = node.id.clone();
        let rename = ui.text(
            "state-name",
            &name,
            &t!("SkeletalEditor.GraphProperties.Name"),
            move |e, v, w, cx| {
                if !v.trim().is_empty() {
                    e.set(&id, "name", json!(v.trim()), w, cx);
                }
            },
            cx,
        );
        let plays = self.model.plays(&node.id);
        let skeleton = Studio::skeleton(self);
        let label = match &plays {
            Plays::Graph => t!("SkeletalEditor.GraphProperties.ItsOwnGraph").to_string(),
            Plays::Nothing | Plays::Asset { id: None, .. } => {
                t!("SkeletalEditor.GraphProperties.NothingYet").to_string()
            }
            Plays::Asset {
                kind,
                id: Some(asset),
                ..
            } => {
                use crate::anim_editors::refs::RefStatus;
                match self.shell.status_of(kind, Some(asset), skeleton.as_deref()) {
                    RefStatus::Ok { name } | RefStatus::Incompatible { name, .. } => name,
                    _ => t!("SkeletalEditor.GraphProperties.MissingAsset").to_string(),
                }
            }
        };
        let (id, now) = (node.id.clone(), plays.clone());
        let what = ui.choice(
            "state-plays",
            label,
            move |e: &mut Self, _| {
                let current = match &now {
                    Plays::Asset { id: Some(id), .. } => Some(id.clone()),
                    _ => None,
                };
                let mut items = Vec::new();
                for (kind, icon) in [
                    (BlendSpaceAssetKind::KIND, IconName::Group),
                    (AnimationSequenceAssetKind::KIND, IconName::Movie),
                ] {
                    for (asset, name) in of_kind(e, kind) {
                        let (id, on) = (id.clone(), current.as_ref() == Some(&asset));
                        items.push(
                            Item::new(name, move |e: &mut Self, w, cx| {
                                edit(e, w, cx, |m| m.set_plays(&id, kind, &asset));
                            })
                            .icon(icon.clone())
                            .checked(on),
                        );
                    }
                }
                items
            },
            cx,
        );
        let mut shown = vec![what];
        if let Plays::Asset {
            kind,
            id: Some(asset),
            ..
        } = &plays
        {
            shown.push(self.open_asset_button("state-open", kind, asset.clone(), cx));
        }
        let mut rows = vec![
            ui.row(&t!("SkeletalEditor.GraphProperties.Name"), vec![rename], cx),
            ui.row(&t!("SkeletalEditor.GraphProperties.Plays"), shown, cx),
        ];
        if let Plays::Asset { looping, .. } = &plays {
            let label = LOOPS
                .iter()
                .find(|l| l.0 == looping)
                .map_or_else(String::new, |l| t!(l.1).to_string());
            let (id, now) = (node.id.clone(), looping.clone());
            let repeat = ui.choice(
                "state-loop",
                label,
                move |_, _| {
                    LOOPS
                        .iter()
                        .map(|&(value, label)| {
                            let id = id.clone();
                            Item::new(t!(label).to_string(), move |e: &mut Self, w, cx| {
                                edit(e, w, cx, |m| m.set_state_loop(&id, value));
                            })
                            .checked(value == now)
                        })
                        .collect()
                },
                cx,
            );
            rows.push(ui.row(&t!("SkeletalEditor.GraphProperties.Loop"), vec![repeat], cx));
        }
        let first = self.model.entry_state().as_ref() == Some(&node.id);
        let id = node.id.clone();
        let entry = ui.switch("state-entry", first, move |e, on, w, cx| {
            if on {
                edit(e, w, cx, |m| m.set_default_state(&id));
            } else {
                e.shell.status = Some(
                    t!("SkeletalEditor.GraphProperties.MakeAnotherStateTheEntryInstead")
                        .to_string(),
                );
                cx.notify();
            }
        });
        let id = node.id.clone();
        let again = node
            .properties
            .get("reset_on_entry")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let again = ui.switch("state-reset", again, move |e, on, w, cx| {
            e.set(&id, "reset_on_entry", json!(on), w, cx)
        });
        rows.push(ui.row(
            &t!("SkeletalEditor.GraphProperties.EntryState"),
            vec![entry],
            cx,
        ));
        rows.push(ui.row(
            &t!("SkeletalEditor.GraphProperties.StartOver"),
            vec![again],
            cx,
        ));
        rows.push(ui.row(
            "",
            vec![self.open_button(
                "state-graph",
                t!("SkeletalEditor.GraphProperties.OpenPoseGraph").to_string(),
                &node.id,
                cx,
            )],
            cx,
        ));
        let mut out = vec![ui.heading(
            IconName::Square,
            name,
            t!("SkeletalEditor.GraphProperties.State").to_string(),
            vec![ui.trash(cx)],
            cx,
        )];
        out.extend(self.warnings(&node.id, cx));
        out.push(ui.section(
            t!("SkeletalEditor.GraphProperties.State").to_string(),
            None,
            rows,
            cx,
        ));
        let mut exits: Vec<AnyElement> = self
            .model
            .leaving(&node.id)
            .into_iter()
            .map(|t| {
                let to = self.model.node_name(self.model.graph(), &t.to);
                let rule = self.rule_text(&t.id);
                self.link_row(format!("exit-{}", t.id), to, rule, cx, move |e, _, cx| {
                    e.pick(&t.id, cx)
                })
            })
            .collect();
        if exits.is_empty() {
            exits.push(ui.note(
                t!("SkeletalEditor.GraphProperties.NothingLeavesThisStateDragIts").to_string(),
                cx,
            ));
        }
        out.push(ui.section(
            t!("SkeletalEditor.GraphProperties.LeavesTo").to_string(),
            None,
            exits,
            cx,
        ));
        out
    }

    /// A line that goes somewhere when clicked.
    fn link_row(
        &self,
        key: String,
        label: String,
        detail: String,
        cx: &mut Context<Self>,
        run: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        ui::h_flex()
            .id(SharedString::from(key))
            .w_full()
            .h(px(26.0))
            .gap_2()
            .px_1()
            .items_center()
            .rounded(theme.radius)
            .cursor_pointer()
            .hover(|s| s.bg(theme.secondary))
            .text_xs()
            .child(
                ui::Icon::new(IconName::ArrowRight)
                    .size(tokens::ICON_BUTTON)
                    .text_color(theme.muted_foreground),
            )
            .child(div().flex_1().min_w_0().truncate().child(label))
            .child(div().text_color(theme.muted_foreground).child(detail))
            .on_click(cx.listener(move |e, _, w, cx| {
                run(e, w, cx);
                cx.notify();
            }))
            .into_any_element()
    }

    fn open_asset_button(
        &self,
        key: &'static str,
        kind: &'static str,
        id: String,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        Button::new(key)
            .icon(IconName::OpenInWindow)
            .ghost()
            .xsmall()
            .tooltip(t!("SkeletalEditor.GraphProperties.Open").to_string())
            .on_click(cx.listener(move |e, _, w, cx| {
                if let Some(path) = ProjectRefIndex::new(&e.shell.root).locate_path(kind, &id) {
                    open_asset(path, w, cx);
                }
            }))
            .into_any_element()
    }

    // ---- parameters -------------------------------------------------------

    fn parameter_properties(
        &mut self,
        name: &str,
        ui: &Ui<Self>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(p) = self.model.asset().parameter(name).cloned() else {
            return self.graph_properties(ui, cx);
        };
        let old = name.to_string();
        let rename = ui.text(
            "parameter-name",
            name,
            &t!("SkeletalEditor.GraphProperties.Name"),
            move |e, v, w, cx| {
                edit(e, w, cx, |m| m.rename_parameter(&old, &v));
                if let Some(value) = e.values.remove(&old) {
                    let known = e.model.asset().parameter(v.trim()).is_some();
                    e.values.insert(
                        if known {
                            v.trim().to_string()
                        } else {
                            old.clone()
                        },
                        value,
                    );
                }
            },
            cx,
        );
        let set = name.to_string();
        let number = p.default.as_f64().unwrap_or(0.0) as f32;
        let [lo, hi] = self.range(name);
        let step = ((hi - lo) / 200.0).max(0.001);
        let start = match p.ty {
            ParamType::Bool => ui.switch(
                "parameter-default",
                p.default == json!(true),
                move |e, on, w, cx| {
                    edit(e, w, cx, |m| m.set_parameter_default(&set, json!(on)));
                },
            ),
            ParamType::Float => ui.number(
                "parameter-default",
                number,
                NUM.step(step),
                move |e, v, w, cx| {
                    edit(e, w, cx, |m| m.set_parameter_default(&set, json!(v)));
                },
                cx,
            ),
            ParamType::Int => ui.number(
                "parameter-default",
                number,
                NUM.step(0.05),
                move |e, v, w, cx| {
                    edit(e, w, cx, |m| {
                        m.set_parameter_default(&set, json!(v.round() as i64))
                    });
                },
                cx,
            ),
            ParamType::Vector => self.vector(
                "parameter-default",
                &p.default,
                ui,
                cx,
                move |e, v, w, cx| {
                    edit(e, w, cx, |m| m.set_parameter_default(&set, v));
                },
            ),
        };
        let mut rows = vec![
            ui.row(&t!("SkeletalEditor.GraphProperties.Name"), vec![rename], cx),
            ui.row(
                &t!("SkeletalEditor.GraphProperties.Default"),
                vec![start],
                cx,
            ),
        ];
        if matches!(p.ty, ParamType::Float | ParamType::Int) {
            let ends = [0, 1].map(|i| {
                let name = name.to_string();
                ui.number(
                    ["parameter-low", "parameter-high"][i],
                    [lo, hi][i],
                    NUM.step(step),
                    move |e, v, w, cx| {
                        let mut range = [lo, hi];
                        range[i] = v;
                        edit(e, w, cx, |m| m.set_parameter_range(&name, range));
                    },
                    cx,
                )
            });
            rows.push(ui.row(
                &t!("SkeletalEditor.GraphProperties.SliderRange"),
                ends.into(),
                cx,
            ));
        }
        if matches!(p.ty, ParamType::Float | ParamType::Bool) {
            let options: Vec<(Option<Motion>, &'static str)> = [
                (None, "SkeletalEditor.GraphProperties.Scripts"),
                (
                    Some(Motion::Speed),
                    "SkeletalEditor.GraphProperties.HowFastItMovesCmS",
                ),
                (
                    Some(Motion::Direction),
                    "SkeletalEditor.GraphProperties.WhichWayItMovesDegrees",
                ),
                (
                    Some(Motion::Crouching),
                    "SkeletalEditor.GraphProperties.WhetherItCrouches",
                ),
                (
                    Some(Motion::Swimming),
                    "SkeletalEditor.GraphProperties.WhetherItSwims",
                ),
                (
                    Some(Motion::Falling),
                    "SkeletalEditor.GraphProperties.WhetherItIsInTheAir",
                ),
            ]
            .into_iter()
            .filter(|(follows, _)| follows.is_none_or(|motion| motion.ty() == p.ty))
            .collect();
            let (name, now) = (name.to_string(), p.follows);
            let label = options.iter().find(|(follows, _)| *follows == now);
            let source = ui.choice(
                "parameter-follows",
                label.map_or_else(String::new, |(_, label)| t!(*label).to_string()),
                move |_, _| {
                    let item = |&(follows, label): &(Option<Motion>, &'static str)| {
                        let name = name.clone();
                        Item::new(t!(label).to_string(), move |e: &mut Self, w, cx| {
                            edit(e, w, cx, |m| {
                                m.set_parameter_follows(&name, follows);
                                Ok(())
                            });
                        })
                        .checked(follows == now)
                    };
                    options.iter().map(item).collect()
                },
                cx,
            );
            rows.push(ui.row(
                &t!("SkeletalEditor.GraphProperties.FilledBy"),
                vec![source],
                cx,
            ));
        }
        let about = name.to_string();
        let note = ui.text(
            "parameter-note",
            &p.description,
            &t!("SkeletalEditor.GraphProperties.WhatItMeans"),
            move |e, v, w, cx| {
                edit(e, w, cx, |m| {
                    m.set_parameter_note(&about, &v);
                    Ok(())
                });
            },
            cx,
        );
        rows.push(ui.row(&t!("SkeletalEditor.GraphProperties.Note"), vec![note], cx));
        let kind = match p.ty {
            ParamType::Bool => t!("SkeletalEditor.GraphProperties.ParameterOnOrOff").to_string(),
            ParamType::Float => t!("SkeletalEditor.GraphProperties.ParameterNumber").to_string(),
            ParamType::Int => t!("SkeletalEditor.GraphProperties.ParameterWholeNumber").to_string(),
            ParamType::Vector => t!("SkeletalEditor.GraphProperties.ParameterVector").to_string(),
        };
        let mut uses: Vec<AnyElement> = self
            .model
            .parameter_uses(name)
            .into_iter()
            .map(|(graph, node)| self.use_row(graph, node, cx))
            .collect();
        if uses.is_empty() {
            uses.push(ui.note(
                t!("SkeletalEditor.GraphProperties.NothingUsesItYet").to_string(),
                cx,
            ));
        }
        vec![
            ui.heading(
                IconName::Settings,
                name.to_string(),
                kind,
                vec![ui.trash(cx)],
                cx,
            ),
            ui.section(
                t!("SkeletalEditor.GraphProperties.Parameter").to_string(),
                None,
                rows,
                cx,
            ),
            ui.section(
                t!("SkeletalEditor.GraphProperties.UsedBy").to_string(),
                None,
                uses,
                cx,
            ),
        ]
    }

    /// Where a parameter is read. A rule leads to its arrow, not into its graph.
    fn use_row(&self, graph: GraphRef, node: String, cx: &mut Context<Self>) -> AnyElement {
        let asset = self.model.asset();
        let key = format!("use-{graph:?}-{node}");
        if let GraphRef::Sub(id) = &graph {
            let sub = asset.subgraph(id);
            let owner = self.model.owner_of(id);
            if let (Some(sub), Some((parent, arrow))) = (sub, owner) {
                if sub.kind == GraphKind::TransitionRule {
                    let text = SimpleRule::read(&sub.graph).map_or(sub.name.clone(), |r| r.text());
                    return self.link_row(
                        key,
                        text,
                        t!("SkeletalEditor.GraphProperties.Transition").to_string(),
                        cx,
                        move |e, w, cx| {
                            e.go(parent.clone(), w, cx);
                            e.pick(&arrow, cx);
                        },
                    );
                }
                return self.link_row(
                    key,
                    sub.name.clone(),
                    t!("SkeletalEditor.GraphProperties.Graph").to_string(),
                    cx,
                    move |e, w, cx| {
                        e.go(graph.clone(), w, cx);
                        e.pick(&node, cx);
                    },
                );
            }
        }
        self.link_row(
            key,
            t!("SkeletalEditor.GraphProperties.MainGraph").to_string(),
            String::new(),
            cx,
            move |e, w, cx| {
                e.go(graph.clone(), w, cx);
                e.pick(&node, cx);
            },
        )
    }

    fn vector(
        &self,
        key: &str,
        value: &Value,
        ui: &Ui<Self>,
        cx: &mut Context<Self>,
        set: impl Fn(&mut Self, Value, &mut Window, &mut Context<Self>) + Clone + 'static,
    ) -> AnyElement {
        let v =
            [0, 1, 2].map(|i: usize| value.get(i).and_then(Value::as_f64).unwrap_or(0.0) as f32);
        let parts = [0, 1, 2].map(|i| {
            let set = set.clone();
            ui.number(
                &format!("{key}-{i}"),
                v[i],
                NUM.axis(i),
                move |e, x, w, cx| {
                    let mut v = v;
                    v[i] = x;
                    set(e, json!(v), w, cx)
                },
                cx,
            )
        });
        ui::h_flex()
            .flex_1()
            .gap_1()
            .children(parts)
            .into_any_element()
    }

    // ---- other nodes ------------------------------------------------------

    fn node_properties(
        &mut self,
        node: &NodeInstance,
        ui: &Ui<Self>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(def) = node_def(&node.node_type) else {
            return self.graph_properties(ui, cx);
        };
        let last = node.node_type == self.model.graph_kind().terminal();
        let actions = if last { Vec::new() } else { vec![ui.trash(cx)] };
        let mut out = vec![ui.heading(IconName::Square, def.title, def.category, actions, cx)];
        out.extend(self.warnings(&node.id, cx));
        out.push(ui.note(def.doc, cx));
        let rows: Vec<AnyElement> = def
            .props
            .iter()
            .filter(|p| !matches!(p.kind, PropKind::BoneMask))
            .map(|p| self.property(node, p, ui, cx))
            .collect();
        if !rows.is_empty() {
            out.push(ui.section(
                t!("SkeletalEditor.GraphProperties.Node").to_string(),
                None,
                rows,
                cx,
            ));
        }
        if def
            .props
            .iter()
            .any(|p| matches!(p.kind, PropKind::BoneMask))
        {
            out.extend(self.mask_sections(node, ui, cx));
        }
        out
    }

    fn property(
        &self,
        node: &NodeInstance,
        p: &'static PropDef,
        ui: &Ui<Self>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label = sentence(p.name);
        let wires = &self.model.graph().connections;
        if wires
            .iter()
            .any(|c| c.target_node == node.id && c.target_pin == p.name)
        {
            let text = div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(t!("SkeletalEditor.GraphProperties.FromItsWire").to_string());
            return ui.row(&label, vec![text.into_any_element()], cx);
        }
        let (id, name) = (node.id.clone(), p.name);
        let value = node.properties.get(p.name).cloned().unwrap_or(Value::Null);
        let key = format!("prop-{}", p.name);
        let text = value.as_str().filter(|s| !s.is_empty()).map(str::to_string);
        let number = value.as_f64().unwrap_or(0.0) as f32;
        let control = match p.kind {
            PropKind::Float { min, max } if max - min <= 20.0 => ui.slider(
                &key,
                number,
                Num::range(min, max),
                move |e, v, w, cx| e.set(&id, name, json!(v), w, cx),
                cx,
            ),
            PropKind::Float { min, max } => ui.number(
                &key,
                number,
                Num::range(min, max).step(0.05),
                move |e, v, w, cx| e.set(&id, name, json!(v), w, cx),
                cx,
            ),
            PropKind::Int { min, max } => {
                let num = Num::range(min as f32, max as f32).step(0.05);
                ui.number(
                    &key,
                    number,
                    num,
                    move |e, v, w, cx| e.set(&id, name, json!(v.round() as i64), w, cx),
                    cx,
                )
            }
            PropKind::Bool => ui.switch(&key, value == json!(true), move |e, on, w, cx| {
                e.set(&id, name, json!(on), w, cx)
            }),
            PropKind::Enum(options) => {
                let now = text.unwrap_or_else(|| options[0].to_string());
                ui.choice(
                    &key,
                    sentence(&now),
                    move |_, _| {
                        options
                            .iter()
                            .map(|&option| {
                                let id = id.clone();
                                Item::new(sentence(option), move |e: &mut Self, w, cx| {
                                    e.set(&id, name, json!(option), w, cx)
                                })
                                .checked(option == now)
                            })
                            .collect()
                    },
                    cx,
                )
            }
            PropKind::Parameter(_) => self.pick_one(
                &key,
                text,
                t!("SkeletalEditor.GraphProperties.PickAParameter").to_string(),
                ui,
                cx,
                move |e, v, w, cx| e.set(&id, name, json!(v), w, cx),
                |e| {
                    e.model
                        .asset()
                        .parameters
                        .iter()
                        .map(|p| (p.name.clone(), p.name.clone()))
                        .collect()
                },
            ),
            PropKind::Bone => self.pick_one(
                &key,
                text,
                t!("SkeletalEditor.GraphProperties.PickABone").to_string(),
                ui,
                cx,
                move |e, v, w, cx| e.set(&id, name, json!(v), w, cx),
                |e| e.bones(),
            ),
            PropKind::Asset(kind) => {
                let skeleton = Studio::skeleton(self);
                let status = self
                    .shell
                    .status_of(kind, text.as_deref(), skeleton.as_deref());
                let open = text
                    .clone()
                    .map(|id| self.open_asset_button("prop-open", kind, id, cx));
                let pick = ui.reference(
                    &key,
                    kind,
                    skeleton,
                    text,
                    &status,
                    move |e, asset, w, cx| {
                        e.set(&id, name, json!(asset.unwrap_or_default()), w, cx)
                    },
                    cx,
                );
                return ui.row(
                    &label,
                    [Some(pick), open].into_iter().flatten().collect(),
                    cx,
                );
            }
            PropKind::SubGraph(_) => self.open_button(
                "prop-graph",
                t!("SkeletalEditor.GraphProperties.Open").to_string(),
                &node.id,
                cx,
            ),
            PropKind::Vector => self.vector(&key, &value, ui, cx, move |e, v, w, cx| {
                e.set(&id, name, v, w, cx)
            }),
            PropKind::BoneList | PropKind::NameList => {
                let list = value.as_array().map_or(&[][..], |a| &a[..]);
                let list: Vec<&str> = list.iter().filter_map(Value::as_str).collect();
                ui.text(
                    &key,
                    &list.join(", "),
                    &t!("SkeletalEditor.GraphProperties.NamesWithCommas"),
                    move |e, v, w, cx| {
                        let list: Vec<&str> = v
                            .split(',')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .collect();
                        e.set(&id, name, json!(list), w, cx)
                    },
                    cx,
                )
            }
            _ => ui.text(
                &key,
                text.as_deref().unwrap_or(""),
                &t!("SkeletalEditor.GraphProperties.None"),
                move |e, v, w, cx| e.set(&id, name, json!(v.trim()), w, cx),
                cx,
            ),
        };
        ui.row(&label, vec![control], cx)
    }

    #[allow(clippy::too_many_arguments)]
    fn pick_one(
        &self,
        key: &str,
        current: Option<String>,
        empty: String,
        ui: &Ui<Self>,
        cx: &mut Context<Self>,
        set: impl Fn(&mut Self, &str, &mut Window, &mut Context<Self>) + Clone + 'static,
        list: fn(&Self) -> Vec<(String, String)>,
    ) -> AnyElement {
        let known = list(self)
            .into_iter()
            .find(|o| Some(&o.0) == current.as_ref());
        let label = known.map(|o| o.1).or_else(|| current.clone());
        ui.choice(
            key,
            label.unwrap_or_else(|| empty.into()),
            move |e: &mut Self, _| {
                list(e)
                    .into_iter()
                    .map(|(value, label)| {
                        let (set, on) = (set.clone(), current.as_ref() == Some(&value));
                        Item::new(label, move |e: &mut Self, w, cx| set(e, &value, w, cx))
                            .checked(on)
                    })
                    .collect()
            },
            cx,
        )
    }

    // ---- the graph itself -------------------------------------------------

    fn graph_properties(&mut self, ui: &Ui<Self>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let a = self.model.asset();
        let title = a.name.clone();
        let name = ui.text(
            "graph-name",
            &a.name,
            &t!("SkeletalEditor.GraphProperties.Name"),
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
            "graph-skeleton",
            SkeletonAssetKind::KIND,
            None,
            skeleton,
            &status,
            |e, id, w, cx| {
                edit(e, w, cx, |m| {
                    m.doc
                        .apply(&t!("SkeletalEditor.GraphProperties.SetSkeleton"), |a| {
                            a.skeleton = id.as_deref().and_then(AssetRef::parse)
                        });
                    Ok(())
                });
                e.masks_changed();
            },
            cx,
        );
        vec![
            ui.heading(
                IconName::GitBranch,
                title,
                t!("SkeletalEditor.GraphProperties.AnimationGraph").to_string(),
                Vec::new(),
                cx,
            ),
            ui.section(
                t!("SkeletalEditor.GraphProperties.Graph").to_string(),
                None,
                vec![
                    ui.row(&t!("SkeletalEditor.GraphProperties.Name"), vec![name], cx),
                    ui.row(
                        &t!("SkeletalEditor.GraphProperties.Skeleton"),
                        vec![skeleton],
                        cx,
                    ),
                ],
                cx,
            ),
            ui.section(
                t!("SkeletalEditor.GraphProperties.NowPlaying").to_string(),
                None,
                vec![self.playing.clone().into_any_element()],
                cx,
            ),
            used_by(self, ui, cx),
        ]
    }
}
