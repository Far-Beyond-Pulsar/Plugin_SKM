//! Transition rules simple enough to say in one line ("Speed > 5"), read from
//! and written as ordinary rule graphs. Any other rule stays a graph.

use graphy_blueprint::{GraphDescription, NodeInstance};
use serde_json::{json, Value};

use super::catalogue::{GraphKind, ParamType};
use super::{data_connection, instantiate_node};

/// What a rule looks at.
#[derive(Clone, Debug, PartialEq)]
pub enum RuleSource {
    Parameter(String),
    /// Seconds in the state the transition leaves.
    StateTime,
    /// Seconds left of that state's clip.
    TimeLeft,
    /// Whether that state's clip reached its end.
    Finished,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SimpleRule {
    /// A number against a constant; `op` is one of the Compare node's.
    Compare {
        source: RuleSource,
        op: String,
        value: f32,
    },
    Flag {
        source: RuleSource,
        on: bool,
    },
}

/// The Compare node's operators with how they read.
pub const COMPARISONS: [(&str, &str, &str); 6] = [
    ("gt", ">", "above"),
    ("ge", "\u{2265}", "at least"),
    ("lt", "<", "below"),
    ("le", "\u{2264}", "at most"),
    ("eq", "=", "equal to"),
    ("ne", "\u{2260}", "not"),
];

/// The node wired into `pin` of `node`.
fn into<'a>(graph: &'a GraphDescription, node: &str, pin: &str) -> Option<&'a NodeInstance> {
    let wire = graph
        .connections
        .iter()
        .find(|c| c.target_node == node && c.target_pin == pin)?;
    graph.nodes.get(&wire.source_node)
}

fn source(node: &NodeInstance) -> Option<RuleSource> {
    match node.node_type.as_str() {
        "anim.get_parameter" => {
            let name = node.properties.get("parameter")?.as_str()?;
            (!name.is_empty()).then(|| RuleSource::Parameter(name.to_string()))
        }
        "rule.state_time" => Some(RuleSource::StateTime),
        "rule.time_remaining" => Some(RuleSource::TimeLeft),
        "rule.state_complete" => Some(RuleSource::Finished),
        _ => None,
    }
}

/// Whether nothing decides this rule yet.
pub fn is_empty(graph: &GraphDescription) -> bool {
    let end = GraphKind::TransitionRule.terminal();
    !graph
        .nodes
        .values()
        .any(|n| n.node_type == end && into(graph, &n.id, "can_enter").is_some())
}

impl SimpleRule {
    /// The rule `graph` states, or `None` if it takes more than one line.
    pub fn read(graph: &GraphDescription) -> Option<Self> {
        let end = GraphKind::TransitionRule.terminal();
        let result = graph.nodes.values().find(|n| n.node_type == end)?;
        let mut used = 2;
        let first = into(graph, &result.id, "can_enter")?;
        let rule = match first.node_type.as_str() {
            "math.compare" => {
                let mut left = into(graph, &first.id, "a")?;
                used += 1;
                if left.node_type == "math.int_to_float" {
                    left = into(graph, &left.id, "value")?;
                    used += 1;
                }
                if into(graph, &first.id, "b").is_some() {
                    return None;
                }
                let get = |key: &str| first.properties.get(key);
                Self::Compare {
                    source: source(left)?,
                    op: get("op").and_then(Value::as_str).unwrap_or("gt").into(),
                    value: get("b").and_then(Value::as_f64).unwrap_or(0.0) as f32,
                }
            }
            "logic.not" => {
                used += 1;
                Self::Flag {
                    source: source(into(graph, &first.id, "value")?)?,
                    on: false,
                }
            }
            _ => Self::Flag {
                source: source(first)?,
                on: true,
            },
        };
        (graph.nodes.len() == used).then_some(rule)
    }

