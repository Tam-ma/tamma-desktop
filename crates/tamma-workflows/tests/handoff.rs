//! Cross-project hand-off: a project's Tamma opens a thread in another project with
//! `thread_launch`, the other project's Tamma owns the work and reports back with
//! `thread_send`, and the issue that waited on it is blocked until the result is `done`.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use common::Harness;
use serde_json::{json, Value};
use tamma_workflows::handoff::{HostProject, HostThread, ProjectHost, Workspace};
use tamma_workflows::issues::{Issue, RecordingIssues, Tracker};
use tamma_workflows::ports::{ChatReply, ToolCall};
use tamma_workflows::tools::ToolCaller;
use tamma_workflows::Workflows;

const BRIEF_CANARY: &str = "CANARY_BRIEF_TEXT";
const NOTE_CANARY: &str = "CANARY_NOTE_TEXT";

/// Projects and threads in memory: `web` (A) and `api` (B).
#[derive(Debug, Default)]
struct FakeHost {
    projects: Mutex<Vec<HostProject>>,
    threads: Mutex<Vec<(HostThread, Workspace)>>,
}

impl ProjectHost for FakeHost {
    fn projects(&self) -> tamma_workflows::Result<Vec<HostProject>> {
        Ok(self.projects.lock().unwrap().clone())
    }
    fn register(&self, folder: &Path) -> tamma_workflows::Result<HostProject> {
        let p = HostProject {
            id: format!("p-{}", self.projects.lock().unwrap().len()),
            title: folder.file_name().unwrap().to_string_lossy().into_owned(),
            workspace_root: folder.to_path_buf(),
        };
        self.projects.lock().unwrap().push(p.clone());
        Ok(p)
    }
    fn default_folder(&self, title: &str) -> tamma_workflows::Result<PathBuf> {
        let first = self.projects.lock().unwrap()[0].workspace_root.clone();
        Ok(first.parent().unwrap().join(title.replace(' ', "-")))
    }
    fn create_thread(
        &self,
        project_id: &str,
        title: &str,
        _task: &str,
        workspace: &Workspace,
    ) -> tamma_workflows::Result<HostThread> {
        let t = HostThread {
            thread_id: format!("thread-{project_id}-{}", self.threads.lock().unwrap().len()),
            project_id: project_id.into(),
            title: title.into(),
            work_state: "idle".into(),
        };
        self.threads
            .lock()
            .unwrap()
            .push((t.clone(), workspace.clone()));
        Ok(t)
    }
    fn thread(&self, thread_id: &str) -> tamma_workflows::Result<Option<HostThread>> {
        if let Some(project) = thread_id.strip_prefix("chat-") {
            return Ok(Some(HostThread {
                thread_id: thread_id.into(),
                project_id: project.into(),
                title: "Project chat".into(),
                work_state: "idle".into(),
            }));
        }
        Ok(self
            .threads
            .lock()
            .unwrap()
            .iter()
            .find(|(t, _)| t.thread_id == thread_id)
            .map(|(t, _)| t.clone()))
    }
    fn project_thread(&self, project_id: &str) -> tamma_workflows::Result<Option<String>> {
        Ok(Some(format!("chat-{project_id}")))
    }
}

struct Fx {
    h: Harness,
    wf: Workflows,
    host: Arc<FakeHost>,
    issues: Arc<RecordingIssues>,
    woken: Arc<Mutex<Vec<(String, String)>>>,
}

fn repo(h: &Harness, name: &str, slug: &str) -> PathBuf {
    let dir = h.base.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    common::git(&dir, &["init", "-q", "-b", "main"]);
    let origin = format!("https://github.com/{slug}.git");
    common::git(&dir, &["remote", "add", "origin", &origin]);
    dir
}

fn fx() -> Fx {
    let h = Harness::new();
    let wf = h.open();
    let web = repo(&h, "web", "acme/web");
    let api = repo(&h, "api", "acme/api");
    let host = Arc::new(FakeHost::default());
    host.projects.lock().unwrap().extend([
        HostProject {
            id: "web".into(),
            title: "Web".into(),
            workspace_root: web.clone(),
        },
        HostProject {
            id: "api".into(),
            title: "API".into(),
            workspace_root: api.clone(),
        },
    ]);
    wf.set_project_host(host.clone());
    let folders = host.clone();
    wf.set_project_repos(Arc::new(move |p| {
        Ok(folders
            .projects
            .lock()
            .unwrap()
            .iter()
            .filter(|x| x.id == p)
            .map(|x| x.workspace_root.clone())
            .collect())
    }));
    let issues = RecordingIssues::new();
    issues.add(issue("acme/web#12"));
    wf.set_issue_tracker(issues.clone());
    let woken = Arc::new(Mutex::new(Vec::new()));
    let sink = woken.clone();
    wf.set_waker(Arc::new(move |project: String, message: String| {
        sink.lock().unwrap().push((project, message));
    }));
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    Fx {
        h,
        wf,
        host,
        issues,
        woken,
    }
}

