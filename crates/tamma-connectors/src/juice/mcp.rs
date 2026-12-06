//! A minimal Model Context Protocol client over Streamable HTTP: `initialize`, then
//! `tools/call`, each one POST of a JSON-RPC message. It is what Tamma needs to use a remote
//! MCP server from the daemon, with the credential kept in the daemon and never given to an
//! agent. A reply may be plain JSON or a server-sent event stream; both are read.

use std::time::Duration;

use serde_json::{json, Value};

use super::outcome::{JuiceError, JuiceFailure};
use crate::http::{retry_after_seconds, HttpRequest, HttpResponse, HttpTransport, TransportError};

/// The protocol revision this client speaks.
pub(crate) const PROTOCOL_VERSION: &str = "2025-06-18";

/// What the server said at `initialize`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Session {
    pub initialized: bool,
    /// `Mcp-Session-Id`, when the server keeps sessions. A stateless server sends none.
    pub id: Option<String>,
}

/// One MCP endpoint reached through the connector HTTP port.
#[derive(Debug, Clone, Copy)]
pub(crate) struct McpHttp<'a> {
    pub transport: &'a dyn HttpTransport,
    pub url: &'a str,
}

impl McpHttp<'_> {
    fn request(&self, bearer: &str, session: &Session, body: &Value) -> HttpRequest {
        let mut headers = vec![
            ("Authorization".to_owned(), format!("Bearer {bearer}")),
            ("Content-Type".to_owned(), "application/json".to_owned()),
            (
                "Accept".to_owned(),
                "application/json, text/event-stream".to_owned(),
            ),
        ];
        if session.initialized {
            headers.push((
                "MCP-Protocol-Version".to_owned(),
                PROTOCOL_VERSION.to_owned(),
            ));
        }
        if let Some(id) = &session.id {
            headers.push(("Mcp-Session-Id".to_owned(), id.clone()));
        }
        HttpRequest {
            method: "POST".to_owned(),
            url: self.url.to_owned(),
            headers,
            body: Some(serde_json::to_vec(body).unwrap_or_default()),
        }
    }

    fn post(
        &self,
        bearer: &str,
        session: &Session,
        body: &Value,
        timeout: Duration,
    ) -> Result<HttpResponse, JuiceError> {
        let response = self.send(bearer, session, body, timeout)?;
        if response.is_success() {
            Ok(response)
        } else {
            Err(http_error(&response))
        }
    }

    /// Sends one message and returns whatever came back. An error here means no reply came:
    /// Juice was not reached (`Unavailable`), or the reply was lost after sending.
    fn send(
        &self,
        bearer: &str,
        session: &Session,
        body: &Value,
        timeout: Duration,
    ) -> Result<HttpResponse, JuiceError> {
        self.transport
            .send_with_timeout(&self.request(bearer, session, body), timeout)
            .map_err(|error| match error {
                // Sent, but no usable reply: Juice may have acted on it.
                TransportError::LostAfterSend(_) | TransportError::ResponseTooLarge => {
                    JuiceError::new(JuiceFailure::OutcomeUnknown)
                }
                TransportError::Offline(_) => JuiceError::new(JuiceFailure::Unavailable),
            })
    }

    /// Opens the session: `initialize`, then the `notifications/initialized` notice.
    pub(crate) fn initialize(
        &self,
        bearer: &str,
        timeout: Duration,
    ) -> Result<Session, JuiceError> {
        let hello = json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "initialize",
            "params": {
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {"name": "tamma-desktop", "version": env!("CARGO_PKG_VERSION")},
            },
        });
        let response = self
            .post(bearer, &Session::default(), &hello, timeout)
            .map_err(nothing_was_done)?;
        rpc_result(&response, 0)?;
        let session = Session {
            initialized: true,
            id: response
                .header("mcp-session-id")
                .filter(|id| valid_session_id(id))
                .map(str::to_owned),
        };
        let ready = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        self.post(bearer, &session, &ready, timeout)
            .map_err(nothing_was_done)?;
        Ok(session)
    }

    /// Calls one tool and returns its value (the structured content, or the JSON in its text).
    /// For a call that spends (`spends`), any reply that is not a definite "nothing was
    /// done" is `OutcomeUnknown`: an unreadable page or a server error may come after Juice
    /// made the design and charged for it.
    pub(crate) fn call_tool(
        &self,
        bearer: &str,
        session: &Session,
        name: &str,
        arguments: &Value,
        timeout: Duration,
        spends: bool,
    ) -> Result<Value, JuiceError> {
        let call = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": name, "arguments": arguments},
        });
        let response = self.send(bearer, session, &call, timeout)?;
        let answer = if response.is_success() {
            rpc_result(&response, 1).and_then(|result| tool_value(&result))
        } else {
            Err(http_error(&response))
        };
        if spends {
            answer.map_err(sent_and_unclear)
        } else {
            answer
        }
    }
}

