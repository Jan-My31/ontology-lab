//! onto-core：本体核心。
//!
//! qOntology 的 Rust 复刻从这一层开始：对象类型、属性、关系、约束、枚举、术语的定义，
//! 加上结构校验、实例字段校验、版本差异与影响面。纯数据 + 纯函数，不碰存储与网络。
//!
//! ```
//! use onto_core::{model::*, validate};
//! let onto = Ontology { id: "o1".into(), name: "订单交付".into(), version: "1.0.0".into(), ..Default::default() };
//! assert!(validate::validate(&onto).is_empty());
//! ```

pub mod model;
pub mod validate;
pub mod version;

pub use model::{
    ActionDef, AiGovernance, ApprovalPolicy, ApprovalStage, Cardinality, Constraint,
    ConstraintKind, DataType, EnumDef, EnumValue, FieldAssignment, FunctionDef, ObjectType,
    Ontology, Property, RelationType, Term,
};
pub use validate::{
    Issue, Severity, check_properties, validate, validate_record, validate_relation_record,
};
pub use version::{Change, ChangeKind, Diff, diff};

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn prop(name: &str, data_type: DataType) -> Property {
        Property {
            name: name.into(),
            label: name.into(),
            data_type,
            ..Default::default()
        }
    }

    fn base() -> Ontology {
        Ontology {
            id: "onto_demo".into(),
            name: "订单交付".into(),
            version: "1.0.0".into(),
            description: "最小可验本体".into(),
            enums: vec![EnumDef {
                id: "order_status".into(),
                name: "订单状态".into(),
                values: vec![
                    EnumValue {
                        value: "open".into(),
                        label: "待排产".into(),
                    },
                    EnumValue {
                        value: "in_production".into(),
                        label: "生产中".into(),
                    },
                    EnumValue {
                        value: "closed".into(),
                        label: "已关闭".into(),
                    },
                ],
            }],
            object_types: vec![
                ObjectType {
                    id: "company".into(),
                    name: "Company".into(),
                    label: "客户".into(),
                    properties: vec![prop("name", DataType::String)],
                    ..Default::default()
                },
                ObjectType {
                    id: "order".into(),
                    name: "Order".into(),
                    label: "订单".into(),
                    properties: vec![
                        Property {
                            required: true,
                            ..prop("name", DataType::String)
                        },
                        Property {
                            required: true,
                            enum_ref: Some("order_status".into()),
                            ..prop("status", DataType::Enum)
                        },
                        Property {
                            reference: Some("company".into()),
                            ..prop("customer", DataType::Reference)
                        },
                        prop("promised_date", DataType::Date),
                        prop("quantity", DataType::Integer),
                    ],
                    constraints: vec![Constraint {
                        name: "quantity_positive".into(),
                        kind: ConstraintKind::Range,
                        property: Some("quantity".into()),
                        expression: "quantity > 0".into(),
                        message: "数量必须大于 0".into(),
                    }],
                    ..Default::default()
                },
            ],
            relation_types: vec![RelationType {
                id: "order_of_company".into(),
                name: "orderOf".into(),
                label: "属于客户".into(),
                source: "order".into(),
                target: "company".into(),
                cardinality: Cardinality::ManyToOne,
                properties: vec![prop("since", DataType::Date)],
            }],
            terms: vec![Term {
                id: "t1".into(),
                term: "承诺交付日".into(),
                aliases: vec!["交期".into()],
                definition: "对客户承诺的交付日期".into(),
                element_ref: Some("property:order.promised_date".into()),
            }],
            ..Default::default()
        }
    }

    #[test]
    fn base_model_is_clean() {
        assert_eq!(validate(&base()), vec![]);
    }

    #[test]
    fn duplicate_property_and_unknown_enum_are_reported() {
        let mut onto = base();
        onto.object_types[1]
            .properties
            .push(prop("name", DataType::Text));
        onto.object_types[1].properties[1].enum_ref = Some("nope".into());
        let codes: Vec<String> = validate(&onto).into_iter().map(|i| i.code).collect();
        assert!(codes.contains(&"duplicate_property".to_string()));
        assert!(codes.contains(&"unknown_enum".to_string()));
    }

    #[test]
    fn inheritance_cycle_is_reported() {
        let mut onto = base();
        onto.object_types[0].extends = Some("order".into());
        onto.object_types[1].extends = Some("company".into());
        let issues = validate(&onto);
        assert!(issues.iter().any(|i| i.code == "inheritance_cycle"));
    }

    #[test]
    fn term_pointing_to_missing_element_is_reported() {
        let mut onto = base();
        onto.terms[0].element_ref = Some("property:order.does_not_exist".into());
        assert!(
            validate(&onto)
                .iter()
                .any(|i| i.code == "term_points_to_nothing")
        );
    }

    #[test]
    fn constraint_without_message_is_only_a_warning() {
        let mut onto = base();
        onto.object_types[1].constraints[0].message = String::new();
        let issues = validate(&onto);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].severity, Severity::Warning);
    }

    #[test]
    fn inherited_properties_are_overridden_by_child() {
        let mut onto = base();
        onto.object_types.push(ObjectType {
            id: "rush_order".into(),
            name: "RushOrder".into(),
            extends: Some("order".into()),
            properties: vec![Property {
                label: "加急订单号".into(),
                ..prop("name", DataType::String)
            }],
            ..Default::default()
        });
        let props = onto.effective_properties("rush_order");
        let names: Vec<&str> = props.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["name", "status", "customer", "promised_date", "quantity"]
        );
        assert_eq!(props[0].label, "加急订单号");
    }

    #[test]
    fn record_missing_required_field_is_rejected() {
        let onto = base();
        let record = json!({"status": "open", "customer": "c1"});
        let issues = validate_record(&onto, "order", record.as_object().unwrap());
        assert!(
            issues
                .iter()
                .any(|i| i.code == "required_missing" && i.path.ends_with(".name"))
        );
    }

    #[test]
    fn record_type_and_enum_mismatch_are_rejected() {
        let onto = base();
        let record = json!({"name": "SO-1", "status": "unknown", "customer": "c1", "quantity": "ten", "promised_date": "2027/02/10"});
        let issues = validate_record(&onto, "order", record.as_object().unwrap());
        let paths: Vec<&str> = issues.iter().map(|i| i.path.as_str()).collect();
        assert!(paths.contains(&"record:order.status"));
        assert!(paths.contains(&"record:order.quantity"));
        assert!(paths.contains(&"record:order.promised_date"));
    }

    #[test]
    fn unknown_record_field_is_a_warning() {
        let onto = base();
        let record = json!({"name": "SO-1", "status": "open", "customer": "c1", "extra": 1});
        let issues = validate_record(&onto, "order", record.as_object().unwrap());
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].code, "unknown_property");
        assert_eq!(issues[0].severity, Severity::Warning);
    }

    #[test]
    fn clean_record_passes() {
        let onto = base();
        let record = json!({"name": "SO-1", "status": "open", "customer": "c1", "quantity": 10, "promised_date": "2027-02-10"});
        assert_eq!(
            validate_record(&onto, "order", record.as_object().unwrap()),
            vec![]
        );
    }

    #[test]
    fn adding_an_optional_property_is_not_breaking() {
        let old = base();
        let mut new = old.clone();
        new.version = "1.1.0".into();
        new.object_types[1]
            .properties
            .push(prop("note", DataType::Text));
        let d = diff(&old, &new);
        assert!(!d.breaking);
        assert!(d.impacted.is_empty());
        assert_eq!(d.changes.len(), 1);
        assert_eq!(d.changes[0].kind, ChangeKind::Added);
    }

    #[test]
    fn removing_a_property_is_breaking_and_impacts_dependents() {
        let old = base();
        let mut new = old.clone();
        new.version = "2.0.0".into();
        new.object_types[1]
            .properties
            .retain(|p| p.name != "customer");
        let d = diff(&old, &new);
        assert!(d.breaking);
        assert_eq!(d.impacted, vec!["order".to_string()]);
        assert!(
            d.changes
                .iter()
                .any(|c| c.kind == ChangeKind::Removed && c.breaking)
        );
    }

    #[test]
    fn removing_an_enum_value_impacts_users_of_that_enum() {
        let old = base();
        let mut new = old.clone();
        new.version = "2.0.0".into();
        new.enums[0].values.retain(|v| v.value != "closed");
        let d = diff(&old, &new);
        assert!(d.breaking);
        assert_eq!(d.impacted, vec!["order".to_string()]);
    }

    #[test]
    fn identical_models_produce_no_changes() {
        let onto = base();
        assert!(diff(&onto, &onto.clone()).is_empty());
    }

    fn action(onto: &mut Ontology) -> &mut crate::ActionDef {
        onto.actions.push(crate::ActionDef {
            id: "change_date".into(),
            name: "changeDate".into(),
            label: "改交付日期".into(),
            object_type: "order".into(),
            params: vec![Property {
                required: true,
                ..prop("new_date", DataType::Date)
            }],
            condition: Some("record.status != \"closed\"".into()),
            assignments: vec![crate::FieldAssignment {
                property: "promised_date".into(),
                expression: "params.new_date".into(),
            }],
            ..Default::default()
        });
        onto.actions.last_mut().unwrap()
    }

    #[test]
    fn action_structure_is_validated() {
        let mut onto = base();
        action(&mut onto);
        assert!(validate(&onto).is_empty());

        let mut bad = onto.clone();
        {
            let a = &mut bad.actions[0];
            a.object_type = "ghost".into();
            a.params.push(prop("new_date", DataType::Date));
            a.approval = Some(crate::ApprovalPolicy {
                when: "true".into(),
                approvers: vec![],
                approver_roles: vec![],
                stages: vec![],
            });
        }
        // 另一条动作挂对对象类型，但赋值目标是它没有的属性
        bad.actions.push(crate::ActionDef {
            id: "bad_assign".into(),
            name: "badAssign".into(),
            object_type: "order".into(),
            assignments: vec![crate::FieldAssignment {
                property: "no_such_prop".into(),
                expression: "params.new_date".into(),
            }],
            ..Default::default()
        });
        let codes: Vec<String> = validate(&bad).into_iter().map(|i| i.code).collect();
        assert!(codes.contains(&"unknown_action_object_type".to_string()));
        assert!(codes.contains(&"duplicate_action_param".to_string()));
        assert!(codes.contains(&"unknown_assignment_property".to_string()));
        assert!(codes.contains(&"approval_without_approvers".to_string()));
    }

    #[test]
    fn staged_approval_is_validated() {
        let mut onto = base();
        action(&mut onto);
        onto.actions[0].approval = Some(crate::ApprovalPolicy {
            when: "true".into(),
            approvers: vec![],
            approver_roles: vec![],
            stages: vec![
                crate::ApprovalStage {
                    name: "leader".into(),
                    approvers: vec!["lead".into()],
                    approver_roles: vec![],
                    timeout_seconds: Some(30),
                    escalate_to: vec!["head".into()],
                },
                crate::ApprovalStage {
                    name: "head".into(),
                    approvers: vec!["head".into()],
                    approver_roles: vec![],
                    timeout_seconds: None,
                    escalate_to: vec![],
                },
            ],
        });
        assert!(validate(&onto).is_empty());

        let mut bad = onto.clone();
        bad.actions[0].approval = Some(crate::ApprovalPolicy {
            when: "true".into(),
            approvers: vec![],
            approver_roles: vec![],
            stages: vec![
                crate::ApprovalStage {
                    name: "empty".into(),
                    approvers: vec![],
                    approver_roles: vec![],
                    timeout_seconds: None,
                    escalate_to: vec![],
                },
                crate::ApprovalStage {
                    name: "zero_timeout".into(),
                    approvers: vec!["head".into()],
                    approver_roles: vec![],
                    timeout_seconds: Some(0),
                    escalate_to: vec!["boss".into()],
                },
                crate::ApprovalStage {
                    name: "no_escalation".into(),
                    approvers: vec!["head".into()],
                    approver_roles: vec![],
                    timeout_seconds: Some(60),
                    escalate_to: vec![],
                },
            ],
        });
        let issues = validate(&bad);
        let find = |code: &str| {
            issues
                .iter()
                .find(|i| i.code == code)
                .unwrap_or_else(|| panic!("missing {code}: {issues:?}"))
        };
        let empty = find("approval_stage_without_approvers");
        assert_eq!(empty.path, "action:change_date.approval.stages[0]");
        assert!(empty.message.contains("第 1 级审批"));
        let zero = find("invalid_approval_timeout");
        assert_eq!(zero.path, "action:change_date.approval.stages[1]");
        let no_esc = find("approval_escalation_empty");
        assert_eq!(no_esc.path, "action:change_date.approval.stages[2]");
        // stages 非空时不再要求顶层 approvers，也不报 approval_without_approvers
        assert!(
            !issues
                .iter()
                .any(|i| i.code == "approval_without_approvers")
        );

        // 空触发条件仍单独报错
        let mut blank = onto.clone();
        blank.actions[0].approval.as_mut().unwrap().when = "  ".into();
        let codes: Vec<String> = validate(&blank).into_iter().map(|i| i.code).collect();
        assert!(codes.contains(&"approval_without_condition".to_string()));
    }

    fn function<'a>(
        onto: &'a mut Ontology,
        id: &str,
        name: &str,
        body: &str,
    ) -> &'a mut crate::FunctionDef {
        onto.functions.push(crate::FunctionDef {
            id: id.into(),
            name: name.into(),
            params: vec![
                prop("from_date", DataType::Date),
                prop("to_date", DataType::Date),
            ],
            expression: body.into(),
            ..Default::default()
        });
        onto.functions.last_mut().unwrap()
    }

    #[test]
    fn function_definitions_are_validated() {
        let mut onto = base();
        function(
            &mut onto,
            "fn_big_shift",
            "isBigShift",
            "daysBetween(params.from_date, params.to_date) > 14",
        );
        assert!(validate(&onto).is_empty());

        let mut bad = onto.clone();
        bad.functions.push(crate::FunctionDef {
            id: "fn_big_shift".into(),
            name: "otherFn".into(),
            expression: "1".into(),
            ..Default::default()
        });
        bad.functions.push(crate::FunctionDef {
            id: "fn_reserved".into(),
            name: "daysBetween".into(),
            expression: "1".into(),
            ..Default::default()
        });
        bad.functions.push(crate::FunctionDef {
            id: "fn_dup_name".into(),
            name: "isBigShift".into(),
            expression: "1".into(),
            ..Default::default()
        });
        bad.functions.push(crate::FunctionDef {
            id: "fn_blank".into(),
            name: "fnBlank".into(),
            expression: "  ".into(),
            ..Default::default()
        });
        bad.functions.push(crate::FunctionDef {
            id: "fn_params".into(),
            name: "fnParams".into(),
            expression: "1".into(),
            params: vec![
                prop("x", DataType::String),
                prop("x", DataType::String),
                Property {
                    enum_ref: Some("ghost_enum".into()),
                    ..prop("e", DataType::Enum)
                },
                Property {
                    reference: Some("ghost_object".into()),
                    ..prop("r", DataType::Reference)
                },
            ],
            ..Default::default()
        });
        let codes: Vec<String> = validate(&bad).into_iter().map(|i| i.code).collect();
        for code in [
            "duplicate_function_id",
            "invalid_function_name",
            "duplicate_function_name",
            "function_without_expression",
            "duplicate_function_param",
            "unknown_enum",
            "unknown_reference",
        ] {
            assert!(
                codes.contains(&code.to_string()),
                "missing {code}: {codes:?}"
            );
        }
    }

    #[test]
    fn changing_a_function_is_breaking() {
        let mut old = base();
        action(&mut old);
        old.actions[0].condition = Some("isBigShift(record.promised_date, params.new_date)".into());
        function(
            &mut old,
            "fn_big_shift",
            "isBigShift",
            "daysBetween(params.from_date, params.to_date) > 14",
        );

        let mut added = old.clone();
        added.version = "1.1.0".into();
        added.functions.push(crate::FunctionDef {
            id: "fn_min".into(),
            name: "minQty".into(),
            params: vec![prop("a", DataType::Integer)],
            expression: "params.a".into(),
            ..Default::default()
        });
        assert!(!diff(&old, &added).breaking);

        let mut label_only = old.clone();
        label_only.version = "1.1.0".into();
        label_only.functions[0].label = "大跨度延期".into();
        assert!(!diff(&old, &label_only).breaking);

        let mut body = old.clone();
        body.version = "2.0.0".into();
        body.functions[0].expression = "daysBetween(params.from_date, params.to_date) > 30".into();
        let d = diff(&old, &body);
        assert!(d.breaking);
        assert!(d.impacted.contains(&"order".to_string()));
        assert!(
            d.changes
                .iter()
                .any(|c| c.path == "function:fn_big_shift.expression" && c.breaking)
        );

        let mut removed = old.clone();
        removed.version = "2.0.0".into();
        removed.functions.clear();
        let d = diff(&old, &removed);
        assert!(d.breaking);
        assert!(d.impacted.contains(&"order".to_string()));
        assert!(
            d.changes
                .iter()
                .any(|c| c.path == "function:fn_big_shift" && c.kind == ChangeKind::Removed)
        );
    }

    #[test]
    fn changing_an_action_assignment_is_breaking() {
        let mut old = base();
        action(&mut old);
        let mut new = old.clone();
        new.version = "2.0.0".into();
        new.actions[0].assignments[0].expression = "params.new_date".into();
        new.actions[0].label = "改期".into();
        assert!(!diff(&old, &new).breaking);

        new.actions[0].assignments[0].expression = "record.promised_date".into();
        let d = diff(&old, &new);
        assert!(d.breaking);
        assert!(d.impacted.contains(&"order".to_string()));
        assert!(
            d.changes
                .iter()
                .any(|c| c.path == "action:change_date.assignments" && c.breaking)
        );

        let mut removed = old.clone();
        removed.actions.clear();
        let d = diff(&old, &removed);
        assert!(d.breaking);
        assert!(
            d.changes
                .iter()
                .any(|c| c.path == "action:change_date" && c.kind == ChangeKind::Removed)
        );
    }
}
