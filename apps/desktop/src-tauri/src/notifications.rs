//! Only live background events produce notifications. Keep private agent output
//! inside the window and route the click using the committed thread identifier.
use crate::ipc::{self, ShellEvent};
use serde_json::Value;
use tauri::{AppHandle, Manager, Runtime};

fn notice(event: &Value) -> Option<(String, String)> {
    if event["type"] == "WORKFLOW.STAGE.FAILED" {
        let p = &event["payload"];
        let target = format!("{}:{}", p["workflow_id"].as_str()?, p["stage_id"].as_str()?);
        let message = p["failure"]["message"]
            .as_str()
            .unwrap_or("A workflow stage failed.");
        let code = p["failure"]["code"]
            .as_str()
            .unwrap_or("WORKFLOW.STAGE.FAILED");
        return Some((
            target,
            tamma_core::redact::sanitize(&format!("{message} ({code})"), 256),
        ));
    }
    let thread = event.pointer("/payload/threadId")?.as_str()?;
    let body = match event["type"].as_str()? {
        "THREAD.TURN.COMPLETED" => "An agent finished",
        "THREAD.STATE.CHANGED"
            if event.pointer("/payload/to")?.as_str()? == "waiting_for_approval" =>
        {
            "An agent needs your decision"
        }
        _ => return None,
    };
    Some((thread.to_owned(), body.to_owned()))
}

fn live_notice(event: &Value, after: u64, hidden: bool) -> Option<(String, String)> {
    if hidden && crate::daemon_client::seq_of(event.get("seq")).unwrap_or(0) > after {
        notice(event)
    } else {
        None
    }
}

fn hidden<R: Runtime>(app: &AppHandle<R>) -> bool {
    app.get_webview_window("main")
        .and_then(|w| w.is_visible().ok())
        == Some(false)
}

pub fn background_events<R: Runtime>(app: &AppHandle<R>, events: &[Value], after: u64) {
    background_events_with(app, events, after, hidden, present);
}

pub(crate) fn background_events_with<R: Runtime>(
    app: &AppHandle<R>,
    events: &[Value],
    after: u64,
    hidden: fn(&AppHandle<R>) -> bool,
    present: fn(AppHandle<R>, String, String),
) {
    let background = hidden(app);
    for event in events {
        let Some((id, body)) = live_notice(event, after, background) else {
            continue;
        };
        let app = app.clone();
        let optional = event["type"] == "THREAD.TURN.COMPLETED";
        let params = serde_json::json!({"event_id":event["event_id"],"seq":event["seq"]});
        tauri::async_runtime::spawn(async move {
            if let Some(link) = app.try_state::<std::sync::Arc<crate::daemon_link::DaemonLink>>() {
                if let Some(client) = link.client().await {
                    let result = client
                        .call_with_timeout(
                            "notification.decide",
                            params,
                            std::time::Duration::from_millis(1600),
                        )
                        .await;
                    if optional && matches!(result, Ok(ref reply) if reply["action"] == "quiet") {
                        return;
                    }
                }
            }
            if !hidden(&app) {
                return;
            }
            tauri::async_runtime::spawn_blocking(move || present(app, id, body));
        });
    }
}

fn present<R: Runtime>(app: AppHandle<R>, id: String, body: String) {
    let mut note = notify_rust::Notification::new();
    note.summary("Tamma")
        .body(&body)
        .action("default", "Open Tamma");
    #[cfg(windows)]
    note.app_id(&app.config().identifier);
    if let Ok(handle) = note.show() {
        let _ = handle.wait_for_response(notification_response(app, id));
    }
}

fn notification_response<R: Runtime>(
    app: AppHandle<R>,
    id: String,
) -> impl FnOnce(&notify_rust::NotificationResponse) {
    move |response| {
        if matches!(
            response,
            notify_rust::NotificationResponse::Default
                | notify_rust::NotificationResponse::Action(_)
        ) {
            ipc::show_main_window(&app);
            ipc::emit(&app, &ShellEvent::Thread { id });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn only_new_background_notices_are_candidates() {
        let mut event =
            json!({"type":"THREAD.TURN.COMPLETED","seq":"7","payload":{"threadId":"t"}});
        assert!(live_notice(&event, 6, true).is_some());
        assert!(live_notice(&event, 7, true).is_none());
        assert!(live_notice(&event, 6, false).is_none());
        event["type"] = json!("DECISION.EVALUATE.COMPLETED");
        assert!(live_notice(&event, 6, true).is_none());
    }

    #[test]
    fn failed_stage_opens_its_agent_details() {
        let event = json!({"type":"WORKFLOW.STAGE.FAILED","payload":{
            "workflow_id":"wf","stage_id":"implement",
            "failure":{"code":"IMPLEMENT.TEST_COMMAND.MISSING","message":"Set a test command for this project."}}});
        assert_eq!(
            notice(&event),
            Some((
                "wf:implement".into(),
                "Set a test command for this project. (IMPLEMENT.TEST_COMMAND.MISSING)".into()
            ))
        );
    }

    #[test]
    fn only_finished_turns_and_approval_requests_notify() {
        let mut event =
            json!({"type":"THREAD.STATE.CHANGED","payload":{"threadId":"t","to":"working"}});
        assert_eq!(notice(&event), None);
        event["payload"]["to"] = json!("waiting_for_approval");
        assert_eq!(
            notice(&event),
            Some(("t".into(), "An agent needs your decision".into()))
        );
        event["type"] = json!("THREAD.TURN.COMPLETED");
        assert_eq!(
            notice(&event),
            Some(("t".into(), "An agent finished".into()))
        );
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[test]
fn activating_a_notice_routes_its_thread_to_the_visible_window() {
    use notify_rust::{CloseReason, NotificationResponse as Response};
    use tauri::Listener;
    let app = tauri::test::mock_app();
    let _window = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();
    assert!(!hidden(app.handle()));
    let (tx, rx) = std::sync::mpsc::channel();
    app.listen(ipc::EVENT_CHANNEL, move |event| {
        tx.send(serde_json::from_str::<Value>(event.payload()).unwrap())
            .unwrap();
    });
    for response in [
        Response::Reply("ok".into()),
        Response::Closed(CloseReason::Dismissed),
    ] {
        notification_response(app.handle().clone(), "ignored".into())(&response);
        assert!(rx.try_recv().is_err());
    }
    for response in [Response::Default, Response::Action("open".into())] {
        notification_response(app.handle().clone(), "thread-17".into())(&response);
        assert_eq!(
            rx.try_recv().unwrap(),
            serde_json::json!({"kind":"shell.thread","id":"thread-17"})
        );
    }
}
