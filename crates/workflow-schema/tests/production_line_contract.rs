use autofactum_workflow_schema::{
    LineDraft, MappingSource, PortType, ProductionLineError, WorkItem, WorkSet,
};
use serde_json::json;

fn draft() -> LineDraft {
    LineDraft::parse(include_str!(
        "../../../examples/epic-delivery-production-line.json"
    ))
    .expect("reference line parses")
}

#[test]
fn epic_delivery_reference_line_is_valid_and_deterministic() {
    let first = draft().publish().expect("reference line validates");
    let reparsed = LineDraft::parse(
        std::str::from_utf8(first.canonical_json()).expect("canonical JSON is UTF-8"),
    )
    .expect("canonical definition parses")
    .publish()
    .expect("canonical definition validates");
    assert_eq!(first.canonical_json(), reparsed.canonical_json());
    assert_eq!(first.content_digest(), reparsed.content_digest());
}

#[test]
fn rejects_unknown_fields_and_versions() {
    let mut value = serde_json::to_value(draft().definition()).unwrap();
    value["unexpected"] = json!(true);
    assert!(LineDraft::parse(&serde_json::to_string(&value).unwrap()).is_err());

    let mut unsupported = draft();
    unsupported.definition_mut().api_version = "autofactum.dev/production-line/v2".into();
    assert_eq!(
        unsupported.validate(),
        Err(ProductionLineError::UnsupportedVersion)
    );
}

#[test]
fn rejects_duplicate_dangling_unreachable_and_cyclic_graphs() {
    let mut duplicate = draft();
    duplicate.definition_mut().spec.nodes[1].id = duplicate.definition().spec.nodes[0].id.clone();
    assert!(matches!(
        duplicate.validate(),
        Err(ProductionLineError::DuplicateNode(_))
    ));

    let mut dangling = draft();
    dangling.definition_mut().spec.edges[0].from = "missing".into();
    assert!(matches!(
        dangling.validate(),
        Err(ProductionLineError::DanglingReference(_))
    ));

    let mut unreachable = draft();
    unreachable
        .definition_mut()
        .spec
        .edges
        .retain(|edge| edge.to != "completion-review");
    assert!(matches!(
        unreachable.validate(),
        Err(ProductionLineError::UnreachableNode(_))
    ));

    let mut cyclic = draft();
    cyclic
        .definition_mut()
        .spec
        .edges
        .push(autofactum_workflow_schema::Edge {
            from: "completion-review".into(),
            to: "epic-intake".into(),
        });
    assert!(matches!(
        cyclic.validate(),
        Err(ProductionLineError::GraphCycle(_))
    ));
}

#[test]
fn rejects_unsupported_nodes_invalid_configs_and_mappings() {
    let mut unsupported = draft();
    unsupported.definition_mut().spec.nodes[0].node_type = "unknown".into();
    assert!(matches!(
        unsupported.validate(),
        Err(ProductionLineError::UnsupportedNode(_))
    ));

    let mut config = draft();
    config.definition_mut().spec.nodes[0].config["timeoutSeconds"] = json!(0);
    assert!(matches!(
        config.validate(),
        Err(ProductionLineError::InvalidNodeConfiguration(_))
    ));

    let mut mapping = draft();
    let node = mapping
        .definition_mut()
        .spec
        .nodes
        .iter_mut()
        .find(|node| node.id == "ticket-planning")
        .unwrap();
    node.inputs.get_mut("context").unwrap().port_type = PortType::String;
    assert!(matches!(
        mapping.validate(),
        Err(ProductionLineError::IncompatibleMapping(_))
    ));

    let mut dangling_mapping = draft();
    let node = dangling_mapping
        .definition_mut()
        .spec
        .nodes
        .iter_mut()
        .find(|node| node.id == "ticket-planning")
        .unwrap();
    node.inputs.get_mut("context").unwrap().source = MappingSource::Node {
        node: "epic-intake".into(),
        output: "missing".into(),
    };
    assert!(matches!(
        dangling_mapping.validate(),
        Err(ProductionLineError::DanglingReference(_))
    ));
}

#[test]
fn selectors_audits_and_review_subjects_are_governed() {
    let mut selector = draft();
    selector.definition_mut().spec.nodes[0].config["workflow"]["ref"] =
        json!("0123456789012345678901234567890123456789");
    assert_eq!(
        selector.validate(),
        Err(ProductionLineError::InvalidWorkflowSelector)
    );

    let mut audit = draft();
    audit
        .definition_mut()
        .spec
        .audit_policy
        .improvement_cycle_limit = 2;
    assert_eq!(
        audit.validate(),
        Err(ProductionLineError::InvalidAuditPolicy)
    );

    let mut recursive = draft();
    let workflow = recursive
        .definition()
        .spec
        .audit_policy
        .workflow
        .clone()
        .unwrap();
    recursive.definition_mut().spec.nodes[0].config["workflow"] =
        serde_json::to_value(workflow).unwrap();
    assert!(matches!(
        recursive.validate(),
        Err(ProductionLineError::RecursiveAudit(_))
    ));

    let mut subject = draft();
    subject
        .definition_mut()
        .spec
        .nodes
        .iter_mut()
        .find(|node| node.id == "ticket-review")
        .unwrap()
        .config["subject"]["ordered"] = json!(false);
    assert_eq!(
        subject.validate(),
        Err(ProductionLineError::InvalidApprovalSubject)
    );
}

#[test]
fn work_sets_validate_dependency_references_and_cycles() {
    let valid = WorkSet {
        items: vec![
            WorkItem {
                id: "a".into(),
                needs: vec![],
            },
            WorkItem {
                id: "b".into(),
                needs: vec!["a".into()],
            },
        ],
    };
    assert_eq!(valid.validate(), Ok(()));

    let missing = WorkSet {
        items: vec![WorkItem {
            id: "a".into(),
            needs: vec!["missing".into()],
        }],
    };
    assert!(matches!(
        missing.validate(),
        Err(ProductionLineError::InvalidWorkSet(_))
    ));

    let cyclic = WorkSet {
        items: vec![
            WorkItem {
                id: "a".into(),
                needs: vec!["b".into()],
            },
            WorkItem {
                id: "b".into(),
                needs: vec!["a".into()],
            },
        ],
    };
    assert!(matches!(
        cyclic.validate(),
        Err(ProductionLineError::InvalidWorkSet(_))
    ));
}