    /// The rule as a graph. `param` gives a parameter's type.
    pub fn write(
        &self,
        param: &dyn Fn(&str) -> Option<ParamType>,
    ) -> Result<GraphDescription, String> {
        let mut graph = GraphDescription::new(&self.text());
        let mut x = 0.0;
        // Each node is wired to the one before it.
        let mut last: Option<(&str, &str)> = None;
        let mut add = |id: &'static str,
                       ty: &str,
                       pins: (&'static str, &'static str),
                       set: &[(&str, Value)]|
         -> Result<(), String> {
            let mut node = instantiate_node(id, ty, (x, 0.0), param).ok_or("unknown node type")?;
            for (key, value) in set {
                node.properties.insert(key.to_string(), value.clone());
            }
            super::refresh_node_pins(&mut node, param);
            graph.add_node(node)?;
            if let Some((from, pin)) = last {
                graph.add_connection(data_connection(from, pin, id, pins.0))?;
            }
            last = Some((id, pins.1));
            x += 240.0;
            Ok(())
        };
        let (Self::Compare { source, .. } | Self::Flag { source, .. }) = self;
        match source {
            RuleSource::Parameter(name) => add(
                "source",
                "anim.get_parameter",
                ("", "value"),
                &[("parameter", json!(name))],
            )?,
            RuleSource::StateTime => add("source", "rule.state_time", ("", "seconds"), &[])?,
            RuleSource::TimeLeft => add("source", "rule.time_remaining", ("", "seconds"), &[])?,
            RuleSource::Finished => add("source", "rule.state_complete", ("", "complete"), &[])?,
        }
        match self {
            Self::Compare { source, op, value } => {
                if let RuleSource::Parameter(name) = source {
                    if param(name) == Some(ParamType::Int) {
                        add("number", "math.int_to_float", ("value", "result"), &[])?;
                    }
                }
                let set = [("op", json!(op)), ("b", json!(value))];
                add("compare", "math.compare", ("a", "result"), &set)?;
            }
            Self::Flag { on: false, .. } => add("not", "logic.not", ("value", "result"), &[])?,
            Self::Flag { .. } => {}
        }
        let end = GraphKind::TransitionRule.terminal();
        add("result", end, ("can_enter", ""), &[])?;
        Ok(graph)
    }

    /// How the rule reads on an arrow.
    pub fn text(&self) -> String {
        let name = |s: &RuleSource| match s {
            RuleSource::Parameter(name) => name.clone(),
            RuleSource::StateTime => "Time in state".into(),
            RuleSource::TimeLeft => "Time left".into(),
            RuleSource::Finished => "Clip finished".into(),
        };
        match self {
            Self::Compare { source, op, value } => {
                let sign = COMPARISONS.iter().find(|c| c.0 == op).map_or("?", |c| c.1);
                let value = (value * 1000.0).round() / 1000.0;
                format!("{} {sign} {value}", name(source))
            }
            Self::Flag { source, on: true } => name(source),
            Self::Flag { source, .. } => format!("Not {}", name(source)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn types(name: &str) -> Option<ParamType> {
        match name {
            "Speed" => Some(ParamType::Float),
            "Combo" => Some(ParamType::Int),
            "Falling" => Some(ParamType::Bool),
            _ => None,
        }
    }

    #[test]
    fn a_one_line_rule_survives_being_a_graph() {
        let param = |n: &str| RuleSource::Parameter(n.into());
        let compare = |source, op: &str, value| SimpleRule::Compare {
            source,
            op: op.into(),
            value,
        };
        let flag = |source, on| SimpleRule::Flag { source, on };
        for (rule, text) in [
            (compare(param("Speed"), "gt", 5.0), "Speed > 5"),
            (compare(param("Combo"), "ge", 2.0), "Combo \u{2265} 2"),
            (
                compare(RuleSource::StateTime, "gt", 0.25),
                "Time in state > 0.25",
            ),
            (compare(RuleSource::TimeLeft, "lt", 0.2), "Time left < 0.2"),
            (flag(param("Falling"), true), "Falling"),
            (flag(param("Falling"), false), "Not Falling"),
            (flag(RuleSource::Finished, true), "Clip finished"),
        ] {
            let graph = rule.write(&types).expect("writes");
            assert_eq!(SimpleRule::read(&graph).as_ref(), Some(&rule));
            assert_eq!(rule.text(), text);
            assert!(!is_empty(&graph));
        }
    }

    #[test]
    fn a_rule_with_more_in_it_stays_a_graph() {
        let rule = SimpleRule::Flag {
            source: RuleSource::Finished,
            on: true,
        };
        let mut graph = rule.write(&types).unwrap();
        let extra = instantiate_node("extra", "rule.state_time", (0.0, 90.0), &types).unwrap();
        graph.add_node(extra).unwrap();
        assert_eq!(SimpleRule::read(&graph), None);
    }
}
