#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;

use common::{client, Home};
use serde_json::json;
use tamma_connectors::{Connectors, ConnectorsConfig};
use tamma_core::ErrorCode;

#[tokio::test]
async fn every_connector_route_preserves_its_empty_store_result_and_validation_error() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    let mut cfg = ConnectorsConfig::new(home.dir.path().join("reference-connectors"));
    cfg.transport = std::sync::Arc::new(tamma_connectors::testing::FakeProviders::new());
    let reference = Connectors::open(cfg, tamma_connectors::null_sink()).unwrap();

    for &method in tamma_connectors::METHODS {
        let params = json!({"account_id":"missing-account"});
        let expected = reference.call(method, "fixture", params.clone());
        let reply = c.call(method, params).await;
        match expected {
            Ok(value) => assert_eq!(reply.unwrap(), value, "{method}"),
            Err(error) => {
                let failure = reply.unwrap_err();
                let rpc = failure.rpc().unwrap();
                assert_ne!(error.code, ErrorCode::MethodNotFound, "{method}");
                assert_eq!(rpc.kind(), Some(error.code), "{method}");
                assert_eq!(rpc.data, error.data, "{method}");
                assert_eq!(rpc.message, error.message, "{method}");
            }
        }
    }
    daemon.shutdown().await;
}

#[tokio::test]
async fn the_registered_thread_routes_preserve_input_errors_without_changing_the_catalog() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    let before = c.call("thread.list", json!({})).await.unwrap();
    for &method in tamma_threads::METHODS {
        let failure = c.call(method, json!({"agent_token": 7})).await.unwrap_err();
        let rpc = failure.rpc().unwrap();
        assert_eq!(rpc.kind(), Some(ErrorCode::InvalidParams), "{method}");
        assert_eq!(rpc.message, "agent_token must be a string", "{method}");
    }
    let after = c.call("thread.list", json!({})).await.unwrap();
    assert_eq!(after, before);
    daemon.shutdown().await;
}
