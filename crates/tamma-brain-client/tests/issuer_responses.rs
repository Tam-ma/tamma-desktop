//! Exercise the issuer responses that determine whether Desktop can continue sign-in.
#![allow(clippy::unwrap_used)]
use serde_json::{json, Value};
use tamma_brain_client::oidc::{IssuerClient, IssuerEndpoints, OidcClientConfig, RefreshFailure};
use tamma_brain_client::BrainClientError;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

async fn issuer(
    status: u16,
    document: impl FnOnce(&str) -> Value,
) -> (IssuerClient, IssuerEndpoints, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let body = document(&origin).to_string();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(stream);
        let mut body_length = 0;
        loop {
            let mut line = String::new();
            assert!(stream.read_line(&mut line).await.unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            if let Some((key, value)) = line.split_once(':') {
                if key.eq_ignore_ascii_case("content-length") {
                    body_length = value.trim().parse().unwrap();
                }
            }
        }
        assert!(body_length < 4096);
        stream.read_exact(&mut vec![0; body_length]).await.unwrap();
        let reply = format!("HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len());
        stream.get_mut().write_all(reply.as_bytes()).await.unwrap();
    });
    let client = IssuerClient::new(
        reqwest::Client::builder().no_proxy().build().unwrap(),
        &OidcClientConfig {
            issuer: origin.clone(),
            client_id: Some("fixture".into()),
            display_name: None,
            loopback: false,
        },
        false,
    )
    .unwrap();
    let endpoints = IssuerEndpoints {
        token: format!("{origin}/token"),
        device_authorization: format!("{origin}/device"),
    };
    (client, endpoints, server)
}

#[tokio::test]
async fn discovery_returns_only_usable_endpoints_on_the_advertised_issuer() {
    for variant in [
        "malformed",
        "wrong-issuer",
        "missing-device",
        "invalid-token-url",
        "valid",
    ] {
        let (client, _, server) = issuer(200, |origin| {
            let mut document = json!({"issuer":origin,"device_authorization_endpoint":format!("{origin}/device"),"token_endpoint":format!("{origin}/token")});
            match variant {
                "malformed" => return Value::Null,
                "wrong-issuer" => document["issuer"] = json!("elsewhere"),
                "missing-device" => {document.as_object_mut().unwrap().remove("device_authorization_endpoint");}
                "invalid-token-url" => document["token_endpoint"] = json!("relative/path"),
                _ => {}
            }
            document
        }).await;
        let result = client.discover().await;
        if variant == "valid" {
            let ep = result.unwrap();
            assert!(ep.token.ends_with("/token") && ep.device_authorization.ends_with("/device"));
        } else {
            assert!(
                matches!(result, Err(BrainClientError::Protocol(_))),
                "{variant}"
            );
        }
        server.await.unwrap();
    }
}

#[tokio::test]
async fn device_authorization_falls_back_to_the_verification_link_and_default_poll_interval() {
    for valid in [true, false] {
        let (client, ep, server) = issuer(200, |origin| if valid {
            json!({"verification_uri":format!("{origin}/login"), "device_code":"fixture","user_code":"123","expires_in":90})
        } else {json!({})}).await;
        let result = client.device_authorize(&ep).await;
        if valid {
            let response = result.unwrap();
            assert!(response.verification_uri_complete == response.verification_uri);
            assert!(response.verification_uri.ends_with("/login"));
            assert_eq!(response.interval, 5);
        } else {
            assert!(matches!(result, Err(BrainClientError::Protocol(_))));
        }
        server.await.unwrap();
    }
}

#[tokio::test]
async fn unusable_refresh_responses_distinguish_reauthentication_from_retry() {
    for (status, body, want) in [
        (200, json!({}), "protocol"),
        (200, json!({"access_token":"two words"}), "protocol"),
        (
            200,
            json!({"access_token":"fixture","refresh_token":"two words"}),
            "protocol",
        ),
        (400, json!({"error":"invalid_client"}), "rejected"),
        (503, json!({"error":"unsafe error text"}), "retry"),
    ] {
        let (client, ep, server) = issuer(status, |_| body).await;
        let failure = client.refresh(&ep, "fixture").await.err().unwrap();
        match (want, failure) {
            ("protocol", RefreshFailure::Retry(BrainClientError::Protocol(_)))
            | ("rejected", RefreshFailure::Rejected) => {}
            (
                "retry",
                RefreshFailure::Retry(BrainClientError::Api {
                    status, message, ..
                }),
            ) => {
                assert_eq!(status, 503);
                assert!(message == "sign-in service");
            }
            _ => panic!("unexpected refresh decision"),
        }
        server.await.unwrap();
    }
}

#[tokio::test]
async fn the_portal_distinguishes_no_issuer_from_a_malformed_configuration() {
    use tamma_brain_client::DeviceAuthClient;
    for (status, body, expected) in [
        (404, Value::Null, "absent"),
        (200, Value::Null, "protocol"),
        (503, json!({}), "http"),
    ] {
        let (client, _, server) = issuer(status, |_| body).await;
        let portal = DeviceAuthClient::new(
            reqwest::Client::builder().no_proxy().build().unwrap(),
            client.issuer().into(),
        );
        let result = portal.sign_in_config().await;
        match (result, expected) {
            (Ok(config), "absent") => assert!(config.oidc.is_none()),
            (Err(BrainClientError::Protocol(_)), "protocol") => {}
            (Err(BrainClientError::Api { status, .. }), "http") => assert_eq!(status, 503),
            _ => panic!("incorrect portal configuration decision"),
        }
        server.await.unwrap();
    }
}

#[test]
fn invalid_service_locations_are_rejected_before_any_request() {
    use tamma_brain_client::{
        oidc::validate_issuer, validate_brain_url, validate_verification_uri,
    };
    for input in ["a relative path", "file:///"] {
        for result in [
            validate_brain_url(input, false),
            validate_issuer(input, false),
            validate_verification_uri(input, false, ""),
        ] {
            assert!(matches!(result, Err(BrainClientError::InvalidUrl(_))));
        }
    }
}