fn issue(reference: &str) -> Issue {
    Issue {
        tracker: Tracker::Github,
        reference: reference.into(),
        title: "Show invoices".into(),
        body: "Needs the API.".into(),
        state: "open".into(),
        labels: vec![],
        comments: vec![],
        linked_prs: vec![],
        url: String::new(),
        updated_at: "2026-12-01T00:00:00Z".into(),
        parent: None,
        children: vec![],
        triaging: false,
        blocked: false,
        source_alert: None,
    }
}

/// One turn of `project`'s Tamma that calls `tool` with `args`, then answers.
fn turn(f: &Fx, project: &str, tool: &str, args: Value) -> Value {
    f.h.chat.push(ChatReply {
        models: Default::default(),
        text: String::new(),
        tool_calls: vec![ToolCall {
            tool: tool.into(),
            args,
        }],
        provider_instance_id: Some("scripted".into()),
        output_tokens: 1,
    });
    let out =
        f.wf.orc_chat(
            json!({"text": "Go ahead.", "project_id": project}),
            "local:test",
        )
        .unwrap();
    out["tool_results"][0].clone()
}

fn blocked(f: &Fx) -> bool {
    let caller = ToolCaller::Tamma {
        project_id: "web".into(),
        orc_id: "orc-test".into(),
    };
    let out =
        f.wf.builtin_tool_call(&caller, "issue.read", json!({"issue": "#12"}))
            .unwrap();
    out["result"]["blocked"].as_bool().unwrap()
}

fn last_wake(f: &Fx) -> (String, String) {
    f.woken.lock().unwrap().last().cloned().unwrap()
}

fn handoff_events(f: &Fx) -> String {
    let events: Vec<Value> =
        f.h.events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| {
                e.event_type.starts_with("ORC.HANDOFF.") || e.event_type.starts_with("ORC.TOOL.")
            })
            .map(|e| json!({"type": e.event_type, "payload": e.payload}))
            .collect();
    serde_json::to_string(&events).unwrap()
}

