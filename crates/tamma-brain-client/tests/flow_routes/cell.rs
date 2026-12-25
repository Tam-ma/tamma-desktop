//! A stand-in for tamma's brain cell that runs one catalog flow by its own routes: it hands out
//! the steps, judges each receipt, and asks and applies answers the way the cell does. It reads
//! the flow's `tamma:catalogSpec`, so no stage, result or choice is named here.
//!
//! The rules are read from tamma `4f6b6f946`,
//! `apps/tamma-elsa/src/Tamma.ElsaServer/BrainCell/`:
//! - `CatalogFlowPolicy.cs`: `ApplyReceipt`, `FailOrRetry`, `StepFor`, `PendingApprovalOf`.
//! - `CatalogFlowPolicy.Routes.cs`: `Follow`, `FollowGoto`, `RouteHumanResponse`, `KeepsGoing`,
//!   `ApprovesTheAction`, `RouteBudget` (the start of a child flow is not counted here).
//! - `CatalogFlowPolicy.Outputs.cs`: `JudgeOutput`.
//! - `CatalogFlowPolicy.Hashes.cs`: `HashDiffers`, `HashProblem`, `WithLock`, `MatchProblem`.
//! - `CatalogFlowPolicy.NothingToDo.cs` (tamma `314d8b447`): `TakesNothingToDo`, `NothingToCommit`.
//! - `BrainCellBridgeService.cs`: `invalid_choice` and `approval_requires_user`.
//!
//! Each reply carries a new run token. The gateway answers `stale_step` for the token of a step that
//! is past (tamma-brain `2e16fad`, `routes.rs`), and so does the stand-in for all but the newest.
//!
//! Not modelled: a child flow's own run (a `sub_flow` stage counts as completed), the check of
//! `executed_role`, a call's params, `when`, seats, `for_each`, undo and `finally` stages,
//! output rules, report fields other than `enum`, and the cell's refusal to mark
//! a choice that would repeat a change.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{json, Map, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// The one run a stand-in drives.
pub const RUN_ID: &str = "run-routes";

/// How a run ends that has no step left in its flow's `max_steps`.
pub const STEP_BUDGET: &str = "step_budget_exhausted";

/// One answer the cell took: the wait, the picked id exactly as it came, and who answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub wait_id: String,
    pub choice: String,
    pub answered_by: String,
}

struct Ask {
    choices: Map<String, Value>,
    orchestrator: bool,
    reason: String,
}

struct Offered {
    wait_id: String,
    /// Each option's id, and whether the Orchestrator may pick it.
    options: Vec<(String, bool)>,
}

/// A hash a stage locked.
struct Lock {
    sha256: String,
    stage_id: String,
    /// The latest answer of a gate that binds it lets the run go on.
    goes_on: bool,
}

struct End {
    complete: bool,
    /// The flow's own outcome, or the cell's reason.
    outcome: String,
}

struct Cell {
    spec: Value,
    at: usize,
    step_seq: u32,
    wait_seq: u32,
    /// The number of the newest run token.
    token: u32,
    attempts: BTreeMap<String, u64>,
    loops: BTreeMap<String, u64>,
    locks: BTreeMap<String, Lock>,
    ask: Option<Ask>,
    offered: Option<Offered>,
    end: Option<End>,
    /// Replies already given, by `client_request_id`.
    replays: BTreeMap<String, Value>,
    /// How many `respond` replies get lost after the answer was applied.
    lost_replies: u32,
    receipts: Vec<(String, Value)>,
    failures: Vec<(String, String)>,
    answers: Vec<Answer>,
    responds: Vec<Value>,
}

#[derive(Clone)]
pub struct FlowCell {
    pub url: String,
    cell: Arc<Mutex<Cell>>,
}

