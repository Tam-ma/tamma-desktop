//! A devrun's account wait belongs to the owning workflow, including through a debug hand-off.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use common::Harness;
use serde_json::json;
use std::sync::Arc;
use tamma_workflows::devruns::{coding, debug, stages::ScriptedDevAgent, DevStart, Kind};
use tamma_workflows::ports::PortError;

#[test]
fn a_child_limit_wait_is_visible_on_its_owning_workflow_and_wakes_that_workflow() {
    for kind in [Kind::Debug, Kind::Coding] {
        let (mut h, repo) = Harness::new().with_git();
        let agent = ScriptedDevAgent::new();
        h.dev_agent = Some(agent.clone());
        let wf = h.open();
        wf.set_kicker(Arc::new(|_| {}));
        let work = wf
            .workflow_start(
                json!({"definition_id":"adl.plan","project_id":"shop","wait":false}),
                "local:test",
            )
            .unwrap();
        let work = work["workflow_id"].as_str().unwrap();
        let spec = DevStart {
            kind,
            project_id: "shop".into(),
            thread_id: None,
            work_workflow_id: work.into(),
            work_stage: "implement".into(),
            parent_run_id: None,
            request: "Check invoices".into(),
            labels: vec![],
            worktree: repo,
            origin: "chat".into(),
            request_id: None,
            test_command: None,
            lint_command: None,
            base_oid: None,
            single_session: false,
            direct_fix_reason: None,
        };
        let id = wf.devrun_start(&spec).unwrap();
        let stage = match kind {
            Kind::Coding => coding::DESIGN,
            Kind::Debug => {
                // Persist the parent relationship a coding-to-debug hand-off has on restart.
                let parent = wf
                    .devrun_start(&DevStart {
                        kind: Kind::Coding,
                        work_stage: "parent".into(),
                        ..spec
                    })
                    .unwrap();
                let db =
                    rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
                db.execute(
                    "UPDATE dev_runs SET work_workflow_id=NULL,parent_run_id=?2 WHERE run_id=?1",
                    rusqlite::params![id, parent],
                )
                .unwrap();
                debug::INTAKE
            }
        };
        let reset = h.clock_now() + 4_000;
        let limits =
            json!({"resumes_at_ms":reset,"accounts":[{"id":"billing","resets_at_ms":reset}]});
        agent.fail(kind, stage, PortError::waiting_for_limits(&limits));
        wf.devrun_drive(&id).unwrap();
        let reopened = h.open();
        let saved = common::status(&reopened, work);
        assert_eq!(saved["status"], "waiting", "{kind:?}: {saved}");
        assert_eq!(
            reopened
                .oldest_limits_wait_on("billing")
                .unwrap()
                .map(|(_, id)| id),
            Some(work.to_owned())
        );
        assert!(reopened
            .oldest_limits_wait_on("unrelated")
            .unwrap()
            .is_none());
        assert!(reopened.limits_tick(&|_| false).unwrap().is_empty());
        reopened.set_kicker(Arc::new(|_| {}));
        h.clock.advance(4_000);
        assert!(reopened.limits_tick(&|_| false).unwrap().is_empty());
        assert_eq!(
            reopened
                .limits_tick(&|accounts| accounts == ["billing"])
                .unwrap(),
            [work]
        );
        assert_eq!(common::status(&reopened, work)["status"], "running");
    }
}