#[test]
fn a_hand_off_runs_in_the_other_project_and_its_result_unblocks_the_issue() {
    let f = fx();
    assert!(!blocked(&f));
    let launched = turn(
        &f,
        "web",
        "thread_launch",
        json!({"projectId": "api", "title": "Invoices endpoint",
               "message": format!("Add GET /invoices. Why: the web invoices page needs it. {BRIEF_CANARY}"),
               "fromIssue": "#12"}),
    );
    assert_eq!(launched["status"], "completed", "{launched}");
    let thread_id = launched["result"]["threadId"].as_str().unwrap().to_owned();
    assert_eq!(launched["result"]["projectId"], "api");
    // A new thread in the other project, in its own worktree from origin/main.
    let (t, ws) = f.host.threads.lock().unwrap()[0].clone();
    assert_eq!(t.project_id, "api");
    assert_eq!(
        ws,
        Workspace::Worktree {
            base_ref: "origin/main".into()
        }
    );
    // The other project's Tamma is woken with the brief; the issue waits on it.
    let (to, wake) = last_wake(&f);
    assert_eq!(to, "api");
    assert!(blocked(&f), "the issue waits on the hand-off");

    // The API project's Tamma runs its own turn, labelled with who sent the work.
    f.h.chat.push(ChatReply {
        models: Default::default(),
        text: String::new(),
        tool_calls: vec![ToolCall {
            tool: "thread_send".into(),
            args: json!({"threadId": thread_id, "message": format!("Finished. {NOTE_CANARY}"),
                         "result": {"outcome": "done", "issue": "acme/api#3", "pr": "acme/api#4",
                                    "head": "abc1234", "merged": true, "checks": "passing"}}),
        }],
        provider_instance_id: Some("scripted".into()),
        output_tokens: 1,
    });
    let out = f.wf.orc_wake("api", &wake).unwrap();
    assert_eq!(out["tool_results"][0]["status"], "completed", "{out}");
    let calls = f.h.chat.calls();
    let api_turn = calls.iter().rev().find(|c| c.project_id == "api").unwrap();
    assert!(api_turn.prompt.contains("From Tamma in project Web"));
    assert!(api_turn.prompt.contains(BRIEF_CANARY));
    assert!(
        api_turn
            .prompt
            .contains(&format!("thread_send to thread {thread_id} (this thread)")),
        "the brief says how to report back"
    );

    // Done: the issue is free again and the web project's Tamma continues.
    assert!(!blocked(&f));
    let (to, report) = last_wake(&f);
    assert_eq!(to, "web");
    f.wf.orc_wake("web", &report).unwrap();
    let web_turn = f.h.chat.calls().last().unwrap().clone();
    assert_eq!(web_turn.project_id, "web");
    assert!(web_turn.prompt.contains("From Tamma in project API"));
    assert!(web_turn
        .prompt
        .contains("Result: done, issue acme/api#3, PR acme/api#4"));
    assert!(web_turn.prompt.contains("no longer waits"));

    // thread_wait and thread_read see the result.
    let waited = turn(&f, "web", "thread_wait", json!({"threadId": thread_id}));
    assert_eq!(waited["result"]["status"], "completed", "{waited}");
    assert_eq!(waited["result"]["result"]["pr"], "acme/api#4");
    let read = turn(&f, "web", "thread_read", json!({"threadId": thread_id}));
    assert_eq!(read["result"]["handoff"]["status"], "completed", "{read}");
    assert!(read["result"]["items"].as_array().unwrap().len() >= 2);

    // Events carry ids and outcomes only: no brief or note text.
    let events = handoff_events(&f);
    assert!(events.contains("ORC.HANDOFF.OPENED"), "{events}");
    assert!(
        events.contains("\"fromIssue\":\"acme/web#12\""),
        "a bare #12 is stored in full: {events}"
    );
    assert!(events.contains("ORC.HANDOFF.REPORTED"), "{events}");
    assert!(
        !events.contains(BRIEF_CANARY) && !events.contains(NOTE_CANARY),
        "{events}"
    );
    assert!(
        !events.contains(&*f.h.base.to_string_lossy()),
        "no paths: {events}"
    );
    assert!(f.issues.updates().is_empty());
}

#[test]
fn needs_you_or_failed_keeps_the_issue_waiting() {
    let f = fx();
    let launched = turn(
        &f,
        "web",
        "thread_launch",
        json!({"projectId": "api", "title": "Invoices endpoint", "message": "Add it.",
               "fromIssue": "acme/web#12", "workspaceStrategy": {"type": "root"}}),
    );
    assert_eq!(launched["status"], "completed", "{launched}");
    assert_eq!(f.host.threads.lock().unwrap()[0].1, Workspace::Root);
    let thread_id = launched["result"]["threadId"].as_str().unwrap().to_owned();
    let sent = turn(
        &f,
        "api",
        "thread_send",
        json!({"threadId": thread_id, "message": "I need a database password from the person.",
               "result": {"outcome": "needs-you"}}),
    );
    assert_eq!(sent["status"], "completed", "{sent}");
    assert!(blocked(&f), "still waiting");
    let waited = turn(&f, "web", "thread_wait", json!({"threadId": thread_id}));
    assert_eq!(waited["result"]["status"], "needs-you");
    let (_, report) = last_wake(&f);
    f.wf.orc_wake("web", &report).unwrap();
    assert!(f
        .h
        .chat
        .calls()
        .last()
        .unwrap()
        .prompt
        .contains("still waits on this. Tell the person"));

    // A plain message changes nothing; a later `done` settles it; nothing after `done`.
    let reported = |f: &Fx| handoff_events(f).matches("ORC.HANDOFF.REPORTED").count();
    let before = reported(&f);
    let note = turn(
        &f,
        "api",
        "thread_send",
        json!({"threadId": thread_id, "message": "Still waiting on the password."}),
    );
    assert_eq!(note["status"], "completed", "{note}");
    assert_eq!(reported(&f), before);
    assert!(blocked(&f));
    let done = turn(
        &f,
        "api",
        "thread_send",
        json!({"threadId": thread_id, "message": "Got it, done.", "result": {"outcome": "done"}}),
    );
    assert_eq!(done["status"], "completed", "{done}");
    assert!(!blocked(&f), "needs-you then done unblocks");
    let again = turn(
        &f,
        "api",
        "thread_send",
        json!({"threadId": thread_id, "message": "Oops.", "result": {"outcome": "failed"}}),
    );
    assert_eq!(again["status"], "failed", "{again}");
    assert!(!blocked(&f));
}

