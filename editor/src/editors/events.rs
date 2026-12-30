//! Events on a timeline: the lanes and properties Sequence and Montage share.

use gpui::*;
use rust_i18n::t;
use skeletal_assets::notifies::{AnimationNotify, NotifyTarget, NotifyValue};
use skeletal_assets::notify_schema::{AnimationNotifyState, NotifyFieldType, NotifyPayloadSchema};
use ui::button::{Button, ButtonVariants};
use ui::{IconName, Sizable};

use crate::anim_editors::notify_edit::{NotifyKind, NotifyView};
use crate::anim_editors::selection::AnimSelection;
use crate::anim_editors::sequence_model::event_kind;
use crate::studio::fields::{Item, Num, Ui, NUM};
use crate::studio::shell::{edit, Studio};
use crate::studio::surface::{Ev, HitKey, Painter, Pointer};
use ui::timeline::{bar, flag, LaneEv, Lanes, Row};

pub const NOTIFIES: u32 = 1;
pub const STATES: u32 = 2;
const LINE: f32 = 28.0;

/// An editor whose document has events.
pub trait Events: Studio {
    fn notifies(&self) -> &[AnimationNotify];
    fn states(&self) -> &[AnimationNotifyState];
    fn schemas(&self) -> &[NotifyPayloadSchema];
    fn event_selection(&self) -> &AnimSelection;
    fn select_event(&mut self, id: &str);
    fn lanes_ref(&self) -> &Lanes;
    /// Where the dragged event was when the drag began.
    fn grab(&mut self) -> &mut f32;
    fn change_events<R>(
        model: &mut Self::Model,
        label: &str,
        gesture: Option<&str>,
        edit: impl FnOnce(&mut NotifyView<'_>, f32) -> (bool, R),
    ) -> R;
    /// Times an event snaps to besides frames.
    fn snaps(&self) -> Vec<f32> {
        vec![self.shell().clock.t]
    }
}

/// Which line each stretch goes on so that none overlap, and how many lines.
pub fn stack(spans: &[(f32, f32)]) -> (Vec<usize>, usize) {
    let mut order: Vec<usize> = (0..spans.len()).collect();
    order.sort_by(|a, b| spans[*a].0.total_cmp(&spans[*b].0));
    let mut ends: Vec<f32> = Vec::new();
    let mut line = vec![0; spans.len()];
    for i in order {
        let (a, b) = spans[i];
        let free = ends.iter().position(|end| *end <= a + 0.5);
        let at = free.unwrap_or_else(|| {
            ends.push(0.0);
            ends.len() - 1
        });
        ends[at] = b;
        line[i] = at;
    }
    (line, ends.len().max(1))
}

fn placed<E: Events>(this: &E, l: &Lanes) -> ((Vec<usize>, usize), (Vec<usize>, usize)) {
    let flags: Vec<(f32, f32)> = this
        .notifies()
        .iter()
        .map(|n| {
            let x = l.x(n.time);
            (x, x + (n.name.len() as f32 * 6.8 + 16.0).min(130.0))
        })
        .collect();
    let bars: Vec<(f32, f32)> = this
        .states()
        .iter()
        .map(|s| (l.x(s.start), l.x(s.end)))
        .collect();
    (stack(&flags), stack(&bars))
}

pub fn rows<E: Events>(this: &E) -> [Row; 2] {
    let look = crate::studio::surface::hex;
    let ((_, flags), (_, bars)) = placed(this, this.lanes_ref());
    [
        Row::new(
            NOTIFIES,
            t!("SkeletalEditor.Events.Notifies").to_string(),
            LINE * flags as f32,
        )
        .color(look(0xeab308))
        .add(t!("SkeletalEditor.Events.AddANotifyAtThePlayhead").to_string()),
        Row::new(
            STATES,
            t!("SkeletalEditor.Events.NotifyStates").to_string(),
            LINE * bars as f32,
        )
        .color(look(0x22c55e))
        .add(t!("SkeletalEditor.Events.AddANotifyStateAtThe").to_string()),
    ]
}

/// Draw one of the two lanes. `false` if the row is the editor's own.
pub fn paint<E: Events>(this: &E, p: &mut Painter, l: &Lanes, row: u32, y: f32) -> bool {
    let picked = event_kind(this.event_selection()).map(|k| k.1);
    match row {
        NOTIFIES => {
            let ((lines, _), _) = placed(this, l);
            for (i, n) in this.notifies().iter().enumerate() {
                let key = HitKey::new("notify", i as u32, 0);
                let y = y + lines[i] as f32 * LINE;
                flag(p, key, l.x(n.time), y, LINE, &n.name, picked == Some(&n.id));
            }
            true
        }
        STATES => {
            let (_, (lines, _)) = placed(this, l);
            let green = p.look.green;
            for (i, s) in this.states().iter().enumerate() {
                let id = i as u32;
                let color = if s.disabled { p.look.dim } else { green };
                bar(
                    p,
                    HitKey::new("state", id, 0),
                    Some((
                        HitKey::new("state-from", id, 0),
                        HitKey::new("state-to", id, 0),
                    )),
                    l.x(s.start),
                    l.x(s.end),
                    y + lines[i] as f32 * LINE + 4.0,
                    LINE - 8.0,
                    &s.name,
                    color,
                    picked == Some(&s.id),
                );
            }
            true
        }
        _ => false,
    }
}

pub fn add<E: Events>(this: &mut E, state: bool, t: f32, window: &mut Window, cx: &mut Context<E>) {
    let mut made = None;
    edit(this, window, cx, |m| {
        let label = if state {
            t!("SkeletalEditor.Events.AddNotifyState").to_string()
        } else {
            t!("SkeletalEditor.Events.AddNotify").to_string()
        };
        made = Some(E::change_events(m, &label, None, |v, limit| {
            (
                true,
                match state {
                    true => v.add_state("NewState", t.min(limit - 0.1).max(0.0), t + 0.25, limit),
                    false => v.add_notify("NewNotify", t, limit),
                },
            )
        }));
        Ok(())
    });
    if let Some(id) = made {
        this.select_event(&id);
    }
}

/// Take a lane event meant for the two lanes.
pub fn lane_event<E: Events>(
    this: &mut E,
    ev: LaneEv,
    window: &mut Window,
    cx: &mut Context<E>,
) -> bool {
    let t = this.shell().clock.t;
    match ev {
        LaneEv::Add(row @ (NOTIFIES | STATES)) => add(this, row == STATES, t, window, cx),
        LaneEv::Double(row @ (NOTIFIES | STATES), t) => add(this, row == STATES, t, window, cx),
        _ => return false,
    }
    true
}

/// Clicks and drags on an event. `false` if the key is not one.
pub fn event<E: Events>(
    this: &mut E,
    key: HitKey,
    ev: Ev,
    e: Pointer,
    window: &mut Window,
    cx: &mut Context<E>,
) -> bool {
    let i = key.a as usize;
    let found = match key.kind {
        "notify" => this
            .notifies()
            .get(i)
            .map(|n| (n.id.clone(), n.time, n.time)),
        "state" | "state-from" | "state-to" => {
            this.states().get(i).map(|s| (s.id.clone(), s.start, s.end))
        }
        _ => return false,
    };
    let Some((id, start, end)) = found else {
        return true;
    };
    match ev {
        Ev::Down => this.select_event(&id),
        Ev::Drag => {
            if e.first {
                *this.grab() = if key.kind == "state-to" { end } else { start };
            }
            let from = *this.grab();
            let snaps = this.snaps();
            let l = this.lanes_ref();
            let to = l.snapped(from + (e.at.0 - e.start.0) / l.pps, &snaps);
            edit(this, window, cx, |m| {
                match key.kind {
                    "notify" | "state" => E::change_events(
                        m,
                        &t!("SkeletalEditor.Events.MoveEvent"),
                        Some("event"),
                        |v, limit| (v.move_to(&id, to, limit), ()),
                    ),
                    side => {
                        let (a, b) = match side {
                            "state-from" => (Some(to), None),
                            _ => (None, Some(to)),
                        };
                        E::change_events(
                            m,
                            &t!("SkeletalEditor.Events.ResizeState"),
                            Some("event"),
                            |v, limit| (v.resize_state(&id, a, b, limit), ()),
                        )
                    }
                }
                Ok(())
            });
        }
        _ => {}
    }
    true
}

fn change<E: Events>(
    this: &mut E,
    label: &str,
    gesture: Option<&'static str>,
    window: &mut Window,
    cx: &mut Context<E>,
    run: impl FnOnce(&mut NotifyView<'_>, f32) -> Result<bool, String>,
) {
    edit(this, window, cx, |m| {
        E::change_events(m, label, gesture, |v, limit| match run(v, limit) {
            Ok(changed) => (changed, Ok(())),
            Err(error) => (false, Err(error)),
        })
    });
}

fn of_type(ty: NotifyFieldType) -> NotifyValue {
    match ty {
        NotifyFieldType::Bool => NotifyValue::Bool(true),
        NotifyFieldType::Int => NotifyValue::Int(0),
        NotifyFieldType::Float => NotifyValue::Float(1.0),
        NotifyFieldType::String => NotifyValue::String(String::new()),
    }
}

const TYPES: [(&str, NotifyFieldType); 4] = [
    ("SkeletalEditor.Events.Number", NotifyFieldType::Float),
    ("SkeletalEditor.Events.WholeNumber", NotifyFieldType::Int),
    ("SkeletalEditor.Events.YesOrNo", NotifyFieldType::Bool),
    ("SkeletalEditor.Events.Text", NotifyFieldType::String),
];

/// Properties of the selected event.
pub fn properties<E: Events>(this: &E, ui: &Ui<E>, cx: &mut Context<E>) -> Option<Vec<AnyElement>> {
    let (kind, id) = event_kind(this.event_selection())?;
    let id = id.to_string();
    let limit = this.span().0;
    let notify = this.notifies().iter().find(|n| n.id == id);
    let state = this.states().iter().find(|s| s.id == id);
    let (name, target, schema, fields) = match (notify, state) {
        (Some(n), _) => (&n.name, &n.target, &n.schema, &n.fields),
        (_, Some(s)) => (&s.name, &s.target, &s.schema, &s.fields),
        _ => return None,
    };
    let is_state = kind == NotifyKind::State;
    let mut out = vec![ui.heading(
        if is_state {
            IconName::Component
        } else {
            IconName::Bookmark
        },
        name.clone(),
        if is_state {
            t!("SkeletalEditor.Events.NotifyState").to_string()
        } else {
            t!("SkeletalEditor.Events.Notify").to_string()
        },
        vec![Button::new("event-delete")
            .icon(IconName::Trash)
            .ghost()
            .xsmall()
            .tooltip(t!("SkeletalEditor.Events.DeleteDel").to_string())
            .on_click(cx.listener(|this, _, window, cx| {
                this.delete(window, cx);
                cx.notify();
            }))
            .into_any_element()],
        cx,
    )];

    let seconds = Num::range(0.0, limit).step(0.005).unit("s");
    let who = id.clone();
    let rename = ui.text(
        "event-name",
        name,
        &t!("SkeletalEditor.Events.Name"),
        move |e, v, w, cx| {
            change(
                e,
                &t!("SkeletalEditor.Events.RenameEvent"),
                None,
                w,
                cx,
                |view, _| Ok(view.rename(&who, &v)),
            );
        },
        cx,
    );
    let mut rows = vec![ui.row(&t!("SkeletalEditor.Events.Name"), vec![rename], cx)];
    if let Some(s) = state {
        for (label, value, first) in [
            ("SkeletalEditor.Events.Start", s.start, true),
            ("SkeletalEditor.Events.End", s.end, false),
        ] {
            let who = id.clone();
            let field = ui.number(
                label,
                value,
                seconds,
                move |e, v, w, cx| {
                    let (a, b) = if first {
                        (Some(v), None)
                    } else {
                        (None, Some(v))
                    };
                    change(
                        e,
                        &t!("SkeletalEditor.Events.ResizeState"),
                        Some("event"),
                        w,
                        cx,
                        |view, limit| Ok(view.resize_state(&who, a, b, limit)),
                    );
                },
                cx,
            );
            rows.push(ui.row(&t!(label), vec![field], cx));
        }
    } else if let Some(n) = notify {
        let who = id.clone();
        let field = ui.number(
            "event-time",
            n.time,
            seconds,
            move |e, v, w, cx| {
                change(
                    e,
                    &t!("SkeletalEditor.Events.MoveEvent"),
                    Some("event"),
                    w,
                    cx,
                    |view, limit| Ok(view.move_to(&who, v, limit)),
                );
            },
            cx,
        );
        rows.push(ui.row(&t!("SkeletalEditor.Events.Time"), vec![field], cx));
    }
    let variable = match target {
        NotifyTarget::Self_ => None,
        NotifyTarget::ClassVariable(v) => Some(v.clone()),
    };
    let who = id.clone();
    let current = if variable.is_some() {
        t!("SkeletalEditor.Events.AClassVariable").to_string()
    } else {
        t!("SkeletalEditor.Events.ThisCharacter").to_string()
    };
    let sent = ui.choice(
        "event-target",
        current,
        move |e, _| {
            let to_self = event_target(e, &who);
            [
                ("SkeletalEditor.Events.ThisCharacter", true),
                ("SkeletalEditor.Events.AClassVariable", false),
            ]
            .into_iter()
            .map(|(label, me)| {
                let who = who.clone();
                Item::new(t!(label).to_string(), move |e, w, cx| {
                    let target = match me {
                        true => NotifyTarget::Self_,
                        false => NotifyTarget::ClassVariable("Target".into()),
                    };
                    change(
                        e,
                        &t!("SkeletalEditor.Events.SetEventTarget"),
                        None,
                        w,
                        cx,
                        |v, _| v.set_target(&who, target),
                    );
                })
                .checked(me == to_self)
            })
            .collect()
        },
        cx,
    );
    rows.push(ui.row(&t!("SkeletalEditor.Events.SentTo"), vec![sent], cx));
    if let Some(variable) = variable {
        let who = id.clone();
        let field = ui.text(
            "event-variable",
            &variable,
            &t!("SkeletalEditor.Events.Variable"),
            move |e, v, w, cx| {
                let target = NotifyTarget::ClassVariable(v);
                change(
                    e,
                    &t!("SkeletalEditor.Events.SetEventTarget"),
                    None,
                    w,
                    cx,
                    |view, _| view.set_target(&who, target),
                );
            },
            cx,
        );
        rows.push(ui.row(&t!("SkeletalEditor.Events.Variable"), vec![field], cx));
    }
    if let Some(s) = state {
        let who = id.clone();
        let on = ui.switch("state-on", !s.disabled, move |e, v, w, cx| {
            change(
                e,
                &t!("SkeletalEditor.Events.ToggleNotifyState"),
                None,
                w,
                cx,
                |view, _| Ok(view.set_disabled(&who, !v)),
            );
        });
        rows.push(ui.row(&t!("SkeletalEditor.Events.Active"), vec![on], cx));
        let who = id.clone();
        let every = Num {
            min: 0.0,
            max: 60.0,
            step: 0.01,
            unit: "s",
            axis: None,
        };
        let tick = ui.number(
            "state-tick",
            s.tick_interval.unwrap_or(0.0),
            every,
            move |e, v, w, cx| {
                let interval = (v > 0.0).then_some(v);
                change(
                    e,
                    &t!("SkeletalEditor.Events.SetTickInterval"),
                    Some("tick"),
                    w,
                    cx,
                    |view, _| view.set_tick_interval(&who, interval),
                );
            },
            cx,
        );
        rows.push(ui.row(&t!("SkeletalEditor.Events.TickEvery"), vec![tick], cx));
        if s.tick_interval.is_none() {
            rows.push(ui.note(
                t!("SkeletalEditor.Events.ZeroTicksOnEveryUpdate").to_string(),
                cx,
            ));
        }
    }
    out.push(ui.section(
        t!("SkeletalEditor.Events.Event").to_string(),
        None,
        rows,
        cx,
    ));
    out.push(ui.section(
        t!("SkeletalEditor.Events.Payload").to_string(),
        None,
        payload(this, ui, &id, schema.as_deref(), fields, cx),
        cx,
    ));
    out.push(ui.note(
        t!("SkeletalEditor.Events.FiresAsABlueprintEventOn").to_string(),
        cx,
    ));
    Some(out)
}

fn event_target<E: Events>(this: &E, id: &str) -> bool {
    let n = this
        .notifies()
        .iter()
        .find(|n| n.id == id)
        .map(|n| &n.target);
    let s = this.states().iter().find(|s| s.id == id).map(|s| &s.target);
    n.or(s).is_none_or(NotifyTarget::is_self)
}

fn payload<E: Events>(
    this: &E,
    ui: &Ui<E>,
    id: &str,
    schema: Option<&str>,
    fields: &[skeletal_assets::notifies::NotifyField],
    cx: &mut Context<E>,
) -> Vec<AnyElement> {
    let bound = schema.and_then(|s| this.schemas().iter().find(|d| d.id == s));
    let (who, current) = (id.to_string(), schema.map(str::to_string));
    let pick = ui.choice(
        "event-schema",
        bound.map_or(t!("SkeletalEditor.Events.OwnFields").to_string(), |s| {
            s.name.clone()
        }),
        move |e, _| {
            let mut list: Vec<(String, Option<String>)> =
                vec![(t!("SkeletalEditor.Events.OwnFields").to_string(), None)];
            list.extend(
                e.schemas()
                    .iter()
                    .map(|s| (s.name.clone(), Some(s.id.clone()))),
            );
            let mut items: Vec<Item<E>> = list
                .into_iter()
                .map(|(label, to)| {
                    let (who, on) = (who.clone(), to == current);
                    Item::new(label, move |e, w, cx| {
                        let to = to.clone();
                        change(
                            e,
                            &t!("SkeletalEditor.Events.SetPayload"),
                            None,
                            w,
                            cx,
                            |v, _| v.set_schema(&who, to.as_deref()),
                        );
                    })
                    .checked(on)
                })
                .collect();
            let who = who.clone();
            items.push(
                Item::new(
                    t!("SkeletalEditor.Events.ShareTheseFields").to_string(),
                    move |e, w, cx| {
                        change(
                            e,
                            &t!("SkeletalEditor.Events.SharePayload"),
                            None,
                            w,
                            cx,
                            |v, _| {
                                let own: Vec<_> = v.fields(&who).unwrap_or_default().to_vec();
                                let name = (1..)
                                    .map(|i| format!("Payload{i}"))
                                    .find(|n| v.schemas.iter().all(|s| &s.name != n))
                                    .unwrap_or_default();
                                let made = v.add_schema(&name)?;
                                for f in own {
                                    v.add_schema_field(
                                        &made,
                                        &f.name,
                                        NotifyFieldType::of(&f.value),
                                        false,
                                    )?;
                                    v.set_schema_default(&made, &f.name, Some(f.value))?;
                                }
                                v.set_schema(&who, Some(&made))
                            },
                        );
                    },
                )
                .icon(IconName::Plus)
                .detail(t!("SkeletalEditor.Events.OtherEventsCanUseThemToo").to_string()),
            );
            items
        },
        cx,
    );
    let mut rows = vec![ui.row(&t!("SkeletalEditor.Events.Fields"), vec![pick], cx)];
    if let Some(s) = bound {
        let owner = s.id.clone();
        let name = ui.text(
            "schema-name",
            &s.name,
            &t!("SkeletalEditor.Events.Name"),
            move |e, v, w, cx| {
                change(
                    e,
                    &t!("SkeletalEditor.Events.RenamePayload"),
                    None,
                    w,
                    cx,
                    |view, _| {
                        if v.trim().is_empty()
                            || view.schemas.iter().any(|s| s.name == v && s.id != owner)
                        {
                            return Err(
                                t!("SkeletalEditor.Events.PayloadNamesMustBeUnique").to_string()
                            );
                        }
                        let schema = view.schemas.iter_mut().find(|s| s.id == owner);
                        schema
                            .map(|s| s.name = v)
                            .ok_or(t!("SkeletalEditor.Events.ThePayloadIsGone").to_string())?;
                        Ok(true)
                    },
                );
            },
            cx,
        );
        rows.push(ui.row(&t!("SkeletalEditor.Events.SharedAs"), vec![name], cx));
    }
    for f in fields {
        let (who, name) = (id.to_string(), f.name.clone());
        let key = format!("payload-{name}");
        let set = move |e: &mut E, value: NotifyValue, w: &mut Window, cx: &mut Context<E>| {
            change(
                e,
                &t!("SkeletalEditor.Events.EditPayload"),
                Some("payload"),
                w,
                cx,
                |v, _| v.set_field(&who, &name, value),
            );
        };
        let field = match &f.value {
            NotifyValue::Bool(v) => ui.switch(&key, *v, move |e, v, w, cx| {
                set(e, NotifyValue::Bool(v), w, cx)
            }),
            NotifyValue::Int(v) => ui.number(
                &key,
                *v as f32,
                NUM.step(1.0),
                move |e, v, w, cx| set(e, NotifyValue::Int(v.round() as i64), w, cx),
                cx,
            ),
            NotifyValue::Float(v) => ui.number(
                &key,
                *v as f32,
                NUM.step(0.05),
                move |e, v, w, cx| set(e, NotifyValue::Float(v as f64), w, cx),
                cx,
            ),
            NotifyValue::String(v) => ui.text(
                &key,
                v,
                &t!("SkeletalEditor.Events.Text"),
                move |e, v, w, cx| set(e, NotifyValue::String(v), w, cx),
                cx,
            ),
        };
        let (who, name, owner) = (id.to_string(), f.name.clone(), schema.map(str::to_string));
        let remove = Button::new(SharedString::from(format!("drop-{key}")))
            .icon(IconName::Close)
            .ghost()
            .xsmall()
            .tooltip(t!("SkeletalEditor.Events.RemoveThisField").to_string())
            .on_click(cx.listener(move |e, _, w, cx| {
                change(
                    e,
                    &t!("SkeletalEditor.Events.RemovePayloadField"),
                    None,
                    w,
                    cx,
                    |v, _| {
                        if let Some(owner) = &owner {
                            v.remove_schema_field(owner, &name)?;
                        }
                        Ok(v.remove_field(&who, &name))
                    },
                );
            }));
        rows.push(ui.row(&f.name, vec![field, remove.into_any_element()], cx));
    }
    let (who, owner) = (id.to_string(), schema.map(str::to_string));
    rows.push(ui.choice(
        "payload-add",
        t!("SkeletalEditor.Events.AddField").to_string(),
        move |_, _| {
            TYPES
                .into_iter()
                .map(|(label, ty)| {
                    let (who, owner) = (who.clone(), owner.clone());
                    Item::new(t!(label).to_string(), move |e, w, cx| {
                        change(
                            e,
                            &t!("SkeletalEditor.Events.AddPayloadField"),
                            None,
                            w,
                            cx,
                            |v, _| {
                                let taken: Vec<String> = v
                                    .fields(&who)
                                    .unwrap_or_default()
                                    .iter()
                                    .map(|f| f.name.clone())
                                    .collect();
                                let name = (1..)
                                    .map(|i| {
                                        if i == 1 {
                                            "value".into()
                                        } else {
                                            format!("value{i}")
                                        }
                                    })
                                    .find(|n| !taken.contains(n))
                                    .unwrap_or_default();
                                if let Some(owner) = &owner {
                                    v.add_schema_field(owner, &name, ty, false)?;
                                }
                                v.set_field(&who, &name, of_type(ty))
                            },
                        );
                    })
                })
                .collect()
        },
        cx,
    ));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui::*` brings its own `test`.
    use core::prelude::v1::test;

    #[test]
    fn overlapping_events_go_on_lines_of_their_own() {
        let (line, count) = stack(&[(0.0, 50.0), (40.0, 90.0), (60.0, 100.0)]);
        assert_eq!((line, count), (vec![0, 1, 0], 2));
        assert_eq!(stack(&[]).1, 1);
    }
}