impl FlowCell {
    /// Serves the flow `spec` (a `tamma:catalogSpec`) on a loopback port.
    pub async fn serve(spec: Value) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let mut cell = Cell {
            spec,
            at: 0,
            step_seq: 0,
            wait_seq: 0,
            token: 0,
            attempts: BTreeMap::new(),
            loops: BTreeMap::new(),
            locks: BTreeMap::new(),
            ask: None,
            offered: None,
            end: None,
            replays: BTreeMap::new(),
            lost_replies: 0,
            receipts: Vec::new(),
            failures: Vec::new(),
            answers: Vec::new(),
            responds: Vec::new(),
        };
        cell.arrive(0);
        let cell = Arc::new(Mutex::new(cell));
        let served = cell.clone();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let Some((path, body)) = read_request(&mut sock).await else {
                    continue;
                };
                let (status, reply) = served.lock().unwrap().handle(&path, &body);
                write_reply(&mut sock, status, &reply).await;
            }
        });
        Self { url, cell }
    }

    fn lock(&self) -> MutexGuard<'_, Cell> {
        self.cell.lock().unwrap()
    }

    /// Loses the next `n` replies to `respond`, after the answer was applied.
    pub fn lose_respond_replies(&self, n: u32) {
        self.lock().lost_replies = n;
    }

    /// The run got a newer token that the client does not have.
    pub fn renew_token_elsewhere(&self) {
        self.lock().token += 1;
    }

    /// Every receipt in order, with the stage it came for.
    pub fn receipts(&self) -> Vec<(String, Value)> {
        self.lock().receipts.clone()
    }

    /// Each step's stage and the `result` its receipt carried.
    pub fn results(&self) -> Vec<(String, Option<String>)> {
        self.receipts()
            .into_iter()
            .map(|(stage, receipt)| (stage, receipt["result"].as_str().map(str::to_owned)))
            .collect()
    }

    /// Why the cell failed an attempt, with its stage.
    pub fn failures(&self) -> Vec<(String, String)> {
        self.lock().failures.clone()
    }

    /// The answers the cell applied.
    pub fn answers(&self) -> Vec<Answer> {
        self.lock().answers.clone()
    }

    /// Every `respond` body that arrived, applied or not.
    pub fn responds(&self) -> Vec<Value> {
        self.lock().responds.clone()
    }

    /// The hash each step's receipt carried, with its stage.
    pub fn hashes(&self) -> Vec<(String, Value)> {
        self.receipts()
            .into_iter()
            .filter(|(_, receipt)| receipt["hashes"].is_object())
            .map(|(stage, receipt)| (stage, receipt["hashes"].clone()))
            .collect()
    }

    /// The outcome the run ended with.
    pub fn outcome(&self) -> Option<String> {
        self.lock().end.as_ref().map(|e| e.outcome.clone())
    }
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

fn error(status: u16, code: &str) -> (u16, Value) {
    (status, json!({"code": code, "message": code}))
}

impl Cell {
    fn stage(&self) -> Value {
        self.spec["stages"][self.at].clone()
    }

    fn run_token(&self) -> String {
        format!("tok-{}", self.token)
    }

    fn handle(&mut self, path: &str, body: &Value) -> (u16, Value) {
        match path {
            "/v1/workflows/start" => {
                let first = self.decision();
                assert_eq!(first["kind"], "execute", "a flow starts with a step");
                (
                    200,
                    json!({
                        "protocol_version": "v2",
                        "run_id": RUN_ID,
                        "pack_version": "flow-routes@1.0.0",
                        "workflow_version": "1.0.0",
                        "run_token": self.run_token(),
                        "directive": first["body"],
                    }),
                )
            }
            "/v1/workflows/next-step" => {
                if body["run_token"] != self.run_token().as_str() {
                    return error(409, "stale_step");
                }
                let stage = text(&self.stage()["stage_id"]);
                if self.end.is_some()
                    || self.offered.is_some()
                    || body["stage_id"] != stage.as_str()
                    || body["step_seq"] != self.step_seq
                {
                    return error(409, "stale_step");
                }
                self.receipts.push((stage, body["receipt"].clone()));
                self.judge(&body["receipt"]);
                (200, self.reply())
            }
            "/v1/workflows/respond" => self.respond(body),
            "/v1/workflows/events" => (
                200,
                json!({
                    "protocol_version": "v2",
                    "run_id": RUN_ID,
                    "workflow_version": "1.0.0",
                    "events": [],
                }),
            ),
            _ => error(404, "not_found"),
        }
    }

    fn reply(&mut self) -> Value {
        self.token += 1;
        let decision = self.decision();
        json!({"protocol_version": "v2", "run_token": self.run_token(), "decision": decision})
    }