#[test]
fn only_the_hand_off_thread_reports_its_result() {
    let f = fx();
    let launched = turn(
        &f,
        "web",
        "thread_launch",
        json!({"projectId": "api", "title": "Invoices endpoint", "message": "Add it.",
               "fromIssue": "#12"}),
    );
    let thread_id = launched["result"]["threadId"].as_str().unwrap().to_owned();
    for (project, to) in [
        // The project's chat thread is not the hand-off thread.
        ("api", "chat-web"),
        // Another project cannot settle it.
        ("ops", thread_id.as_str()),
        // Nor can the project that opened it.
        ("web", thread_id.as_str()),
    ] {
        let out = turn(
            &f,
            project,
            "thread_send",
            json!({"threadId": to, "message": "Done.", "result": {"outcome": "done"}}),
        );
        assert_eq!(out["status"], "failed", "{project} -> {to}: {out}");
        assert!(blocked(&f), "{project} -> {to}");
    }
    // Only short references are taken: a Linear link or a path never reaches the event.
    for (field, value) in [
        ("issue", "https://linear.app/acme/issue/ENG-12/fix-login"),
        ("pr", "/home/someone/secret-notes.md"),
    ] {
        let out = turn(
            &f,
            "api",
            "thread_send",
            json!({"threadId": thread_id, "message": "Done.",
                   "result": {"outcome": "done", field: value}}),
        );
        assert_eq!(out["status"], "failed", "{field}: {out}");
        assert!(blocked(&f));
        let events = handoff_events(&f);
        assert!(
            !events.contains("linear.app") && !events.contains("secret-notes"),
            "{events}"
        );
    }
    let linked = turn(
        &f,
        "api",
        "thread_send",
        json!({"threadId": thread_id, "message": "Done.",
               "result": {"outcome": "needs-you", "pr": "https://github.com/acme/api/pull/4"}}),
    );
    assert_eq!(linked["status"], "completed", "{linked}");
    assert!(handoff_events(&f).contains("\"pr\":\"acme/api#4\""));
    // The opener may still send a follow-up message (no result) to the hand-off thread.
    let follow = turn(
        &f,
        "web",
        "thread_send",
        json!({"threadId": thread_id, "message": "Also add paging."}),
    );
    assert_eq!(follow["status"], "completed", "{follow}");
    assert_eq!(last_wake(&f).0, "api");
}

#[test]
fn hand_off_tools_stay_inside_their_rules() {
    let f = fx();
    // Not to its own project.
    let own = turn(
        &f,
        "web",
        "thread_launch",
        json!({"projectId": "web", "title": "x", "message": "y"}),
    );
    assert_eq!(own["status"], "failed", "{own}");
    // No sign-in details in a clone address, and never into the project itself.
    let web = f.h.base.join("web");
    let creds = turn(
        &f,
        "web",
        "project_clone",
        json!({"remoteUrl": "https://someone:pw@github.com/acme/x.git",
               "destinationPath": f.h.base.join("x")}),
    );
    assert_eq!(creds["status"], "failed", "{creds}");
    let inside = turn(
        &f,
        "web",
        "project_clone",
        json!({"repository": "acme/x", "destinationPath": web.join("vendor/x")}),
    );
    assert_eq!(inside["status"], "failed", "{inside}");
    for url in [
        "ext::sh -c touch% /tmp/x",
        "git+https://github.com/acme/x.git",
        "https://github.com/acme/x.git?u=1",
        "https://github.com/acme/x.git#main",
        "http://github.com/acme/x.git",
        "ssh://someone@github.com/acme/x.git",
        "file:///etc",
        "/srv/repos/x",
    ] {
        let out = turn(
            &f,
            "web",
            "project_clone",
            json!({"remoteUrl": url, "destinationPath": f.h.base.join("x")}),
        );
        assert_eq!(out["status"], "failed", "{url}: {out}");
    }
    // A failed clone says so in fixed words: git's own output never reaches an event.
    let dest = f.h.base.join("never-cloned");
    let failed = turn(
        &f,
        "web",
        "project_clone",
        json!({"remoteUrl": "https://127.0.0.1:1/acme/x.git", "destinationPath": dest}),
    );
    assert_eq!(
        failed["reason"],
        "Could not clone that repository. Check the address, and that git can sign in to it.",
        "{failed}"
    );
    assert!(!handoff_events(&f).contains("never-cloned"));
    // A new project never goes around, inside or onto a project, or into Tamma's data.
    for root in [
        f.h.base.clone(),
        f.h.base.join("api"),
        f.h.base.join("api/sub"),
        f.h.base.join("state/workflows/x"),
    ] {
        let out = turn(
            &f,
            "web",
            "project_create",
            json!({"title": "Elsewhere", "workspaceRoot": root, "createWorkspaceRootIfMissing": true}),
        );
        assert_eq!(out["status"], "failed", "{}: {out}", root.display());
    }
    // Below its level the person decides: nothing is created.
    f.wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();
    let asked = turn(&f, "web", "project_create", json!({"title": "Billing"}));
    assert_eq!(asked["status"], "approval_required", "{asked}");
    assert_eq!(asked["action_key"], "tool:project.create");
    assert!(!f.h.base.join("Billing").exists());
    // Reads run at the default level.
    let listed = turn(&f, "web", "project_list", json!({}));
    assert_eq!(listed["status"], "completed", "{listed}");
    assert_eq!(
        listed["result"]["projects"],
        json!([{"id": "web", "title": "Web"}, {"id": "api", "title": "API"}])
    );
}

