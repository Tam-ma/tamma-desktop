//! Combined default-model and catalog edits must be validated against the resulting catalog.
#![allow(clippy::unwrap_used)]
use serde_json::json;
use tamma_providers::registry::{InstanceSpec, Registry};

fn catalog(count: usize) -> Vec<String> {
    (0..count).map(|n| format!("m{n}")).collect()
}

fn account(models: Vec<String>) -> Registry {
    let mut reg = Registry::default();
    reg.create(
        InstanceSpec {
            instance_id: "work".into(),
            driver: "codex".into(),
            models,
            ..Default::default()
        },
        1,
    )
    .unwrap();
    reg
}

#[test]
fn editing_the_catalog_keeps_or_clears_its_default_on_the_next_read() {
    for (replacement, expected) in [(vec!["m0", "m1"], Some("m1")), (vec!["m0"], None)] {
        let mut reg = account(vec![]);
        for edit in [
            json!({"instance_id":"work", "models":["m0","m1"], "default_model":"m1"}),
            json!({"instance_id":"work", "models":replacement}),
        ] {
            reg.update(serde_json::from_value(edit).unwrap()).unwrap();
        }
        let restored: Registry =
            serde_json::from_value(serde_json::to_value(reg).unwrap()).unwrap();
        let row = restored.live("WORK").unwrap();
        assert_eq!(row.default_model.as_deref(), expected);
        assert_eq!(row.custom_models, replacement);
    }
}

#[test]
#[ignore = "BUG: a combined update can store 257 custom models including its new default"]
fn combined_edits_cannot_exceed_the_custom_model_limit() {
    let mut reg = account(vec![]);
    let before = serde_json::to_value(&reg).unwrap();
    let update = json!({"instance_id":"work", "models":catalog(256), "default_model":"one-more"});
    assert!(reg.update(serde_json::from_value(update).unwrap()).is_err());
    assert_eq!(serde_json::to_value(reg).unwrap(), before);
}

#[test]
#[ignore = "BUG: replacing a full catalog rejects a default that fits the replacement"]
fn the_previous_catalog_size_does_not_block_a_smaller_replacement() {
    let mut reg = account(catalog(256));
    let update = json!({"instance_id":"work", "models":["new"], "default_model":"new"});
    reg.update(serde_json::from_value(update).unwrap()).unwrap();
    let account = reg.live("work").unwrap();
    assert_eq!(account.custom_models, ["new"]);
    assert_eq!(account.default_model.as_deref(), Some("new"));
}
