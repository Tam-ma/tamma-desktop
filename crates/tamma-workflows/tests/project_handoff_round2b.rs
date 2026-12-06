//! The chat tool result and the receiving thread must agree about work handed off.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use common::Harness;
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tamma_workflows::{
    handoff::{HostProject, HostThread, ProjectHost, Workspace},
    ports::{ChatReply, ToolCall},
    Result, WorkflowError, Workflows,
};

#[derive(Debug)]
struct Projects {
    root: PathBuf,
    opened: Mutex<Vec<(HostThread, Workspace)>>,
}
impl ProjectHost for Projects {
    fn projects(&self) -> Result<Vec<HostProject>> {
        Ok(vec![HostProject {
            id: "api".into(),
            title: "Invoice API".into(),
            workspace_root: self.root.join("api"),
        }])
    }
    fn register(&self, _: &Path) -> Result<HostProject> {
        Err(WorkflowError::internal("registration service offline"))
    }
    fn default_folder(&self, title: &str) -> Result<PathBuf> {
        Ok(self.root.join(title))
    }
    fn create_thread(
        &self,
        project_id: &str,
        title: &str,
        _: &str,
        workspace: &Workspace,
    ) -> Result<HostThread> {
        let mut opened = self.opened.lock().unwrap();
        let thread = HostThread {
            thread_id: format!("invoice-{}", opened.len() + 1),
            project_id: project_id.into(),
            title: title.into(),
            work_state: "ready".into(),
        };
        opened.push((thread.clone(), workspace.clone()));
        Ok(thread)
    }
    fn thread(&self, id: &str) -> Result<Option<HostThread>> {
        Ok(self
            .opened
            .lock()
            .unwrap()
            .iter()
            .find(|(t, _)| t.thread_id == id)
            .map(|(t, _)| t.clone()))
    }
    fn project_thread(&self, _: &str) -> Result<Option<String>> {
        Ok(None)
    }
}
fn call(h: &Harness, wf: &Workflows, name: &str, args: Value) -> Value {
    h.chat.push(ChatReply {
        models: Default::default(),
        text: String::new(),
        tool_calls: vec![ToolCall {
            tool: name.into(),
            args,
        }],
        provider_instance_id: Some("scripted".into()),
        output_tokens: 1,
    });
    wf.orc_chat(
        json!({"project_id":"invoices","text":"Run the requested operation."}),
        "local:test",
    )
    .unwrap()["tool_results"][0]
        .clone()
}

#[test]
fn an_idempotent_thread_launch_keeps_one_checkout_and_one_message_after_restart() {
    let h = Harness::new();
    let host = Arc::new(Projects {
        root: h.base.clone(),
        opened: Mutex::new(Vec::new()),
    });
    let open = || {
        let wf = h.open();
        wf.set_project_host(host.clone());
        wf.set_waker(Arc::new(|_, _| {}));
        wf
    };
    let wf = open();
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    let args = json!({"projectId":"api","title":"Invoice lookup","message":"Add the invoice lookup field.","clientRequestId":"work-invoices","workspaceStrategy":{"type":"worktree","baseRef":" refs/heads/invoices "}});
    let first = call(&h, &wf, "thread_launch", args.clone());
    assert_eq!(first["status"], "completed", "{first}");
    let id = first["result"]["threadId"].as_str().unwrap();
    drop(wf);
    let wf = open();
    let retry = call(&h, &wf, "thread_launch", args);
    assert_eq!(retry["result"]["replayed"], true, "{retry}");
    assert_eq!(retry["result"]["threadId"], id);
    let list = host.opened.lock().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(
        list[0].1,
        Workspace::Worktree {
            base_ref: "refs/heads/invoices".into()
        }
    );
    drop(list);
    let read = call(&h, &wf, "thread_read", json!({"threadId":id}));
    let payload = read["result"].to_string();
    assert!(payload.contains("Add the invoice lookup field."), "{read}");
    assert!(
        payload.contains("opened by Tamma in project invoices"),
        "{read}"
    );
    assert_eq!(read["result"]["handoff"]["fromProjectId"], "invoices");
}

#[test]
fn handoff_errors_reach_the_chat_without_recording_a_thread_or_starting_a_clone() {
    let h = Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    let unavailable = call(&h, &wf, "project_list", json!({}));
    assert_eq!(unavailable["reason"], "Projects are not available here.");
    let host = Arc::new(Projects {
        root: h.base.clone(),
        opened: Mutex::new(Vec::new()),
    });
    wf.set_project_host(host.clone());
    let file = h.base.join("file");
    std::fs::write(&file, "keep").unwrap();
    let occupied = h.base.join("occupied");
    std::fs::create_dir(&occupied).unwrap();
    std::fs::write(occupied.join("readme"), "keep").unwrap();
    let launch = json!({"projectId":"api","title":"Lookup","message":"Add lookup"});
    for (tool, args, why) in [
        (
            "project_clone",
            json!({"destinationPath":occupied}),
            "repository",
        ),
        (
            "project_clone",
            json!({"repository":"sample/invoices","destinationPath":occupied}),
            "empty",
        ),
        (
            "project_clone",
            json!({"repository":"sample/invoices","destinationPath":file.join("nested").join("repo")}),
            "folder",
        ),
        (
            "project_create",
            json!({"title":"Invoices","workspaceRoot":file.join("child"),"createWorkspaceRootIfMissing":true}),
            "folder",
        ),
        (
            "project_create",
            json!({"title":"Can register"}),
            "Could not add that folder",
        ),
        (
            "thread_send",
            json!({"threadId":"gone","message":"Lookup"}),
            "No thread",
        ),
        ("thread_read", json!({"threadId":"gone"}), "No thread"),
        ("thread_wait", json!({"threadId":"gone"}), "No hand-off"),
        (
            "thread_launch",
            {
                let mut a = launch.clone();
                a["projectId"] = json!("gone");
                a
            },
            "No project",
        ),
        (
            "thread_launch",
            {
                let mut a = launch.clone();
                a["fromIssue"] = json!("unrecognized invoice reference");
                a
            },
            "issue reference",
        ),
        (
            "thread_launch",
            {
                let mut a = launch.clone();
                a["workspaceStrategy"] = json!({"type":"worktree","baseRef":"invoice lookup"});
                a
            },
            "git ref",
        ),
    ] {
        let result = call(&h, &wf, tool, args);
        assert_eq!(result["status"], "failed", "{tool}: {result}");
        assert!(
            result["reason"].as_str().unwrap().contains(why),
            "{tool}: {result}"
        );
    }
    assert!(host.opened.lock().unwrap().is_empty());
    assert_eq!(
        std::fs::read_to_string(occupied.join("readme")).unwrap(),
        "keep"
    );
}