    /// What the client does next.
    fn decision(&mut self) -> Value {
        let stage = self.stage();
        let is_step = self.end.is_none() && self.ask.is_none() && stage["kind"] != "gate";
        if is_step && self.spec["max_steps"].as_u64() == Some(self.step_seq.into()) {
            self.finish(false, STEP_BUDGET);
        }
        if let Some(end) = &self.end {
            return if end.outcome == STEP_BUDGET {
                json!({"kind": "halt", "body": {"code": STEP_BUDGET, "message": "The run ended."}})
            } else if end.complete {
                json!({"kind": "complete", "body": {
                    "run_id": RUN_ID,
                    "steps_executed": self.step_seq,
                    "receipt_chain_hash": "c".repeat(64),
                }})
            } else {
                json!({"kind": "escalate", "body": {
                    "stage_id": "end",
                    "reason_code": end.outcome,
                    "message": "The run ended.",
                }})
            };
        }
        if self.ask.is_some() || stage["kind"] == "gate" {
            return self.wait(&stage);
        }
        self.step_seq += 1;
        let mut hash = stage["hash"].clone();
        if let Some(lock) = hash["match"].as_str().and_then(|name| self.locks.get(name)) {
            hash["sha256"] = json!(lock.sha256);
        }
        let calls: Vec<Value> = stage["call"]
            .as_object()
            .map(|call| match call["type"].as_str() {
                Some("git_action") => json!({"type": "git_action", "action_key": call["key"]}),
                _ => json!({"type": call["type"], "action": call["key"]}),
            })
            .into_iter()
            .collect();
        let mut step = json!({"kind": "execute", "body": {
            "step_id": format!("step-{}", self.step_seq),
            "step_seq": self.step_seq,
            "stage_id": stage["stage_id"],
            "pack_version": "flow-routes@1.0.0",
            "workflow_version": "1.0.0",
            "role": stage["role"],
            "recommended_tier": "balanced",
            "compiled_brief": format!("Do the stage: {}.", text(&stage["title"])),
            "acceptance_checks": [],
            "max_retries": stage["max_retries"].as_u64().unwrap_or(0),
            "directive_hash": "0".repeat(64),
            "expires_at_ms": 0,
            "watermark_id": "wm-routes",
            "review_vote": (stage["kind"] == "review_vote").then_some(true),
            // The only place a step names its results: the report field `result_from` points at.
            "output": stage["output"],
            "hash": hash,
            "exact_calls": calls,
        }});
        if takes_nothing_to_do(&stage) {
            step["body"]["accepts_action_outcomes"] = json!(["nothing_to_do"]);
        }
        step
    }

    fn wait(&mut self, stage: &Value) -> Value {
        let id = text(&stage["stage_id"]);
        let for_action = !stage["human_approval_action"].is_null();
        let (prefix, kind, reason, options) = match &self.ask {
            Some(ask) => (
                "ask",
                "escalation",
                Some(ask.reason.clone()),
                ask.choices
                    .iter()
                    .map(|(choice, route)| {
                        let marked =
                            ask.orchestrator && choice != "abort" && self.keeps_going(stage, route);
                        (choice.clone(), label_of(choice), marked, false)
                    })
                    .collect::<Vec<_>>(),
            ),
            None => (
                "approve",
                "action_approval",
                None,
                match stage["choices"].as_object() {
                    Some(own) => own
                        .iter()
                        .map(|(choice, label)| {
                            // `ApprovesTheAction` in the cell.
                            let approves = for_action && stage["routes"][choice] == "next";
                            (choice.clone(), text(label), false, approves)
                        })
                        .collect(),
                    None => vec![
                        (
                            "approve".to_owned(),
                            "Approve".to_owned(),
                            false,
                            for_action,
                        ),
                        ("decline".to_owned(), "Decline".to_owned(), false, false),
                    ],
                },
            ),
        };
        let wait_id = format!("{prefix}-{id}-{}", self.wait_seq + 1);
        let shown: Vec<Value> = options
            .iter()
            .map(|(choice, label, marked, approves)| {
                let mut option = json!({"id": choice, "label": label});
                if *marked {
                    option["orchestrator"] = json!(true);
                }
                if *approves {
                    option["approves"] = json!(true);
                }
                option
            })
            .collect();
        self.offered = Some(Offered {
            wait_id: wait_id.clone(),
            options: options.into_iter().map(|(c, _, m, _)| (c, m)).collect(),
        });
        let open = self.ask.is_some() || stage["timeout"] == "none";
        let mut body = json!({
            "wait_id": wait_id,
            "step_seq": self.step_seq,
            "stage_id": id,
            "kind": kind,
            "question": format!("{}: what should happen next?", text(&stage["title"])),
            "options": shown,
            "expires_at_ms": if open { 0 } else { in_an_hour() },
        });
        if let Some(reason) = reason {
            body["reason_code"] = json!(reason);
        } else if let Some(name) = stage["binds"].as_str() {
            body["binds"] = json!({"name": name, "sha256": self.locks[name].sha256});
        }
        json!({"kind": "await_human", "body": body})
    }

