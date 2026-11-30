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

pub fn background_events<R: Runtime>(app: &AppHandle<R>, events: &[Value], after: u64) {
    if app
        .get_webview_window("main")
        .and_then(|w| w.is_visible().ok())
        != Some(false)
    {
        return;
    }
    for event in events {
        if crate::daemon_client::seq_of(event.get("seq")).unwrap_or(0) <= after {
            continue;
        }
        let Some((id, body)) = notice(event) else {
            continue;
        };
        let app = app.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let mut note = notify_rust::Notification::new();
            note.summary("Tamma")
                .body(&body)
                .action("default", "Open Tamma");
            #[cfg(windows)]
            note.app_id(&app.config().identifier);
            if let Ok(handle) = note.show() {
                let _ = handle.wait_for_response(|response: &notify_rust::NotificationResponse| {
                    if matches!(
                        response,
                        notify_rust::NotificationResponse::Default
                            | notify_rust::NotificationResponse::Action(_)
                    ) {
                        ipc::show_main_window(&app);
                        ipc::emit(&app, &ShellEvent::Thread { id });
                    }
                });
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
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