/// A lost reply to a call that changes nothing on Juice (opening a session, a read) is only
/// "could not be reached": trying again is safe.
pub(crate) fn nothing_was_done(error: JuiceError) -> JuiceError {
    if error.failure == JuiceFailure::OutcomeUnknown {
        JuiceError::new(JuiceFailure::Unavailable)
    } else {
        error
    }
}

/// A spending call was sent and Juice replied: only a definite refusal (401, 402, 403, 429,
/// or an invalid request: 400, 413, 422) says nothing was made. Anything else may follow a
/// design Juice made and charged for.
pub(crate) fn sent_and_unclear(error: JuiceError) -> JuiceError {
    match error.failure {
        JuiceFailure::NotSignedIn
        | JuiceFailure::OutOfCredits
        | JuiceFailure::PromptRefused
        | JuiceFailure::AccessDisabled
        | JuiceFailure::TooManyJobs
        | JuiceFailure::InvalidRequest
        | JuiceFailure::OutcomeUnknown => error,
        _ => JuiceError::new(JuiceFailure::OutcomeUnknown),
    }
}

/// A session id is visible ASCII, as the protocol requires; anything else is not sent back.
fn valid_session_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 256 && id.bytes().all(|b| (0x21..=0x7e).contains(&b))
}

/// The failure a non-2xx reply stands for.
pub(crate) fn http_error(response: &HttpResponse) -> JuiceError {
    let body: Value = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
    let mut error = match find_error(&body) {
        Some(found) => found,
        None => JuiceError::new(JuiceFailure::from_status(response.status)),
    };
    if error.failure == JuiceFailure::TooManyJobs {
        if let Some(secs) = response.header("retry-after").and_then(retry_after_seconds) {
            error = error.with("retry_after_secs", secs);
        }
    }
    error
}

/// The JSON-RPC `result` for request `id` in a JSON or event-stream reply.
pub(crate) fn rpc_result(response: &HttpResponse, id: u64) -> Result<Value, JuiceError> {
    let unreadable = || JuiceError::new(JuiceFailure::Unavailable);
    let stream = response
        .header("content-type")
        .is_some_and(|t| t.to_ascii_lowercase().starts_with("text/event-stream"));
    let message = if stream {
        event_stream_message(&response.text(), id).ok_or_else(unreadable)?
    } else {
        serde_json::from_slice::<Value>(&response.body).map_err(|_| unreadable())?
    };
    if message["id"] != json!(id) {
        return Err(unreadable());
    }
    if let Some(error) = message.get("error").filter(|e| !e.is_null()) {
        // A protocol error. Its `data` may carry the Juice error; its text may name the code.
        return Err(find_error(&error["data"])
            .or_else(|| code_in_text(error["message"].as_str().unwrap_or_default()))
            .unwrap_or_else(unreadable));
    }
    message.get("result").cloned().ok_or_else(unreadable)
}

/// The JSON-RPC message answering `id` among a stream's `data:` events.
fn event_stream_message(stream: &str, id: u64) -> Option<Value> {
    let mut data = String::new();
    let mut found = None;
    // A blank line ends an event; the trailing one may be missing.
    for line in stream.lines().chain(std::iter::once("")) {
        let line = line.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(rest.strip_prefix(' ').unwrap_or(rest));
        } else if line.is_empty() && !data.is_empty() {
            let message = serde_json::from_str::<Value>(&data).ok();
            data.clear();
            if let Some(message) = message.filter(|m| m["id"] == json!(id)) {
                found = Some(message);
            }
        }
    }
    found
}