#[test]
fn project_create_makes_a_git_repository_only_when_asked() {
    let f = fx();
    // The default: a plain folder, no repository.
    let plain = turn(&f, "web", "project_create", json!({"title": "Plain"}));
    assert_eq!(plain["status"], "completed", "{plain}");
    assert_eq!(plain["result"]["git"], false);
    assert!(!f.h.base.join("Plain/.git").exists());
    let no = turn(
        &f,
        "web",
        "project_create",
        json!({"title": "Also-plain", "git": false}),
    );
    assert_eq!(no["status"], "completed", "{no}");
    assert!(!f.h.base.join("Also-plain/.git").exists());

    // With `git`: `git init` only, no commit, README or other file.
    let made = turn(
        &f,
        "web",
        "project_create",
        json!({"title": "Ledger", "git": true}),
    );
    assert_eq!(made["status"], "completed", "{made}");
    assert_eq!(made["result"]["git"], true, "{made}");
    let folder = f.h.base.join("Ledger");
    assert!(folder.join(".git").is_dir());
    let names: Vec<_> = std::fs::read_dir(&folder)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, [".git"]);
    let head = std::process::Command::new("git")
        .current_dir(&folder)
        .args(["rev-parse", "--verify", "--quiet", "HEAD"])
        .output()
        .unwrap();
    assert!(!head.status.success(), "no commit");

    // A folder inside a repository is added, but no repository is made in it: the result
    // says so plainly, without a path.
    let outer = f.h.base.join("outer");
    std::fs::create_dir_all(&outer).unwrap();
    common::git(&outer, &["init", "-q"]);
    let inside = outer.join("inner");
    let refused = turn(
        &f,
        "web",
        "project_create",
        json!({"title": "Inner", "workspaceRoot": inside,
               "createWorkspaceRootIfMissing": true, "git": true}),
    );
    assert_eq!(refused["status"], "completed", "{refused}");
    assert_eq!(refused["result"]["git"], false, "{refused}");
    let why = refused["result"]["gitError"].as_str().unwrap();
    assert!(why.contains("inside a Git repository"), "{why}");
    assert!(!why.contains('/'), "{why}");
    assert!(!inside.join(".git").exists());

    // A folder that already is a repository: what was asked for, said plainly, left as it is.
    let kept = f.h.base.join("kept");
    std::fs::create_dir_all(&kept).unwrap();
    common::git(&kept, &["init", "-q"]);
    let head = std::fs::read_to_string(kept.join(".git/HEAD")).unwrap();
    let already = turn(
        &f,
        "web",
        "project_create",
        json!({"title": "Kept", "workspaceRoot": kept, "git": true}),
    );
    assert_eq!(already["status"], "completed", "{already}");
    assert_eq!(already["result"]["git"], true, "{already}");
    assert!(already["result"].get("gitError").is_none(), "{already}");
    let note = already["result"]["gitNote"].as_str().unwrap();
    assert!(note.contains("already a Git repository"), "{note}");
    assert!(!note.contains('/'), "{note}");
    assert_eq!(
        std::fs::read_to_string(kept.join(".git/HEAD")).unwrap(),
        head
    );

    // Below its level, the person decides first: nothing is made.
    f.wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();
    let asked = turn(
        &f,
        "web",
        "project_create",
        json!({"title": "Asked", "git": true}),
    );
    assert_eq!(asked["status"], "approval_required", "{asked}");
    assert!(!f.h.base.join("Asked").exists());
}