    fn respond(&mut self, body: &Value) -> (u16, Value) {
        self.responds.push(body.clone());
        let request = text(&body["client_request_id"]);
        if let Some(given) = self.replays.get(&request) {
            return (200, given.clone());
        }
        if body["run_token"] != self.run_token().as_str() {
            return error(409, "stale_step");
        }
        let Some(offered) = &self.offered else {
            return error(409, "conflict");
        };
        if body["wait_id"] != offered.wait_id.as_str() {
            return error(409, "conflict");
        }
        let sent = text(&body["choice"]);
        let choice = sent.trim().to_lowercase();
        let Some(marked) = offered
            .options
            .iter()
            .find(|(id, _)| *id == choice)
            .map(|(_, marked)| *marked)
        else {
            return error(400, "invalid_choice");
        };
        let by = text(&body["answered_by"]);
        let person = by == "user";
        if !person && !(by == "auto" && marked) {
            return error(400, "approval_requires_user");
        }
        self.answers.push(Answer {
            wait_id: offered.wait_id.clone(),
            choice: sent,
            answered_by: by,
        });
        self.offered = None;
        self.wait_seq += 1;
        let stage = self.stage();
        let route = match self.ask.take() {
            Some(ask) => ask.choices[&choice].clone(),
            None if stage["choices"].is_object() => stage["routes"][&choice].clone(),
            None if choice == "approve" => json!("next"),
            None => json!("escalate"),
        };
        if let Some(name) = stage["binds"].as_str() {
            // `Approves` in the cell: the next stage or a later one. It is about the run going
            // on, not about the person having said yes.
            let goes_on = route == "next"
                || (!route["goto"].is_null() && self.index_of(&route["goto"]) > self.at);
            if let Some(lock) = self.locks.get_mut(name) {
                lock.goes_on = goes_on;
            }
        }
        self.follow("choice", "asked_by_flow", &route, person);
        let reply = self.reply();
        self.replays.insert(request, reply.clone());
        if self.lost_replies > 0 {
            self.lost_replies -= 1;
            return error(503, "CELL.UNAVAILABLE");
        }
        (200, reply)
    }