/// A tool result's value, or the typed failure it reports.
pub(crate) fn tool_value(result: &Value) -> Result<Value, JuiceError> {
    let text: String = result["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|part| part["type"] == "text")
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let structured = result
        .get("structuredContent")
        .filter(|v| v.is_object())
        .cloned();
    let parsed = structured.or_else(|| {
        serde_json::from_str::<Value>(text.trim())
            .ok()
            .filter(|v| v.is_object() || v.is_array())
    });
    if result["isError"] == true {
        return Err(parsed
            .as_ref()
            .and_then(find_error)
            .or_else(|| code_in_text(&text))
            .unwrap_or_else(|| JuiceError::new(JuiceFailure::Unavailable)));
    }
    // A tool may return a page of HTML as bare text.
    Ok(parsed.unwrap_or_else(|| json!({ "text": text })))
}

/// A Juice error object in `value`: `{"error": {"code": …}}` or `{"code": …}`.
pub(crate) fn find_error(value: &Value) -> Option<JuiceError> {
    let error = if value["error"]["code"].is_string() {
        &value["error"]
    } else {
        value
    };
    let failure = JuiceFailure::from_code(error["code"].as_str()?)?;
    Some(JuiceError::new(failure).with_error_object(error))
}

const CODES: [&str; 16] = [
    "UNAUTHORIZED",
    "INSUFFICIENT_FUNDS",
    "REQUEST_NOT_ALLOWED",
    "CONTENT_FILTERED",
    "TOO_MANY_REQUESTS",
    "PLATFORM_ACCESS_DISABLED",
    "GENERATION_NOT_COMPLETED",
    "NOT_FOUND",
    "INVALID_REQUEST",
    "PAYLOAD_TOO_LARGE",
    "GENERATION_FAILED",
    "EMPTY_OUTPUT",
    "INTERRUPTED",
    "TIMEOUT",
    "INTERNAL_ERROR",
    "PLATFORM_UNAVAILABLE",
];

/// The first documented error code named as a whole word in `text`.
fn code_in_text(text: &str) -> Option<JuiceError> {
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let bytes = text.as_bytes();
    CODES
        .iter()
        .filter_map(|code| {
            let at = text.match_indices(code).find(|(i, _)| {
                let before = i.checked_sub(1).and_then(|p| bytes.get(p)).copied();
                let after = bytes.get(i + code.len()).copied();
                !before.is_some_and(word) && !after.is_some_and(word)
            })?;
            Some((at.0, *code))
        })
        .min()
        .and_then(|(_, code)| JuiceFailure::from_code(code))
        .map(JuiceError::new)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::TransportError;
    use std::sync::Mutex;

    #[derive(Debug, Default)]
    struct Script {
        replies: Mutex<Vec<Result<HttpResponse, TransportError>>>,
        seen: Mutex<Vec<HttpRequest>>,
    }

    impl Script {
        fn new(replies: Vec<Result<HttpResponse, TransportError>>) -> Self {
            Script {
                replies: Mutex::new(replies),
                seen: Mutex::default(),
            }
        }
    }

    impl HttpTransport for Script {
        fn send(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
            self.seen.lock().unwrap().push(req.clone());
            self.replies.lock().unwrap().remove(0)
        }
    }

    const T: Duration = Duration::from_secs(1);

    fn rpc(id: u64, result: Value) -> HttpResponse {
        HttpResponse::json(200, &json!({"jsonrpc": "2.0", "id": id, "result": result}))
    }

    #[test]
    fn initialize_then_call_sends_the_protocol_headers_and_keeps_the_session() {
        let script = Script::new(vec![
            Ok(rpc(0, json!({"protocolVersion": PROTOCOL_VERSION}))
                .with_header("Mcp-Session-Id", "sess-1")),
            Ok(HttpResponse::new(202, "")),
            Ok(rpc(
                1,
                json!({"content": [{"type": "text", "text": "{\"credits\": 3}"}]}),
            )),
        ]);
        let mcp = McpHttp {
            transport: &script,
            url: "https://api.tryjuice.ai/mcp",
        };
        let session = mcp.initialize("tok", T).unwrap();
        assert_eq!(
            session,
            Session {
                initialized: true,
                id: Some("sess-1".into())
            }
        );
        let value = mcp
            .call_tool("tok", &session, "get_account", &json!({}), T, false)
            .unwrap();
        assert_eq!(value, json!({"credits": 3}));

        let seen = script.seen.lock().unwrap();
        assert_eq!(seen.len(), 3);
        for req in seen.iter() {
            assert_eq!(req.method, "POST");
            assert_eq!(req.url, "https://api.tryjuice.ai/mcp");
            assert_eq!(req.header("authorization"), Some("Bearer tok"));
            assert_eq!(
                req.header("accept"),
                Some("application/json, text/event-stream")
            );
            // The bearer never shows in a request's debug form.
            assert!(!format!("{req:?}").contains("tok\""));
        }
        assert_eq!(seen[0].json_body()["method"], "initialize");
        assert_eq!(seen[0].header("mcp-protocol-version"), None);
        assert_eq!(seen[1].json_body()["method"], "notifications/initialized");
        assert_eq!(seen[1].header("mcp-session-id"), Some("sess-1"));
        assert_eq!(
            seen[2].header("mcp-protocol-version"),
            Some(PROTOCOL_VERSION)
        );
        assert_eq!(seen[2].json_body()["params"]["name"], "get_account");
    }

    #[test]
    fn a_stateless_server_gives_no_session_id_and_a_bad_one_is_dropped() {
        for header in [None, Some("has space"), Some("")] {
            let mut hello = rpc(0, json!({}));
            if let Some(h) = header {
                hello = hello.with_header("mcp-session-id", h);
            }
            let script = Script::new(vec![Ok(hello), Ok(HttpResponse::new(202, ""))]);
            let mcp = McpHttp {
                transport: &script,
                url: "https://x/mcp",
            };
            assert_eq!(mcp.initialize("t", T).unwrap().id, None);
        }
    }

    #[test]
    fn transport_and_http_failures_are_typed() {
        let offline = Script::new(vec![Err(TransportError::Offline("down".into()))]);
        let mcp = McpHttp {
            transport: &offline,
            url: "https://x/mcp",
        };
        assert_eq!(
            mcp.initialize("t", T).unwrap_err().failure,
            JuiceFailure::Unavailable
        );

        let cases = [
            (HttpResponse::new(401, ""), JuiceFailure::NotSignedIn, None),
            (
                HttpResponse::json(402, &json!({"error": {"code": "INSUFFICIENT_FUNDS"}})),
                JuiceFailure::OutOfCredits,
                None,
            ),
            (
                HttpResponse::json(403, &json!({"error": {"code": "PLATFORM_ACCESS_DISABLED"}})),
                JuiceFailure::AccessDisabled,
                None,
            ),
            (
                HttpResponse::new(429, "busy").with_header("Retry-After", "9"),
                JuiceFailure::TooManyJobs,
                Some(9),
            ),
            (
                HttpResponse::new(500, "<html>"),
                JuiceFailure::Unavailable,
                None,
            ),
        ];
        for (reply, failure, retry) in cases {
            let script = Script::new(vec![Ok(reply)]);
            let mcp = McpHttp {
                transport: &script,
                url: "https://x/mcp",
            };
            let e = mcp
                .call_tool("t", &Session::default(), "x", &json!({}), T, false)
                .unwrap_err();
            assert_eq!(e.failure, failure);
            assert_eq!(e.detail["retry_after_secs"].as_u64(), retry);
        }
    }

    #[test]
    fn a_spending_call_that_got_an_unclear_reply_is_outcome_unknown() {
        let tool_error = |code: &str| {
            HttpResponse::new(
                200,
                json!({"jsonrpc": "2.0", "id": 1, "result": {"isError": true,
                    "content": [{"type": "text", "text": json!({"error": {"code": code}}).to_string()}]}})
                .to_string(),
            )
        };
        let cases: Vec<(Result<HttpResponse, TransportError>, JuiceFailure)> = vec![
            // Juice may have made it: a gateway page, a server error, an unreadable answer.
            (
                Ok(HttpResponse::new(200, "<html>gateway page</html>")),
                JuiceFailure::OutcomeUnknown,
            ),
            (
                Ok(HttpResponse::new(500, "<html>")),
                JuiceFailure::OutcomeUnknown,
            ),
            (Ok(HttpResponse::new(503, "")), JuiceFailure::OutcomeUnknown),
            (
                Ok(tool_error("INTERNAL_ERROR")),
                JuiceFailure::OutcomeUnknown,
            ),
            (
                Err(TransportError::LostAfterSend("reset".into())),
                JuiceFailure::OutcomeUnknown,
            ),
            // Definite refusals: nothing was made.
            (Ok(HttpResponse::new(401, "")), JuiceFailure::NotSignedIn),
            (
                Ok(tool_error("INSUFFICIENT_FUNDS")),
                JuiceFailure::OutOfCredits,
            ),
            (Ok(HttpResponse::new(403, "")), JuiceFailure::PromptRefused),
            (
                Ok(tool_error("PLATFORM_ACCESS_DISABLED")),
                JuiceFailure::AccessDisabled,
            ),
            (Ok(HttpResponse::new(429, "")), JuiceFailure::TooManyJobs),
            (Ok(HttpResponse::new(400, "")), JuiceFailure::InvalidRequest),
            (Ok(HttpResponse::new(413, "")), JuiceFailure::InvalidRequest),
            (Ok(HttpResponse::new(422, "")), JuiceFailure::InvalidRequest),
            // Never sent.
            (
                Err(TransportError::Offline("down".into())),
                JuiceFailure::Unavailable,
            ),
        ];
        for (reply, failure) in cases {
            let shown = format!("{reply:?}");
            let script = Script::new(vec![reply]);
            let mcp = McpHttp {
                transport: &script,
                url: "https://x/mcp",
            };
            let e = mcp
                .call_tool(
                    "t",
                    &Session::default(),
                    "create_generation",
                    &json!({}),
                    T,
                    true,
                )
                .unwrap_err();
            assert_eq!(e.failure, failure, "{shown}");
        }
    }

    #[test]
    fn a_reply_may_be_an_event_stream() {
        let body = concat!(
            ": keep-alive\r\n",
            "event: message\r\n",
            "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\r\n",
            "\r\n",
            "event: message\n",
            "data: {\"jsonrpc\":\"2.0\",\"id\":1,\n",
            "data: \"result\":{\"structuredContent\":{\"id\":\"gen_1\"}}}\n",
        );
        let reply = HttpResponse::new(200, body)
            .with_header("Content-Type", "text/event-stream; charset=utf-8");
        assert_eq!(
            rpc_result(&reply, 1).unwrap(),
            json!({"structuredContent": {"id": "gen_1"}})
        );
        // No event answers this id.
        assert_eq!(
            rpc_result(&reply, 7).unwrap_err().failure,
            JuiceFailure::Unavailable
        );
        let junk = HttpResponse::new(200, "data: not json\n\n")
            .with_header("content-type", "text/event-stream");
        assert!(rpc_result(&junk, 1).is_err());
    }

    #[test]
    fn unreadable_and_protocol_error_replies_are_typed() {
        assert!(rpc_result(&HttpResponse::new(200, "not json"), 1).is_err());
        // The wrong id, and a reply with neither result nor error.
        assert!(rpc_result(&rpc(2, json!({})), 1).is_err());
        let empty = HttpResponse::json(200, &json!({"jsonrpc": "2.0", "id": 1}));
        assert!(rpc_result(&empty, 1).is_err());
        let null_error = HttpResponse::json(
            200,
            &json!({"jsonrpc": "2.0", "id": 1, "error": null, "result": 4}),
        );
        assert_eq!(rpc_result(&null_error, 1).unwrap(), json!(4));

        let with = |error: Value| {
            rpc_result(
                &HttpResponse::json(200, &json!({"jsonrpc": "2.0", "id": 1, "error": error})),
                1,
            )
            .unwrap_err()
            .failure
        };
        assert_eq!(
            with(json!({"code": -32000, "message": "x", "data": {"error": {"code": "NOT_FOUND"}}})),
            JuiceFailure::NotFound
        );
        assert_eq!(
            with(json!({"code": -32000, "message": "401 UNAUTHORIZED: sign in"})),
            JuiceFailure::NotSignedIn
        );
        assert_eq!(
            with(json!({"code": -32601, "message": "Method not found"})),
            JuiceFailure::Unavailable
        );
        assert_eq!(with(json!({"code": -32601})), JuiceFailure::Unavailable);
    }

    #[test]
    fn a_tool_result_is_its_structured_content_its_json_text_or_its_text() {
        let structured = json!({
            "structuredContent": {"id": "gen_1"},
            "content": [{"type": "text", "text": "ignored"}],
        });
        assert_eq!(tool_value(&structured).unwrap(), json!({"id": "gen_1"}));
        let text = json!({"content": [
            {"type": "image", "data": "…"},
            {"type": "text", "text": " [1, 2] "},
        ]});
        assert_eq!(tool_value(&text).unwrap(), json!([1, 2]));
        let html = json!({"content": [{"type": "text", "text": "<!doctype html><p>hi</p>"}]});
        assert_eq!(
            tool_value(&html).unwrap(),
            json!({"text": "<!doctype html><p>hi</p>"})
        );
        // A bare JSON scalar is text, and no content is empty text.
        let scalar = json!({"content": [{"type": "text", "text": "42"}]});
        assert_eq!(tool_value(&scalar).unwrap(), json!({"text": "42"}));
        assert_eq!(tool_value(&json!({})).unwrap(), json!({"text": ""}));
    }

    #[test]
    fn a_tool_error_names_its_failure_in_json_or_in_words() {
        let failure = |result: Value| tool_value(&result).unwrap_err().failure;
        let nested = json!({"isError": true, "structuredContent": {"error": {
            "code": "INSUFFICIENT_FUNDS",
            "details": {"billing_url": "https://tryjuice.ai/platform/dashboard/billing"},
        }}});
        let e = tool_value(&nested).unwrap_err();
        assert_eq!(e.failure, JuiceFailure::OutOfCredits);
        assert_eq!(
            e.detail["billing_url"],
            "https://tryjuice.ai/platform/dashboard/billing"
        );
        assert_eq!(
            failure(json!({"isError": true, "content": [
                {"type": "text", "text": "{\"code\": \"TOO_MANY_REQUESTS\"}"}
            ]})),
            JuiceFailure::TooManyJobs
        );
        assert_eq!(
            failure(json!({"isError": true, "content": [
                {"type": "text", "text": "403 REQUEST_NOT_ALLOWED: against our usage policy"}
            ]})),
            JuiceFailure::PromptRefused
        );
        // A JSON body without a known code still gets its words read.
        assert_eq!(
            failure(json!({"isError": true, "content": [
                {"type": "text", "text": "{\"message\": \"GENERATION_NOT_COMPLETED\"}"}
            ]})),
            JuiceFailure::NotCompleted
        );
        assert_eq!(
            failure(json!({"isError": true, "content": [{"type": "text", "text": "boom"}]})),
            JuiceFailure::Unavailable
        );
    }

    #[test]
    fn a_code_is_read_only_as_a_whole_word_and_the_first_one_wins() {
        let failure = |text: &str| code_in_text(text).map(|e| e.failure);
        assert_eq!(failure("NOT_FOUND"), Some(JuiceFailure::NotFound));
        assert_eq!(failure("x: NOT_FOUND."), Some(JuiceFailure::NotFound));
        assert_eq!(failure("MY_NOT_FOUND"), None);
        assert_eq!(failure("NOT_FOUND_AT_ALL"), None);
        assert_eq!(failure("aTIMEOUT"), None);
        assert_eq!(
            failure("TIMEOUT then UNAUTHORIZED"),
            Some(JuiceFailure::Timeout)
        );
        // A later whole-word mention counts when an earlier one is part of a longer word.
        assert_eq!(failure("XTIMEOUT, TIMEOUT"), Some(JuiceFailure::Timeout));
        assert_eq!(failure(""), None);
        for code in CODES {
            assert!(JuiceFailure::from_code(code).is_some(), "{code}");
        }
    }

    #[test]
    fn find_error_reads_both_shapes_and_ignores_others() {
        assert_eq!(
            find_error(&json!({"code": "NOT_FOUND"})).unwrap().failure,
            JuiceFailure::NotFound
        );
        assert!(find_error(&json!({"code": 12})).is_none());
        assert!(find_error(&json!({"code": "NEW_CODE"})).is_none());
        assert!(find_error(&Value::Null).is_none());
    }
}
