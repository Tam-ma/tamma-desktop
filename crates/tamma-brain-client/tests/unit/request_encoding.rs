use super::*;
#[tokio::test]
async fn a_request_with_an_unencodable_body_is_rejected_locally() -> BrainResult<()> {
    let dir = tempfile::tempdir()?;
    let store = Arc::new(crate::BrainStore::open_in_memory()?);
    store.accept_workflow_consent()?;
    let client = RemoteWorkflowBrain::new(
        reqwest::Client::new(),
        "http://127.0.0.1:0".into(),
        Arc::new(DeviceIdentity::load_or_create(
            dir.path(),
            &*crate::seat_vault::MemorySeatVault::for_dir(dir.path()),
        )?),
        Some(Zeroizing::new("fixture".into())),
        store,
    );
    let body = std::collections::BTreeMap::from([((1, 2), true)]);
    let result: BrainResult<Value> = client.post("/unused", &body, None).await;
    assert!(
        matches!(result,Err(BrainClientError::Invalid(reason)) if reason.contains("key must be a string"))
    );
    Ok(())
}

#[tokio::test]
async fn invalid_header_fields_and_methods_are_reported_before_a_request() -> BrainResult<()> {
    let dir = tempfile::tempdir()?;
    let store = Arc::new(crate::BrainStore::open_in_memory()?);
    store.accept_workflow_consent()?;
    let client = RemoteWorkflowBrain::new(
        reqwest::Client::new(),
        "http://127.0.0.1:0".into(),
        Arc::new(DeviceIdentity::load_or_create(
            dir.path(),
            &*crate::seat_vault::MemorySeatVault::for_dir(dir.path()),
        )?),
        None,
        store,
    );
    let valid = Zeroizing::new("fixture".to_owned());
    let invalid = Zeroizing::new("fixture\n".to_owned());
    let req = SeatRequest {
        method: "GET",
        path: "/unused",
        query: "",
        timeout: None,
    };
    for (result, reason) in [
        (
            client.seat_once::<Value>(req, None, &invalid).await,
            "seat sign-in value",
        ),
        (
            client
                .seat_once::<Value>(
                    SeatRequest {
                        method: "GET INVALID",
                        ..req
                    },
                    None,
                    &valid,
                )
                .await,
            "unsupported method",
        ),
        (
            client
                .post_once::<Value>("/unused", b"{}", &invalid, None, None)
                .await,
            "seat sign-in value",
        ),
        (
            client
                .post_once::<Value>("/unused", b"{}", &valid, Some("fixture\n"), None)
                .await,
            "authorizer proof",
        ),
    ] {
        assert!(
            matches!(result,Err(BrainClientError::Invalid(m)) if m.contains(reason) && !m.contains("fixture"))
        );
    }
    Ok(())
}

#[test]
fn an_invalid_client_configuration_yields_a_transport_failure() {
    let builder = reqwest::Client::builder().user_agent("invalid\nvalue");
    assert!(matches!(
        build_http_with(builder, &HttpSettings::default()),
        Err(BrainClientError::Transport(_))
    ));
}