    fn judge(&mut self, receipt: &Value) {
        let stage = self.stage();
        let status = text(&receipt["status"]);
        if status == "blocked" {
            return self.take("blocked", "blocked");
        }
        let matched = stage["hash"]["match"].as_str();
        if let Some(sent) = matched.and_then(|name| receipt["hashes"][name].as_str()) {
            if self.locks[matched.unwrap_or_default()].sha256 != sent {
                return self.take("hash_changed", "hash_changed");
            }
        }
        if receipt["action_outcome"] == "nothing_to_do" && takes_nothing_to_do(&stage) {
            const REASON: &str = "git_action.nothing_to_commit";
            return if stage["routes"]["nothing_to_do"].is_null() {
                self.fail_or_retry(REASON)
            } else {
                self.take("nothing_to_do", REASON)
            };
        }
        if status == "failed" {
            return self.fail_or_retry("stage_failed");
        }
        let declared = stage["result"].as_array();
        let sent = &receipt["result"];
        if !sent.is_null() && !declared.is_some_and(|d| d.contains(sent)) {
            return self.fail_or_retry("result_not_declared");
        }
        let mut revise = status == "needs_revision";
        if stage["kind"] == "review_vote" {
            match receipt["review_approved"].as_bool() {
                Some(approved) => revise |= !approved,
                None => return self.fail_or_retry("missing_review_vote"),
            }
        } else if !stage["call"].is_null() {
            if receipt["action_outcome"] != "done" {
                return self.fail_or_retry("missing_action_done");
            }
        } else if receipt["documents"].as_array().is_none_or(Vec::is_empty) {
            return self.fail_or_retry("missing_document");
        }
        if revise {
            return if stage["routes"]["revise"].is_null() {
                self.fail_or_retry("needs_revision")
            } else {
                self.take("revise", "needs_revision")
            };
        }
        let mut result = sent.clone();
        if let Some(output) = stage["output"].as_object() {
            let none = Map::new();
            let fields = output.get("report").and_then(Value::as_object);
            let fields = fields.unwrap_or(&none);
            let report = receipt["report"].as_object().unwrap_or(&none);
            let fits = report.len() == fields.len()
                && fields.iter().all(|(name, field)| {
                    report.get(name).is_some_and(|value| {
                        field["enum"].as_array().is_none_or(|e| e.contains(value))
                    })
                });
            if !fits {
                return self.fail_or_retry("output_invalid");
            }
            if let Some(from) = output.get("result_from").and_then(Value::as_str) {
                if !result.is_null() && result != report[from] {
                    return self.fail_or_retry("output_invalid");
                }
                result = report[from].clone();
            }
        }
        if declared.is_some() && result.is_null() {
            return self.fail_or_retry("result_not_declared");
        }
        let locks = stage["hash"]["lock"].as_str();
        if let Some(name) = locks.or(matched) {
            let Some(sha256) = receipt["hashes"][name].as_str() else {
                return self.fail_or_retry("hash_missing");
            };
            if locks.is_some() {
                let lock = Lock {
                    sha256: sha256.to_owned(),
                    stage_id: text(&stage["stage_id"]),
                    goes_on: false,
                };
                self.locks.insert(name.to_owned(), lock);
            }
        }
        match (declared, result.as_str()) {
            (Some(_), Some(result)) => self.take(result, result),
            _ => self.take("pass", "pass"),
        }
    }

    fn fail_or_retry(&mut self, reason: &str) {
        let stage = self.stage();
        let id = text(&stage["stage_id"]);
        self.failures.push((id.clone(), reason.to_owned()));
        let count = self.attempts.entry(id).or_default();
        *count += 1;
        if *count > stage["max_retries"].as_u64().unwrap_or(0) {
            self.take("failed", reason);
        }
    }

    /// Takes the stage's route for `key`.
    fn take(&mut self, key: &str, reason: &str) {
        let route = match &self.stage()["routes"][key] {
            Value::Null if key == "pass" || key == "completed" => json!("next"),
            Value::Null if key == "blocked" => json!({"ask": {"timeout": "none"}}),
            Value::Null => json!("escalate"),
            route => route.clone(),
        };
        self.follow(key, reason, &route, false);
    }

    fn follow(&mut self, key: &str, reason: &str, route: &Value, person: bool) {
        match route.as_str() {
            Some("next") => return self.arrive(self.at + 1),
            Some("complete") => return self.finish(true, "completed"),
            Some("retry") => {
                let id = text(&self.stage()["stage_id"]);
                if person {
                    self.attempts.remove(&id);
                } else {
                    *self.attempts.entry(id).or_default() += 1;
                }
                return;
            }
            Some(_) => return self.finish(false, reason),
            None => {}
        }
        if let Some(outcome) = route["end"].as_str() {
            let complete = outcome == "completed" || self.spec["outcomes"][outcome] == "complete";
            return self.finish(complete, outcome);
        }
        if let Some(ask) = route["ask"].as_object() {
            let own = ask.get("choices").and_then(Value::as_object).cloned();
            self.ask = Some(Ask {
                choices: own.unwrap_or_else(|| {
                    Map::from_iter([
                        ("retry".to_owned(), json!("retry")),
                        ("abort".to_owned(), json!("escalate")),
                    ])
                }),
                orchestrator: ask.get("answers").is_some_and(|a| a == "orchestrator"),
                reason: ask
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or(reason)
                    .to_owned(),
            });
            return;
        }
        if person {
            for spent in route["reset"].as_array().into_iter().flatten() {
                self.loops.remove(&text(spent));
            }
        }
        if let Some(name) = route["loop"].as_str() {
            let open = person && self.spec["loops"][name]["max"].is_null();
            if !open && !self.has_round_left(name) {
                if !route["else"].is_null() {
                    return self.follow(key, reason, &route["else"], person);
                }
                return if key == "failed" {
                    self.finish(false, "loop_cap_reached")
                } else {
                    self.take("failed", "loop_cap_reached")
                };
            }
            *self.loops.entry(name.to_owned()).or_default() += 1;
        }
        self.arrive(self.index_of(&route["goto"]));
    }

