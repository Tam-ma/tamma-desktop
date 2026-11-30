//! Reusable executable provider for daemon integration tests on Unix.
use serde_json::{json, Value};
use std::{os::unix::fs::PermissionsExt, path::Path};
use tamma_workflows::documents::{examples::valid_example, DocumentTypeKey};
use tammad::Client;

pub async fn register(client: &mut Client, dir: &Path, rules: Value) {
    let mut documents = json!({});
    for key in DocumentTypeKey::ALL {
        documents[key.wire()] = valid_example(*key);
    }
    std::fs::write(
        dir.join("script.json"),
        json!({"rules":rules,"documents":documents}).to_string(),
    )
    .unwrap();
    for id in ["fixture", "fixture-reviewer"] {
        let binary = dir.join(id);
        std::fs::write(&binary, include_str!("fake_provider.py")).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();

        client.call("provider.account.register",json!({"instance_id":id,"account_home":"isolated","driver":"claude","models":["fixture-model"],"config":{"binary":binary}})).await.unwrap();
    }
    client.call("provider.routing.chain.set",json!({"chain":{"id":"fixture-chain","scope":{"project":"example"},"entries":[{"instance_id":"fixture","model":"fixture-model"},{"instance_id":"fixture-reviewer","model":"fixture-model"}]}})).await.unwrap();
}

pub fn calls(dir: &Path) -> Vec<Value> {
    std::fs::read_to_string(dir.join("calls.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect()
}