/// Saves one action's level (`min`) or an "off" the way an older Tamma did (now ignored),
/// keeping the rest of the policy.
fn set_action(f: &Fx, key: &str, min: Option<u8>, enabled: Option<bool>) {
    let conn =
        rusqlite::Connection::open(f.h.base.join("state/workflows/workflows.sqlite")).unwrap();
    let body: String = conn
        .query_row("SELECT body FROM policy WHERE id = 1", [], |r| r.get(0))
        .unwrap();
    let mut policy: tamma_workflows::governance::AutonomyPolicy =
        serde_json::from_str(&body).unwrap();
    policy.action_assignments.retain(|a| a.action_key != key);
    policy
        .action_assignments
        .push(tamma_workflows::governance::ActionAssignment {
            action_key: key.into(),
            min_autonomy: min,
            enabled,
        });
    conn.execute(
        "UPDATE policy SET body = ?1 WHERE id = 1",
        [serde_json::to_string(&policy).unwrap()],
    )
    .unwrap();
}

#[test]
fn project_create_with_git_is_decided_on_built_in_levels_not_saved_ones() {
    let f = fx();
    // At 90 both project_create (85) and git.init (25) run by themselves.
    f.wf.governance_dial_set(json!({"value": 90}), "local:test")
        .unwrap();
    // A per-action level saved by an older Tamma neither holds git.init back...
    set_action(&f, "git.init", Some(100), None);
    let held = turn(
        &f,
        "web",
        "project_create",
        json!({"title": "Held", "git": true}),
    );
    assert_eq!(held["status"], "completed", "{held}");
    assert!(f.h.base.join("Held/.git").exists(), "{held}");
    // ...nor does a saved "off" refuse it: custom levels are ignored.
    set_action(&f, "git.init", None, Some(false));
    let off = turn(
        &f,
        "web",
        "project_create",
        json!({"title": "Off", "git": true}),
    );
    assert_eq!(off["status"], "completed", "{off}");
    assert!(f.h.base.join("Off/.git").exists(), "{off}");
    // ...and a saved low level never lets the call run below its built-in level.
    set_action(&f, "git.init", Some(0), None);
    set_action(&f, "project.create", Some(0), None);
    f.wf.governance_dial_set(json!({"value": 84}), "local:test")
        .unwrap();
    let asked = turn(
        &f,
        "web",
        "project_create",
        json!({"title": "Asked", "git": true}),
    );
    assert_eq!(asked["status"], "approval_required", "{asked}");
    assert!(!f.h.base.join("Asked").exists());
}

#[test]
fn project_create_makes_a_plain_empty_folder_next_to_the_others_and_registers_it() {
    let f = fx();
    let made = turn(&f, "web", "project_create", json!({"title": "Billing"}));
    assert_eq!(made["status"], "completed", "{made}");
    let folder = f.h.base.join("Billing");
    // A plain, empty folder: no Git repository, no README, no commit.
    assert!(folder.is_dir());
    assert!(!folder.join(".git").exists());
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
    assert_eq!(made["result"]["title"], "Billing");
    assert!(made["result"].get("commitError").is_none(), "{made}");
    // It is listed among the projects.
    assert!(f
        .host
        .projects
        .lock()
        .unwrap()
        .iter()
        .any(|p| p.workspace_root == tamma_core::paths::canonicalize(&folder).unwrap()));
    let listed = turn(&f, "web", "project_list", json!({}));
    assert!(
        listed["result"]["projects"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["title"] == "Billing"),
        "{listed}"
    );
    // A folder named outright and made on request is plain too.
    let named = f.h.base.join("Ledger");
    let out = turn(
        &f,
        "web",
        "project_create",
        json!({"title": "Ledger", "workspaceRoot": named, "createWorkspaceRootIfMissing": true}),
    );
    assert_eq!(out["status"], "completed", "{out}");
    assert!(named.is_dir() && !named.join(".git").exists());
    assert_eq!(std::fs::read_dir(&named).unwrap().count(), 0);
    let again = turn(&f, "web", "project_create", json!({"title": "Billing"}));
    assert_eq!(again["status"], "failed", "{again}");
}