    /// Goes to a stage. A child flow's stage counts as completed.
    fn arrive(&mut self, index: usize) {
        self.at = index;
        let stages = self.spec["stages"].as_array().map_or(0, Vec::len);
        if index >= stages {
            return self.finish(true, "completed");
        }
        let stage = self.stage();
        self.locks
            .retain(|_, lock| stage["stage_id"] != lock.stage_id.as_str());
        if let Some(name) = stage["hash"]["match"].as_str() {
            let bound = self.spec["stages"]
                .as_array()
                .is_some_and(|s| s.iter().any(|s| s["binds"] == name));
            if !self
                .locks
                .get(name)
                .is_some_and(|lock| lock.goes_on || !bound)
            {
                return self.take("hash_changed", "hash_changed");
            }
        }
        if !stage["sub_flow"].is_null() {
            self.take("completed", "completed");
        }
    }

    fn finish(&mut self, complete: bool, outcome: &str) {
        self.end = Some(End {
            complete,
            outcome: outcome.to_owned(),
        });
    }

    fn index_of(&self, stage_id: &Value) -> usize {
        self.spec["stages"]
            .as_array()
            .and_then(|s| s.iter().position(|s| s["stage_id"] == *stage_id))
            .expect("a goto names a stage of the flow")
    }

    fn has_round_left(&self, name: &str) -> bool {
        self.loops.get(name).copied().unwrap_or(0)
            < self.spec["loops"][name]["max"].as_u64().unwrap_or(0)
    }

    /// The Orchestrator may pick a choice that keeps the run going and starts no limit over.
    fn keeps_going(&self, stage: &Value, route: &Value) -> bool {
        match route.as_str() {
            Some("next") => return true,
            Some("retry") => {
                let used = self.attempts.get(&text(&stage["stage_id"])).copied();
                return used.unwrap_or(0) < stage["max_retries"].as_u64().unwrap_or(0);
            }
            Some(_) => return false,
            None => {}
        }
        if !route["ask"].is_null() {
            return true;
        }
        if route["goto"].is_null() || !route["reset"].is_null() {
            return false;
        }
        match route["loop"].as_str() {
            None => true,
            Some(name) if self.spec["loops"][name]["max"].is_null() => false,
            Some(name) if self.has_round_left(name) => true,
            Some(_) => !route["else"].is_null() && self.keeps_going(stage, &route["else"]),
        }
    }
}

/// A stage that is a commit and nothing else may say that there was nothing to commit.
fn takes_nothing_to_do(stage: &Value) -> bool {
    let named = |d: &Vec<Value>| d.iter().any(|r| r == "nothing_to_do");
    stage["call"]["type"] == "git_action"
        && stage["call"]["key"] == "commit"
        && !stage["result"].as_array().is_some_and(named)
}

/// An ask's choices have no labels of their own: the cell reads them off the id.
fn label_of(choice: &str) -> String {
    match choice {
        "retry" => "Try again".to_owned(),
        "abort" => "Stop the run".to_owned(),
        _ => {
            let words = choice.replace(['_', '-'], " ");
            words[..1].to_uppercase() + &words[1..]
        }
    }
}

fn in_an_hour() -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    u64::try_from(now.as_millis()).unwrap() + 3_600_000
}

async fn read_request(sock: &mut TcpStream) -> Option<(String, Value)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(head_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
            let len: usize = head
                .lines()
                .filter_map(|l| l.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, len)| len.trim().parse().ok())
                .unwrap_or(0);
            let body = head_end + 4;
            if buf.len() >= body + len {
                let path = head.lines().next()?.split_whitespace().nth(1)?.to_owned();
                let body = serde_json::from_slice(&buf[body..body + len]).unwrap_or(Value::Null);
                return Some((path, body));
            }
        }
        match sock.read(&mut chunk).await {
            Ok(0) | Err(_) => return None,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
}

async fn write_reply(sock: &mut TcpStream, status: u16, reply: &Value) {
    let body = serde_json::to_vec(reply).unwrap();
    let head = format!(
        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    );
    let _ = sock.write_all(head.as_bytes()).await;
    let _ = sock.write_all(&body).await;
}
