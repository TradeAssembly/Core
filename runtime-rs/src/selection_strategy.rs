//! Explicit selected-subject strategy templates. Calculation remains in plugins.
use crate::{
    data_pipeline::*,
    data_strategy::{Comparison, DataStrategy, Operand, Rule, Sample},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const CONFIG_KEY: &str = "tradeassembly.selection_strategy";
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SelectorRef {
    pub market_requirement_ref: String,
    pub selector_ref: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ContextTemplate {
    Subject {
        interval_ms: Option<u64>,
    },
    Selected {
        selection_ref: String,
        interval_ms: Option<u64>,
    },
    Literal {
        context: DataContext,
    },
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NodeTemplate {
    pub graph_node_id: String,
    pub parameters: Value,
    pub context: ContextTemplate,
    pub input_contexts: BTreeMap<String, ContextTemplate>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum InstrumentRef {
    Subject,
    Literal { instrument_id: String },
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum OperandTemplate {
    Output {
        node: String,
        port: String,
        instrument: InstrumentRef,
        sample: Sample,
    },
    Number {
        value: f64,
    },
    Boolean {
        value: bool,
    },
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RuleTemplate {
    Compare {
        left: OperandTemplate,
        op: Comparison,
        right: OperandTemplate,
    },
    IsTrue {
        value: OperandTemplate,
    },
    All {
        rules: Vec<RuleTemplate>,
    },
    Any {
        rules: Vec<RuleTemplate>,
    },
    Not {
        rule: Box<RuleTemplate>,
    },
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SelectionStrategy {
    pub schema_version: String,
    pub selections: BTreeMap<String, SelectorRef>,
    pub trade_selection_ref: String,
    pub nodes: Vec<NodeTemplate>,
    pub bindings: Vec<PortBinding>,
    pub entry: RuleTemplate,
    pub exit: RuleTemplate,
}
/// Lift one fixed-instrument program without changing any calculation context or rule.
/// The caller must bind its instrument to an exact published static selector.
pub(crate) fn fixed_program(
    program: &DataStrategy,
    binding: SelectorRef,
) -> Result<SelectionStrategy, String> {
    if program.version != 1 || program.trade_instruments.len() != 1 {
        return Err("selection_strategy_fixed_program_unsupported".into());
    }
    fn operand(value: &Operand) -> OperandTemplate {
        match value {
            Operand::Output {
                node,
                port,
                instrument,
                sample,
            } => OperandTemplate::Output {
                node: node.clone(),
                port: port.clone(),
                instrument: InstrumentRef::Literal {
                    instrument_id: instrument.clone(),
                },
                sample: sample.clone(),
            },
            Operand::Number { value } => OperandTemplate::Number { value: *value },
            Operand::Boolean { value } => OperandTemplate::Boolean { value: *value },
        }
    }
    fn rule(value: &Rule, depth: usize) -> Result<RuleTemplate, String> {
        if depth > 8 {
            return Err("selection_strategy_rule_limit".into());
        }
        Ok(match value {
            Rule::Compare { left, op, right } => RuleTemplate::Compare {
                left: operand(left),
                op: op.clone(),
                right: operand(right),
            },
            Rule::IsTrue { value } => RuleTemplate::IsTrue {
                value: operand(value),
            },
            Rule::All { rules } => RuleTemplate::All {
                rules: rules
                    .iter()
                    .map(|v| rule(v, depth + 1))
                    .collect::<Result<_, _>>()?,
            },
            Rule::Any { rules } => RuleTemplate::Any {
                rules: rules
                    .iter()
                    .map(|v| rule(v, depth + 1))
                    .collect::<Result<_, _>>()?,
            },
            Rule::Not { rule: r } => RuleTemplate::Not {
                rule: Box::new(rule(r, depth + 1)?),
            },
        })
    }
    let template = SelectionStrategy {
        schema_version: "tradeassembly.selection_strategy.v1".into(),
        selections: BTreeMap::from([("fixed".into(), binding)]),
        trade_selection_ref: "fixed".into(),
        nodes: program
            .nodes
            .iter()
            .map(|node| NodeTemplate {
                graph_node_id: node.graph_node_id.clone(),
                parameters: node.parameters.clone(),
                context: ContextTemplate::Literal {
                    context: node.context.clone(),
                },
                input_contexts: node
                    .input_contexts
                    .iter()
                    .map(|(key, context)| {
                        (
                            key.clone(),
                            ContextTemplate::Literal {
                                context: context.clone(),
                            },
                        )
                    })
                    .collect(),
            })
            .collect(),
        bindings: program.bindings.clone(),
        entry: rule(&program.entry, 0)?,
        exit: rule(&program.exit, 0)?,
    };
    let selected = BTreeMap::from([("fixed".into(), program.trade_instruments.clone())]);
    if template.resolve(&selected, &program.trade_instruments[0].instrument_id)? != *program {
        return Err("selection_strategy_fixed_program_changed".into());
    }
    Ok(template)
}
fn operand(t: &OperandTemplate, subject: &str) -> Operand {
    match t {
        OperandTemplate::Output {
            node,
            port,
            instrument,
            sample,
        } => Operand::Output {
            node: node.clone(),
            port: port.clone(),
            instrument: match instrument {
                InstrumentRef::Subject => subject.into(),
                InstrumentRef::Literal { instrument_id } => instrument_id.clone(),
            },
            sample: sample.clone(),
        },
        OperandTemplate::Number { value } => Operand::Number { value: *value },
        OperandTemplate::Boolean { value } => Operand::Boolean { value: *value },
    }
}
fn rule(t: &RuleTemplate, subject: &str, depth: usize, count: &mut usize) -> Result<Rule, String> {
    *count += 1;
    if depth > 8 || *count > 64 {
        return Err("selection_strategy_rule_limit".into());
    }
    Ok(match t {
        RuleTemplate::Compare { left, op, right } => Rule::Compare {
            left: operand(left, subject),
            op: op.clone(),
            right: operand(right, subject),
        },
        RuleTemplate::IsTrue { value } => Rule::IsTrue {
            value: operand(value, subject),
        },
        RuleTemplate::All { rules } => Rule::All {
            rules: rules
                .iter()
                .map(|r| rule(r, subject, depth + 1, count))
                .collect::<Result<_, _>>()?,
        },
        RuleTemplate::Any { rules } => Rule::Any {
            rules: rules
                .iter()
                .map(|r| rule(r, subject, depth + 1, count))
                .collect::<Result<_, _>>()?,
        },
        RuleTemplate::Not { rule: r } => Rule::Not {
            rule: Box::new(rule(r, subject, depth + 1, count)?),
        },
    })
}
impl SelectionStrategy {
    pub fn resolve(
        &self,
        selected: &BTreeMap<String, Vec<InstrumentContext>>,
        subject: &str,
    ) -> Result<DataStrategy, String> {
        if self.schema_version != "tradeassembly.selection_strategy.v1"
            || self.selections.is_empty()
            || self.selections.len() > 16
            || self.nodes.is_empty()
            || self.nodes.len() > 32
            || selected.keys().ne(self.selections.keys())
        {
            return Err("selection_strategy_invalid".into());
        }
        let subject = selected
            .get(&self.trade_selection_ref)
            .and_then(|s| s.iter().find(|s| s.instrument_id == subject))
            .ok_or("selection_strategy_subject_not_selected")?
            .clone();
        self.resolve_subject(selected, &subject, false)
    }
    /// Host-only managed subject resolution. Explicit Selected contexts retain
    /// their current members; only the admission membership check is omitted.
    pub(crate) fn resolve_managed(
        &self,
        selected: &BTreeMap<String, Vec<InstrumentContext>>,
        subject: &InstrumentContext,
    ) -> Result<DataStrategy, String> {
        if self.schema_version != "tradeassembly.selection_strategy.v1"
            || self.selections.is_empty()
            || self.selections.len() > 16
            || self.nodes.is_empty()
            || self.nodes.len() > 32
            || selected.keys().ne(self.selections.keys())
            || !self.selections.contains_key(&self.trade_selection_ref)
            || subject.instrument_id.is_empty()
            || subject.asset_class.is_empty()
            || subject.instrument_family.is_empty()
        {
            return Err("selection_strategy_invalid".into());
        }
        self.resolve_subject(selected, subject, true)
    }
    fn resolve_subject(
        &self,
        selected: &BTreeMap<String, Vec<InstrumentContext>>,
        subject: &InstrumentContext,
        managed: bool,
    ) -> Result<DataStrategy, String> {
        let context = |c: &ContextTemplate| -> Result<DataContext, String> {
            Ok(match c {
                ContextTemplate::Subject { interval_ms } => DataContext {
                    instruments: vec![subject.clone()],
                    interval_ms: *interval_ms,
                },
                ContextTemplate::Selected {
                    selection_ref,
                    interval_ms,
                } => DataContext {
                    instruments: selected
                        .get(selection_ref)
                        .ok_or("selection_strategy_context_missing")?
                        .clone(),
                    interval_ms: *interval_ms,
                },
                ContextTemplate::Literal { context } => context.clone(),
            })
        };
        let nodes = self
            .nodes
            .iter()
            .map(|n| {
                Ok(PipelineNode {
                    graph_node_id: n.graph_node_id.clone(),
                    parameters: n.parameters.clone(),
                    context: context(&n.context)?,
                    input_contexts: n
                        .input_contexts
                        .iter()
                        .map(|(k, v)| Ok((k.clone(), context(v)?)))
                        .collect::<Result<_, String>>()?,
                })
            })
            .collect::<Result<_, String>>()?;
        let mut count = 0;
        let entry = rule(&self.entry, &subject.instrument_id, 0, &mut count)?;
        let exit = rule(&self.exit, &subject.instrument_id, 0, &mut count)?;
        Ok(DataStrategy {
            version: 1,
            nodes,
            bindings: self.bindings.clone(),
            trade_instruments: vec![subject.clone()],
            entry: if managed {
                Rule::IsTrue {
                    value: Operand::Boolean { value: false },
                }
            } else {
                entry
            },
            exit,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fixed_program_keeps_literal_contexts_rules_and_exact_trade_membership() {
        let selected = BTreeMap::from([
            ("primary".into(), vec![instrument("B")]),
            ("underlying".into(), vec![instrument("SPY")]),
        ]);
        let original = template().resolve(&selected, "B").unwrap();
        let lifted = fixed_program(
            &original,
            SelectorRef {
                market_requirement_ref: "trade".into(),
                selector_ref: "fixed_b".into(),
            },
        )
        .unwrap();
        let fixed = BTreeMap::from([("fixed".into(), vec![instrument("B")])]);
        assert_eq!(lifted.resolve(&fixed, "B").unwrap(), original);
        assert!(
            lifted.resolve(&fixed, "SPY").is_err(),
            "context is never a trade subject"
        );
        assert_eq!(
            lifted.nodes[1].context,
            ContextTemplate::Literal {
                context: original.nodes[1].context.clone()
            }
        );
        let mut multiple = original.clone();
        multiple.trade_instruments.push(instrument("SPY"));
        assert!(fixed_program(&multiple, lifted.selections["fixed"].clone()).is_err());
        let mut future = original;
        future.version = 2;
        assert!(fixed_program(&future, lifted.selections["fixed"].clone()).is_err());
    }
    #[test]
    fn selection_template_version_does_not_extend_the_legacy_wire() {
        let value = serde_json::json!({"schemaVersion":"tradeassembly.selection_strategy.v1","selections":{"primary":{"marketRequirementRef":"primary","selectorRef":"symbol"}},"tradeSelectionRef":"primary","nodes":[{"graphNodeId":"n","parameters":{},"context":{"kind":"subject","intervalMs":86400000},"inputContexts":{}}],"bindings":[],"entry":{"kind":"is_true","value":{"kind":"boolean","value":true}},"exit":{"kind":"is_true","value":{"kind":"boolean","value":false}}});
        assert!(serde_json::from_value::<DataStrategy>(value.clone()).is_err());
        let mut template: SelectionStrategy = serde_json::from_value(value).unwrap();
        let selected = BTreeMap::from([(
            "primary".into(),
            vec![InstrumentContext {
                instrument_id: "A".into(),
                asset_class: "equity".into(),
                instrument_family: "equity".into(),
            }],
        )]);
        assert_eq!(
            template.resolve(&selected, "A").unwrap().trade_instruments[0].instrument_id,
            "A"
        );
        template.schema_version = "tradeassembly.selection_strategy.v2".into();
        assert_eq!(
            template.resolve(&selected, "A").unwrap_err(),
            "selection_strategy_invalid"
        );
    }
}

#[cfg(test)]
mod managed_tests {
    use super::*;
    fn template() -> SelectionStrategy {
        serde_json::from_value(serde_json::json!({
            "schemaVersion":"tradeassembly.selection_strategy.v1",
            "selections":{"primary":{"marketRequirementRef":"trade","selectorRef":"screen"},"underlying":{"marketRequirementRef":"context","selectorRef":"fixed"}},
            "tradeSelectionRef":"primary",
            "nodes":[
                {"graphNodeId":"subject","parameters":{"period":3},"context":{"kind":"subject","intervalMs":86400000},"inputContexts":{}},
                {"graphNodeId":"context","parameters":{},"context":{"kind":"selected","selectionRef":"underlying","intervalMs":86400000},"inputContexts":{}},
                {"graphNodeId":"trade_context","parameters":{},"context":{"kind":"selected","selectionRef":"primary","intervalMs":86400000},"inputContexts":{}}
            ],"bindings":[],
            "entry":{"kind":"is_true","value":{"kind":"boolean","value":true}},
            "exit":{"kind":"compare","left":{"kind":"output","node":"subject","port":"value","instrument":{"kind":"subject"},"sample":"current"},"op":"less","right":{"kind":"output","node":"subject","port":"value","instrument":{"kind":"subject"},"sample":"previous"}}
        })).unwrap()
    }
    fn instrument(id: &str) -> InstrumentContext {
        InstrumentContext {
            instrument_id: id.into(),
            asset_class: "equity".into(),
            instrument_family: "equity".into(),
        }
    }
    #[test]
    fn managed_subject_bypasses_only_membership_and_never_rewrites_selected_contexts() {
        let t = template();
        let selected = BTreeMap::from([
            ("primary".into(), vec![]),
            ("underlying".into(), vec![instrument("SPY")]),
        ]);
        assert_eq!(
            t.resolve(&selected, "OWNED").unwrap_err(),
            "selection_strategy_subject_not_selected"
        );
        let managed = t.resolve_managed(&selected, &instrument("OWNED")).unwrap();
        assert_eq!(
            managed.entry,
            Rule::IsTrue {
                value: Operand::Boolean { value: false }
            }
        );
        assert_eq!(managed.trade_instruments, vec![instrument("OWNED")]);
        assert_eq!(
            managed.nodes[0].context.instruments,
            vec![instrument("OWNED")]
        );
        assert_eq!(
            managed.nodes[1].context.instruments,
            vec![instrument("SPY")]
        );
        assert!(managed.nodes[2].context.instruments.is_empty());
        assert_eq!(managed.nodes[0].parameters, serde_json::json!({"period":3}));
        assert!(matches!(
            managed.exit,
            Rule::Compare {
                left: Operand::Output {
                    sample: Sample::Current,
                    ..
                },
                right: Operand::Output {
                    sample: Sample::Previous,
                    ..
                },
                ..
            }
        ));
        let mut incomplete = selected.clone();
        incomplete.remove("underlying");
        assert!(t
            .resolve_managed(&incomplete, &instrument("OWNED"))
            .is_err());
    }
    #[test]
    fn managed_resolution_does_not_relax_published_rule_bounds() {
        let mut t = template();
        let selected = BTreeMap::from([
            ("primary".into(), vec![instrument("OTHER")]),
            ("underlying".into(), vec![instrument("SPY")]),
        ]);
        for _ in 0..10 {
            t.exit = RuleTemplate::Not {
                rule: Box::new(t.exit),
            };
        }
        assert_eq!(
            t.resolve_managed(&selected, &instrument("OWNED"))
                .unwrap_err(),
            "selection_strategy_rule_limit"
        );
    }
}
