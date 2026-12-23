//! Tooling for flow definitions that live outside the app (#962 W0): the engine's catalog as
//! data, the code floors a flow may not loosen, and the check `tamma flow check` runs on a
//! folder of definitions before they are deployed to a store.
//!
//! Output names ids, versions, hashes, finding codes and JSON pointers (keys only), never a
//! value from a definition: a check's report can go to a public log.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tamma_decide::matrix::{MatrixAction, MatrixFlag};

use crate::governance::{plain_english_about, ALWAYS_HUMAN, DIAL_DEFAULT, DIAL_MAX, DIAL_MIN};
use crate::governance_labels::{group_title, plain_label};
use crate::shared_flows::{
    self, EngineAtLeast, FlowVersion, Primitive, SharedFlow, Trigger, ENGINE_API_VERSION,
    PRIMITIVES, TRIGGERS, WORKTREE_PRIMITIVES,
};

/// The definition format the schema below describes.
pub const DEFINITION_FORMAT: u32 = 1;
/// The format schema's file name, next to the catalog in `crates/tamma-workflows/flows/`.
pub const SCHEMA_FILE: &str = "shared-flow.schema.json";
/// The catalog's file name, generated from code and checked in.
pub const CATALOG_FILE: &str = "flow-catalog.v1.json";
/// The catalog format.
pub const CATALOG_FORMAT: u32 = 1;
/// The largest version file a store holds (docs/STORE.md in Tam-ma/flows).
pub const MAX_VERSION_BYTES: usize = 4 << 20;
/// The most problems listed for one definition; past it, one `more` problem says so.
pub const MAX_PROBLEMS: usize = 50;
/// The `schema` of an index payload, and of the signed envelope around one.
pub const INDEX_SCHEMA: &str = "tamma.flow-index.v1";
pub const SIGNED_INDEX_SCHEMA: &str = "tamma.signed-flow-index.v1";
/// The largest index a store holds.
pub const MAX_INDEX_BYTES: usize = 1 << 20;

const SCHEMA_TEXT: &str = include_str!("../flows/shared-flow.schema.json");

/// The engine version that introduced each feature a definition can use: `kind:<stage kind>`,
/// `action:<primitive>`, `field:<name>`, and `trigger_option:<name>` here, `trigger:<name>` in
/// [`TRIGGERS`]. A definition must declare at least the highest one it uses.
const FEATURES: &[(&str, u32)] = &[
    ("kind:action", 1),
    ("kind:model", 3),
    ("action:repos.find", 1),
    ("action:repos.record", 1),
    ("action:repos.report", 1),
    ("action:processes.list", 2),
    ("action:processes.stop", 2),
    ("action:processes.report", 2),
    ("action:load.read", 2),
    ("action:load.judge", 2),
    ("action:load.leftovers", 2),
    ("action:load.report", 2),
    ("action:worktree.status", 1),
    ("action:worktree.reuse", 1),
    ("action:worktree.create", 1),
    ("action:status.classify", 2),
    ("action:status.gather", 2),
    ("action:status.reconcile", 2),
    ("action:status.answer", 2),
    ("action:status.fix_stale", 2),
    ("action:verify_gate", 3),
    ("field:deliverable", 2),
    ("field:needs_project_folder", 2),
    ("field:bounds", 3),
    ("field:refusal_routes", 5),
    ("field:stage.when", 3),
    ("field:stage.on", 3),
    ("trigger_option:each_start_runs", 2),
];

/// A code floor on one parameter: a flow may ask for at most `max`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Floor {
    pub param: &'static str,
    pub max: u64,
}

const FIND_FLOORS: &[Floor] = &[
    Floor {
        param: "max_depth",
        max: tamma_git::repos::FLOORS.depth as u64,
    },
    Floor {
        param: "max_entries",
        max: tamma_git::repos::FLOORS.entries as u64,
    },
    Floor {
        param: "deadline_ms",
        max: tamma_git::repos::FLOORS.deadline_ms,
    },
];

const PROCESSES_LIST_FLOORS: &[Floor] = &[Floor {
    param: "max_processes",
    max: crate::processes::CEILINGS.max_processes as u64,
}];

const PROCESSES_STOP_FLOORS: &[Floor] = &[
    Floor {
        param: "grace_ms",
        max: crate::processes::CEILINGS.grace_ms,
    },
    Floor {
        param: "kill_confirm_ms",
        max: crate::processes::CEILINGS.kill_confirm_ms,
    },
    Floor {
        param: "unverifiable_max_age_ms",
        max: crate::processes::CEILINGS.unverifiable_max_age_ms,
    },
    Floor {
        param: "max_passes",
        max: crate::processes::CEILINGS.passes as u64,
    },
    Floor {
        param: "total_wait_ms",
        max: crate::processes::CEILINGS.total_stop_ms,
    },
];

const GATHER_FLOORS: &[Floor] = &[
    Floor {
        param: "task_rows",
        max: crate::status_answer::GatherParams::CEILINGS.task_rows as u64,
    },
    Floor {
        param: "run_rows",
        max: crate::status_answer::GatherParams::CEILINGS.run_rows as u64,
    },
    Floor {
        param: "event_rows",
        max: crate::status_answer::GatherParams::CEILINGS.event_rows as u64,
    },
    Floor {
        param: "note_rows",
        max: crate::status_answer::GatherParams::CEILINGS.note_rows as u64,
    },
    Floor {
        param: "link_rows",
        max: crate::status_answer::GatherParams::CEILINGS.link_rows as u64,
    },
];

const ANSWER_FLOORS: &[Floor] = &[
    Floor {
        param: "max_gather_loops",
        max: crate::status_answer::AnswerParams::CEILINGS.max_gather_loops as u64,
    },
    Floor {
        param: "max_claims_per_section",
        max: crate::status_answer::AnswerParams::CEILINGS.max_claims_per_section as u64,
    },
    Floor {
        param: "max_claim_chars",
        max: crate::status_answer::AnswerParams::CEILINGS.max_claim_chars as u64,
    },
];

const LOAD_READ_FLOORS: &[Floor] = &[
    Floor {
        param: "top_processes",
        max: crate::machine::CEILINGS.top_processes as u64,
    },
    Floor {
        param: "read_timeout_ms",
        max: crate::machine::CEILINGS.read_timeout_ms,
    },
    Floor {
        param: "cpu_window_ms",
        max: crate::machine::CEILINGS.cpu_window_ms,
    },
];

const LOAD_JUDGE_FLOORS: &[Floor] = &[
    Floor {
        param: "max_heavy_steps",
        max: crate::machine::CEILINGS.max_heavy_steps as u64,
    },
    Floor {
        param: "queue_wait_ms",
        max: crate::machine::CEILINGS.queue_wait_ms,
    },
    Floor {
        param: "recheck_ms",
        max: crate::machine::CEILINGS.recheck_ms,
    },
];

/// The floors of the primitive `action`.
pub fn floors(action: &str) -> &'static [Floor] {
    match action {
        "repos.find" => FIND_FLOORS,
        "processes.list" => PROCESSES_LIST_FLOORS,
        "processes.stop" => PROCESSES_STOP_FLOORS,
        "status.gather" => GATHER_FLOORS,
        "status.answer" => ANSWER_FLOORS,
        "load.read" => LOAD_READ_FLOORS,
        "load.judge" => LOAD_JUDGE_FLOORS,
        _ => &[],
    }
}

/// Makes an action's inputs schema.
type Inputs = fn() -> Value;

/// The parameters each primitive takes, as a JSON Schema. A floor is its parameter's maximum.
const INPUTS: &[(&str, Inputs)] = &[
    ("repos.find", find_inputs),
    ("repos.record", record_inputs),
    ("repos.report", report_inputs),
    ("processes.list", processes_list_inputs),
    ("processes.stop", processes_stop_inputs),
    ("processes.report", processes_report_inputs),
    ("status.classify", empty_inputs),
    ("status.gather", gather_inputs),
    ("status.reconcile", empty_inputs),
    ("status.answer", answer_inputs),
    ("status.fix_stale", empty_inputs),
    ("load.read", load_read_inputs),
    ("load.judge", load_judge_inputs),
    ("load.leftovers", load_leftovers_inputs),
    ("load.report", load_report_inputs),
    ("worktree.status", status_inputs),
    ("worktree.reuse", reuse_inputs),
    ("worktree.create", create_inputs),
    ("verify_gate", verify_gate_inputs),
];

fn verify_gate_inputs() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "checks": {
                "type": "array",
                "maxItems": 16,
                "items": { "enum": ["test", "tests", "lint", "build"] },
                "description": "Which confirmed project checks to run (defaults to test + lint when omitted)."
            }
        }
    })
}

fn empty_inputs() -> Value {
    json!({"type": "object", "additionalProperties": false})
}

fn gather_inputs() -> Value {
    let c = crate::status_answer::GatherParams::CEILINGS;
    let min = crate::status_answer::MIN_ROWS;
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["task_rows", "run_rows", "event_rows", "note_rows", "link_rows"],
        "properties": {
            "task_rows": {"type": "integer", "minimum": min, "maximum": c.task_rows,
                          "description": "Most task rows read from the project store, newest first."},
            "run_rows": {"type": "integer", "minimum": min, "maximum": c.run_rows,
                         "description": "Most workflow run rows read from the project store, newest first."},
            "event_rows": {"type": "integer", "minimum": min, "maximum": c.event_rows,
                           "description": "Most recent event rows read from the project store."},
            "note_rows": {"type": "integer", "minimum": min, "maximum": c.note_rows,
                          "description": "Most recent thread notes read for the project."},
            "link_rows": {"type": "integer", "minimum": min, "maximum": c.link_rows,
                          "description": "Most linked issue or pull request rows read for the project."},
        },
    })
}

fn answer_inputs() -> Value {
    let c = crate::status_answer::AnswerParams::CEILINGS;
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["max_gather_loops", "max_claims_per_section", "max_claim_chars"],
        "properties": {
            "max_gather_loops": {"type": "integer", "minimum": 0, "maximum": c.max_gather_loops,
                                 "description": "Most times the answer step may send the run back to gather more sources."},
            "max_claims_per_section": {"type": "integer", "minimum": 1, "maximum": c.max_claims_per_section,
                                       "description": "Most claims listed in each section of the reply."},
            "max_claim_chars": {"type": "integer", "minimum": crate::status_answer::MIN_CLAIM_CHARS, "maximum": c.max_claim_chars,
                                "description": "Longest single claim line in characters, after redaction."},
        },
    })
}

fn find_inputs() -> Value {
    let caps = tamma_git::repos::FLOORS;
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["roots", "max_depth", "skip", "skip_case", "descend_into_repos",
                     "max_entries", "deadline_ms"],
        "properties": {
            "roots": {"type": "array", "minItems": 1,
                      "description": "The folders to look in, inside the project's folder. \".\" is the project's folder itself.",
                      "items": {"type": "string", "pattern": tamma_git::repos::ROOT_PATTERN}},
            "max_depth": {"type": "integer", "minimum": 0, "maximum": caps.depth,
                          "description": "How many folder levels below a start folder to look in. 0 looks in the start folder only."},
            "skip": {"type": "array",
                     "description": "Names of folders never searched. * stands for any characters, so .* skips hidden folders.",
                     "items": {"type": "string", "pattern": tamma_git::repos::SKIP_PATTERN}},
            "skip_case": {"enum": ["platform", "sensitive", "insensitive"],
                          "description": "Whether capital letters matter in skip: as they do on this computer, always, or never."},
            "descend_into_repos": {"type": "boolean",
                                   "description": "Whether to look inside a found repository for other repositories in it, submodules included."},
            "max_entries": {"type": "integer", "minimum": 0, "maximum": caps.entries,
                            "description": "The most files and folders to look at before stopping."},
            "deadline_ms": {"type": "integer", "minimum": 0, "maximum": caps.deadline_ms,
                            "description": "The longest to search before stopping, in milliseconds."},
        },
    })
}

fn record_inputs() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["on_gone"],
        "properties": {"on_gone": {"enum": ["mark_missing", "forget"],
                                   "description": "What to do with a listed repository that is gone: keep it and mark it missing, or take it off the list."}},
    })
}

fn report_inputs() -> Value {
    json!({"type": "object", "additionalProperties": false})
}

fn processes_list_inputs() -> Value {
    let caps = crate::processes::CEILINGS;
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["kinds", "max_processes", "kept_by_thread"],
        "properties": {
            "kinds": {
                "type": "array",
                "description": "The kinds of recorded long-lived processes to include.",
                "items": {"enum": ["preview", "browser", "test_runner"]},
            },
            "max_processes": {
                "type": "integer",
                "minimum": 0,
                "maximum": caps.max_processes,
                "description": "The most recorded processes to list in one pass.",
            },
            "kept_by_thread": {
                "type": "array",
                "description": "The kinds of processes a thread keeps while it remains open after its run ends.",
                "items": {"enum": ["preview", "browser", "test_runner"]},
            },
        },
    })
}

fn processes_stop_inputs() -> Value {
    let caps = crate::processes::CEILINGS;
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "grace_ms",
            "kill_after_grace",
            "kill_confirm_ms",
            "unverifiable_max_age_ms",
            "max_passes",
            "total_wait_ms"
        ],
        "properties": {
            "grace_ms": {
                "type": "integer",
                "minimum": crate::processes::MIN_GRACE_MS,
                "maximum": caps.grace_ms,
                "description": "How long to wait after asking a process to end before ending it, in milliseconds.",
            },
            "kill_after_grace": {
                "type": "boolean",
                "description": "Whether to end a process that is still running after the grace period.",
            },
            "kill_confirm_ms": {
                "type": "integer",
                "minimum": 0,
                "maximum": caps.kill_confirm_ms,
                "description": "How long to wait for a forced stop to take effect, in milliseconds.",
            },
            "unverifiable_max_age_ms": {
                "type": "integer",
                "minimum": crate::processes::MIN_UNVERIFIABLE_AGE_MS,
                "maximum": caps.unverifiable_max_age_ms,
                "description": "How long an unverifiable record may stay open before closing unsignalled, in milliseconds.",
            },
            "max_passes": {
                "type": "integer",
                "minimum": 1,
                "maximum": caps.passes,
                "description": "How many list-and-stop passes one step may run.",
            },
            "total_wait_ms": {
                "type": "integer",
                "minimum": crate::processes::MIN_GRACE_MS,
                "maximum": caps.total_stop_ms,
                "description": "The longest all waits in one stop step may take together, in milliseconds.",
            },
        },
    })
}

fn processes_report_inputs() -> Value {
    json!({"type": "object", "additionalProperties": false})
}

fn load_read_inputs() -> Value {
    let caps = crate::machine::CEILINGS;
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["top_processes", "volumes", "read_timeout_ms", "cpu_window_ms"],
        "properties": {
            "top_processes": {
                "type": "integer",
                "minimum": 0,
                "maximum": caps.top_processes,
                "description": "How many of the busiest processes to include in the reading.",
            },
            "volumes": {
                "type": "array",
                "description": "Which storage volumes to check for free disk space.",
                "items": {"enum": ["tamma_home", "project"]},
            },
            "read_timeout_ms": {
                "type": "integer",
                "minimum": caps.min_read_timeout_ms,
                "maximum": caps.read_timeout_ms,
                "description": "How long one machine reading may take before timing out, in milliseconds.",
            },
            "cpu_window_ms": {
                "type": "integer",
                "minimum": crate::machine::MIN_CPU_WINDOW_MS,
                "maximum": caps.cpu_window_ms,
                "description": "The longest window a CPU share measurement may span, in milliseconds.",
            },
        },
    })
}

fn load_judge_inputs() -> Value {
    let caps = crate::machine::CEILINGS;
    let kind_limit = || {
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["max"],
            "properties": {
                "max": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": caps.max_heavy_of_kind,
                    "description": "The most heavy steps of this kind allowed at once.",
                },
            },
        })
    };
    let heavy_kind = || json!({"enum": ["test_run", "build", "mutation_run", "browser"]});
    let on_unknown_rule = || json!({"enum": ["proceed", "hold"]});
    let on_timeout_rule = || json!({"enum": ["proceed", "fail"]});
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "max_load_per_cpu",
            "max_cpu_percent",
            "min_free_memory_mb",
            "min_free_disk_mb",
            "max_heavy_steps",
            "heavy",
            "checks",
            "queue_wait_ms",
            "recheck_ms",
            "on_unknown",
            "on_timeout"
        ],
        "properties": {
            "max_load_per_cpu": {
                "type": "number",
                "minimum": caps.min_load_per_cpu,
                "maximum": caps.max_load_per_cpu,
                "description": "The highest one-minute load average per CPU core allowed before holding heavy steps.",
            },
            "max_cpu_percent": {
                "type": "number",
                "minimum": caps.min_cpu_percent,
                "maximum": caps.max_cpu_percent,
                "description": "The highest measured CPU usage percentage allowed where load average is unavailable.",
            },
            "min_free_memory_mb": {
                "type": "integer",
                "minimum": caps.min_free_memory_mb,
                "description": "The minimum free memory in megabytes required to start a heavy step.",
            },
            "min_free_disk_mb": {
                "type": "integer",
                "minimum": caps.min_free_disk_mb,
                "description": "The minimum free disk space in megabytes required to start a heavy step.",
            },
            "max_heavy_steps": {
                "type": "integer",
                "minimum": 1,
                "maximum": caps.max_heavy_steps,
                "description": "The most heavy steps of all kinds allowed to run at once.",
            },
            "heavy": {
                "type": "object",
                "additionalProperties": false,
                "required": ["test_run", "build", "mutation_run", "browser"],
                "description": "Per-kind concurrency limits for heavy steps.",
                "properties": {
                    "test_run": kind_limit(),
                    "build": kind_limit(),
                    "mutation_run": kind_limit(),
                    "browser": kind_limit(),
                },
            },
            "checks": {
                "type": "object",
                "additionalProperties": false,
                "description": "Maps each project check family to the heavy-step kind it counts as.",
                "properties": {
                    "tests": heavy_kind(),
                    "lint": heavy_kind(),
                    "build": heavy_kind(),
                },
            },
            "queue_wait_ms": {
                "type": "integer",
                "minimum": caps.min_queue_wait_ms,
                "maximum": caps.queue_wait_ms,
                "description": "The longest a heavy step waits in the load queue before timing out, in milliseconds.",
            },
            "recheck_ms": {
                "type": "integer",
                "minimum": caps.min_recheck_ms,
                "maximum": caps.recheck_ms,
                "description": "How often the load gate re-reads machine load while holding a step, in milliseconds.",
            },
            "on_unknown": {
                "type": "object",
                "additionalProperties": false,
                "required": ["cpu", "memory", "disk"],
                "description": "Whether an unreadable CPU, memory, or disk reading lets a step proceed or holds it.",
                "properties": {
                    "cpu": on_unknown_rule(),
                    "memory": on_unknown_rule(),
                    "disk": on_unknown_rule(),
                },
            },
            "on_timeout": {
                "type": "object",
                "additionalProperties": false,
                "required": ["cpu", "memory", "disk", "heavy_steps"],
                "description": "Whether a step proceeds or fails when the queue wait expires with a limit still crossed.",
                "properties": {
                    "cpu": on_timeout_rule(),
                    "memory": on_timeout_rule(),
                    "disk": on_timeout_rule(),
                    "heavy_steps": on_timeout_rule(),
                },
            },
        },
    })
}

fn load_leftovers_inputs() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["flow", "stop_on"],
        "properties": {
            "flow": {
                "type": "string",
                "minLength": 1,
                "description": "The id of the shared flow that stops recorded leftover processes.",
            },
            "stop_on": {
                "type": "array",
                "description": "The triggers on which leftovers start the stop flow rather than only being counted.",
                "items": {"type": "string", "minLength": 1},
            },
        },
    })
}

fn load_report_inputs() -> Value {
    json!({"type": "object", "additionalProperties": false})
}

fn status_inputs() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["child_repos"],
        "properties": {"child_repos": {"enum": ["parent", "project"],
                                       "description": "Which repositories a child thread may work in: only its parent's, or any active repository the project recorded."}},
    })
}

fn reuse_inputs() -> Value {
    json!({"type": "object", "additionalProperties": false})
}

fn create_inputs() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["base_ref", "start_from_origin", "setup_from"],
        "properties": {
            "base_ref": {"type": "string",
                         "description": "The branch or commit a new checkout starts from when the caller names none."},
            "start_from_origin": {"enum": ["setting", "always", "never"],
                                  "description": "Whether a new checkout starts from the fetched remote default branch: as the caller's setting says, always, or never."},
            "setup_from": {"enum": ["project_folder", "repository", "source"],
                           "description": "Where the setup command is read from: the project folder, the repository the work is in, or the checkout it starts from."},
        },
    })
}

/// The definition format's JSON Schema.
pub fn definition_schema() -> Value {
    serde_json::from_str(SCHEMA_TEXT).expect("the built-in format schema is JSON")
}

/// Every feature and the engine version that introduced it.
pub fn features() -> BTreeMap<String, u32> {
    FEATURES
        .iter()
        .map(|(k, v)| ((*k).to_owned(), *v))
        .chain(
            TRIGGERS
                .iter()
                .map(|t| (format!("trigger:{}", t.id), t.since)),
        )
        .collect()
}

/// The lowest engine that has every feature `doc` uses, by the table `features`.
pub fn min_engine_with(features: &BTreeMap<String, u32>, doc: &Value) -> u32 {
    let stages = doc["stages"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let top_fields = [
        doc.get("deliverable")
            .map(|_| "field:deliverable".to_owned()),
        doc.get("needs_project_folder")
            .map(|_| "field:needs_project_folder".to_owned()),
        doc.get("bounds").map(|_| "field:bounds".to_owned()),
        doc.get("refusal_routes")
            .map(|_| "field:refusal_routes".to_owned()),
    ];
    let trigger_opts = doc["triggers"]
        .as_object()
        .into_iter()
        .flat_map(|t| t.values())
        .filter(|rule| rule.get("each_start_runs").is_some())
        .map(|_| "trigger_option:each_start_runs".to_owned());
    stages
        .iter()
        .flat_map(|s| {
            [
                s["kind"].as_str().map(|k| format!("kind:{k}")),
                s["action"].as_str().map(|a| format!("action:{a}")),
                s.get("when").map(|_| "field:stage.when".to_owned()),
                s.get("on").map(|_| "field:stage.on".to_owned()),
            ]
        })
        .flatten()
        .chain(
            doc["triggers"]
                .as_object()
                .into_iter()
                .flat_map(|t| t.keys().map(|name| format!("trigger:{name}"))),
        )
        .chain(top_fields.into_iter().flatten())
        .chain(trigger_opts)
        .filter_map(|f| features.get(&f).copied())
        .fold(1, u32::max)
}

/// What an action's level means to a person, by range: each entry covers the levels from just
/// after the one before it up to its own. Sorted, from the lowest level to the highest.
const LEVELS: &[(u8, &str, &str)] = &[
    (
        DIAL_MIN,
        "Never asks",
        "Runs on its own at every automation level.",
    ),
    (
        DIAL_DEFAULT,
        "Runs on its own at the suggested level",
        "Tamma asks first only if your automation level is lower than the action's, or until you finish the automation tutorial.",
    ),
    (
        DIAL_MAX,
        "Asks first, unless you raise the level",
        "Above the level Tamma suggests. Runs on its own only if you raise your automation level to at least the action's.",
    ),
    (
        ALWAYS_HUMAN,
        "Always asks",
        "Above every automation level, unless Settings allows lowering it.",
    ),
];

/// The matrix action whose level a step runs at. Every primitive has one: a step without it
/// could not be governed, so the catalog is never built without it (see the tests).
fn matrix_action(p: &Primitive) -> &'static MatrixAction {
    let matrix = tamma_decide::matrix::shipped_matrix();
    matrix
        .canonical_action_id(p.action_key)
        .and_then(|id| matrix.action_by_id(id))
        .unwrap_or_else(|| panic!("the step {} has no action in the shipped matrix", p.id))
}

fn group(action: &MatrixAction) -> Value {
    let id = &action.traits.group;
    json!({"id": id, "title": group_title(id)})
}

/// A step a definition can name.
fn step_entry(p: &Primitive) -> Value {
    let action = matrix_action(p);
    json!({
        "id": p.id,
        "callable": true,
        // A gate asks the title as a question; here it names the step.
        "title": p.title.trim_end_matches('?'),
        "description": p.description,
        "group": group(action),
        "matrix_action": action.id,
        "level": action.level,
        "mutating": p.mutating,
        "inputs": inputs_validator(p.id).map(|(schema, _)| schema),
        // Primitives run under the engine, not an AI role.
        "roles": [],
        "outcomes": p.outcomes,
        "floors": floors(p.id).iter()
            .map(|f| json!({"param": f.param, "max": f.max}))
            .collect::<Vec<_>>(),
    })
}

/// An action Tamma has that no step does yet. It has no inputs, outcomes or floors to list.
fn matrix_entry(a: &MatrixAction) -> Value {
    json!({
        "id": a.id,
        "callable": false,
        "title": plain_label(&a.id),
        "description": plain_english_about(&a.about),
        "group": group(a),
        "level": a.level,
        // Some actions list verbs that disagree with this flag; without it, one changes things.
        "mutating": !a.traits.flags.contains(&MatrixFlag::ReadOnly),
    })
}

/// The engine's catalog, `flow-catalog.v1.json`: every action Tamma has, which of them a
/// definition can name (`callable`), and the limits code keeps. Readers ignore fields they do
/// not know.
pub fn catalog() -> Value {
    let matrix = tamma_decide::matrix::shipped_matrix();
    let all_primitives = PRIMITIVES.iter().chain(&WORKTREE_PRIMITIVES);
    let steps: BTreeSet<&str> = all_primitives
        .clone()
        .map(matrix_action)
        .map(|a| a.id.as_str())
        .collect();
    let others = matrix
        .actions
        .iter()
        .filter(|a| !steps.contains(a.id.as_str()));
    let actions: Vec<Value> = all_primitives
        .map(step_entry)
        .chain(others.map(matrix_entry))
        .collect();
    json!({
        "source": "tamma-desktop",
        "version": CATALOG_FORMAT,
        "definitionFormat": DEFINITION_FORMAT,
        "actions": actions,
        // No definition can take one of these ids: the `built_in` finding.
        "built_in": crate::engine::definition_ids(),
        // No definition can take an id starting with one of these prefixes.
        "built_in_prefixes": [crate::engine::CLOUD_PREFIX],
        "levels": LEVELS.iter()
            .map(|(level, title, description)| {
                json!({"level": level, "title": title, "description": description})
            })
            .collect::<Vec<_>>(),
        "triggers": TRIGGERS.iter()
            .map(|t| json!({"id": t.id, "title": t.title}))
            .collect::<Vec<_>>(),
        // Shared flows have no flow-level limits yet.
        "flowFloors": [],
        "engine": {
            "baseline": 1,
            "current": ENGINE_API_VERSION,
            "features": features(),
        },
    })
}

/// The catalog as it is checked in.
pub fn catalog_text() -> String {
    let mut text = serde_json::to_string_pretty(&catalog()).expect("a JSON value serializes");
    text.push('\n');
    text
}

// --- check ------------------------------------------------------------------------------

/// What `--against` names: a folder of published definitions, or a store index (signed or its
/// bare payload). Only their hashes are compared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Against {
    Folder(PathBuf),
    Index(PathBuf),
}

/// A version that was read and went through every check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Checked {
    pub id: String,
    pub version: String,
    pub sha256: String,
}

/// One thing wrong. `at` is a JSON pointer into the definition (keys only).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Finding {
    pub code: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flow: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// A file that is not where a definition belongs, relative to its folder.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    /// What would satisfy the check: `major`, `>=2`, `<=6`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Report {
    pub checked: Vec<Checked>,
    pub findings: Vec<Finding>,
}

/// A folder or index that cannot be read: a usage or I/O error, not a finding. The message
/// names paths, ids and versions only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckError(pub String);

impl std::fmt::Display for CheckError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CheckError {}

/// The change from one version to the next, by what it does to the flow's contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Bump {
    Patch,
    Minor,
    Major,
}

impl Bump {
    fn name(self) -> &'static str {
        match self {
            Bump::Patch => "patch",
            Bump::Minor => "minor",
            Bump::Major => "major",
        }
    }

    /// Whether going from `from` to `to` is at least this bump.
    fn met_by(self, from: FlowVersion, to: FlowVersion) -> bool {
        match self {
            Bump::Major => to.major > from.major,
            Bump::Minor => {
                to.major > from.major || (to.major == from.major && to.minor > from.minor)
            }
            Bump::Patch => to > from,
        }
    }
}

/// The bump going from `old` to `new` needs. Major: a step id gone, a kept step's action
/// changed, kept steps reordered, a trigger gone, `deliverable` changed or removed,
/// `needs_project_folder` tightened (`false` -> `true`), or `each_start_runs` changed on a kept
/// trigger. Minor: a step or trigger added, `deliverable` added, `needs_project_folder` relaxed
/// (`true` -> `false`), a higher engine, or a change to the flows it starts. Anything else: patch.
pub fn needed_bump(old: &SharedFlow, new: &SharedFlow) -> Bump {
    let steps = |f: &SharedFlow| -> Vec<(String, String)> {
        f.stages
            .iter()
            .filter_map(|s| match s {
                crate::engine::StageDef::Action {
                    stage_id, action, ..
                } => Some((stage_id.clone(), action.clone())),
                crate::engine::StageDef::Model { stage_id, role, .. } => {
                    Some((stage_id.clone(), format!("model:{role}")))
                }
                _ => None,
            })
            .collect()
    };
    let (was, now) = (steps(old), steps(new));
    let now_ids: BTreeSet<&str> = now.iter().map(|(id, _)| id.as_str()).collect();
    let was_ids: BTreeSet<&str> = was.iter().map(|(id, _)| id.as_str()).collect();
    let kept_was: Vec<&(String, String)> = was
        .iter()
        .filter(|(id, _)| now_ids.contains(id.as_str()))
        .collect();
    let kept_now: Vec<&(String, String)> = now
        .iter()
        .filter(|(id, _)| was_ids.contains(id.as_str()))
        .collect();
    let trigger_gone = old.triggers.keys().any(|t| !new.triggers.contains_key(t));
    let deliverable_changed_or_removed =
        old.deliverable.is_some() && old.deliverable != new.deliverable;
    let folder_tightened = !old.needs_project_folder && new.needs_project_folder;
    let each_start_runs_changed = old.triggers.iter().any(|(name, old_rule)| {
        new.triggers
            .get(name)
            .is_some_and(|new_rule| old_rule.each_start_runs != new_rule.each_start_runs)
    });
    if kept_was.len() < was.len()
        || kept_was != kept_now
        || trigger_gone
        || deliverable_changed_or_removed
        || folder_tightened
        || each_start_runs_changed
    {
        return Bump::Major;
    }
    let added = now.len() > was.len() || new.triggers.len() > old.triggers.len();
    let deliverable_added = old.deliverable.is_none() && new.deliverable.is_some();
    let folder_relaxed = old.needs_project_folder && !new.needs_project_folder;
    if added
        || deliverable_added
        || folder_relaxed
        || new.requires.engine.0 > old.requires.engine.0
        || new.requires.flows != old.requires.flows
    {
        return Bump::Minor;
    }
    Bump::Patch
}

pub(crate) fn hex_sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// A JSON value in which no object gives a key twice. A plain read keeps the last one, so two
/// readers could see two different definitions.
struct Unrepeated(Value);

impl<'de> serde::Deserialize<'de> for Unrepeated {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visit;
        impl<'de> serde::de::Visitor<'de> for Visit {
            type Value = Value;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON value")
            }
            fn visit_unit<E>(self) -> Result<Value, E> {
                Ok(Value::Null)
            }
            fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_str<E>(self, v: &str) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Value, A::Error> {
                let mut items = Vec::new();
                while let Some(Unrepeated(v)) = seq.next_element()? {
                    items.push(v);
                }
                Ok(items.into())
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Value, A::Error> {
                let mut fields = serde_json::Map::new();
                while let Some((key, Unrepeated(v))) = map.next_entry::<String, _>()? {
                    if fields.insert(key, v).is_some() {
                        return Err(serde::de::Error::custom("an object gives a key twice"));
                    }
                }
                Ok(fields.into())
            }
        }
        d.deserialize_any(Visit).map(Unrepeated)
    }
}

/// Reads JSON, refusing an object that gives a key twice, at any depth. The error names a line
/// and column, never the text.
pub fn parse_json(bytes: &[u8]) -> serde_json::Result<Value> {
    serde_json::from_slice::<Unrepeated>(bytes).map(|v| v.0)
}

/// Every property name a JSON Schema declares, at any depth.
fn declared_names(schema: &Value, out: &mut BTreeSet<String>) {
    match schema {
        Value::Object(map) => {
            if let Some(props) = map.get("properties").and_then(Value::as_object) {
                out.extend(props.keys().cloned());
            }
            map.values().for_each(|v| declared_names(v, out));
        }
        Value::Array(items) => items.iter().for_each(|v| declared_names(v, out)),
        _ => {}
    }
}

/// `pointer` up to its first segment that is neither a name `schema` declares nor an index: a
/// key the author made up can hold anything, so it is not repeated.
fn declared_pointer(schema: &Value, pointer: &str) -> String {
    let mut names = BTreeSet::new();
    declared_names(schema, &mut names);
    pointer
        .split('/')
        .skip(1)
        .take_while(|s| names.contains(*s) || s.parse::<usize>().is_ok_and(|i| i < 10_000))
        .map(|s| format!("/{s}"))
        .collect()
}

/// The format schema, with its validator.
fn schema_validator() -> &'static (Value, jsonschema::Validator) {
    static V: OnceLock<(Value, jsonschema::Validator)> = OnceLock::new();
    V.get_or_init(|| {
        let schema = definition_schema();
        let v = jsonschema::validator_for(&schema).expect("the built-in format schema is valid");
        (schema, v)
    })
}

/// Where each thing `schema` refuses in `doc` is. A missing field is named by the pointer it
/// would have, unless the pointer already stopped at a key above it. The validator's own
/// message is never used: it can quote the value.
fn refused_at(schema: &(Value, jsonschema::Validator), doc: &Value) -> BTreeSet<String> {
    schema
        .1
        .iter_errors(doc)
        .map(|e| {
            let whole = e.instance_path.as_str();
            let mut at = declared_pointer(&schema.0, whole);
            if let jsonschema::error::ValidationErrorKind::Required { property } = &e.kind {
                if at == whole {
                    at.extend(property.as_str().map(|p| format!("/{p}")));
                }
            }
            at
        })
        .collect()
}

/// The inputs schema of the primitive `action`, with its validator.
fn inputs_validator(action: &str) -> Option<&'static (Value, jsonschema::Validator)> {
    static V: OnceLock<BTreeMap<&'static str, (Value, jsonschema::Validator)>> = OnceLock::new();
    V.get_or_init(|| {
        INPUTS
            .iter()
            .map(|(action, inputs)| {
                let schema = inputs();
                let v =
                    jsonschema::validator_for(&schema).expect("a built-in inputs schema is valid");
                (*action, (schema, v))
            })
            .collect()
    })
    .get(action)
}

/// One definition file as found in a folder.
struct File {
    id: String,
    version: FlowVersion,
    folder: usize,
    sha256: String,
    /// The flow, when it could be read: then every check runs on it.
    flow: Option<SharedFlow>,
}

fn read_dir_sorted(dir: &Path) -> Result<Vec<std::fs::DirEntry>, CheckError> {
    let mut entries = std::fs::read_dir(dir)
        .map_err(|e| CheckError(format!("cannot read {}: {e}", dir.display())))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| CheckError(format!("cannot read {}: {e}", dir.display())))?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    Ok(entries)
}

/// Whether `id` is a flow id, by the format schema's own rule.
pub(crate) fn is_flow_id(id: &str) -> bool {
    static V: OnceLock<jsonschema::Validator> = OnceLock::new();
    V.get_or_init(|| {
        jsonschema::validator_for(&schema_validator().0["properties"]["id"])
            .expect("the built-in id schema is valid")
    })
    .is_valid(&json!(id))
}

fn is_hidden(name: &str) -> bool {
    name.starts_with('.')
}

/// Every `<id>/<version>.json` in `dir`, as `(id, version, path)`; anything else is reported
/// through `stray` with its path relative to `dir`.
fn walk(
    dir: &Path,
    stray: &mut dyn FnMut(String),
) -> Result<Vec<(String, FlowVersion, PathBuf)>, CheckError> {
    if !dir.is_dir() {
        return Err(CheckError(format!("{} is not a folder", dir.display())));
    }
    let mut found = Vec::new();
    for entry in read_dir_sorted(dir)? {
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_hidden(&name) {
            continue;
        }
        // A linked folder is not one: the app's loader does not follow it either.
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            stray(name);
            continue;
        }
        let mut empty = true;
        for file in read_dir_sorted(&entry.path())? {
            let file_name = file.file_name().to_string_lossy().into_owned();
            if is_hidden(&file_name) {
                continue;
            }
            empty = false;
            let version = file_name
                .strip_suffix(".json")
                .and_then(|v| FlowVersion::try_from(v.to_owned()).ok());
            match version {
                Some(v) if file.path().is_file() => found.push((name.clone(), v, file.path())),
                _ => stray(format!("{name}/{file_name}")),
            }
        }
        // `shared/` with nothing in it yet is a folder of flows, not a flow.
        if empty && !is_flow_id(&name) {
            stray(name);
        }
    }
    Ok(found)
}

fn read_capped(path: &Path, cap: usize) -> Result<Option<Vec<u8>>, CheckError> {
    let err = |e: std::io::Error| CheckError(format!("cannot read {}: {e}", path.display()));
    let len = std::fs::metadata(path).map_err(err)?.len();
    if len > cap as u64 {
        return Ok(None);
    }
    std::fs::read(path).map(Some).map_err(err)
}

/// Checks the definitions in `folders` (merged) against what `against` says was published.
pub fn check(folders: &[&Path], against: &[Against]) -> Result<Report, CheckError> {
    check_with_features(folders, against, &features())
}

/// [`check`] with the engine version that introduced each feature (see [`features`]).
pub fn check_with_features(
    folders: &[&Path],
    against: &[Against],
    features: &BTreeMap<String, u32>,
) -> Result<Report, CheckError> {
    let mut report = Report::default();
    let mut files: Vec<File> = Vec::new();
    for (index, dir) in folders.iter().enumerate() {
        let mut strays = Vec::new();
        let found = walk(dir, &mut |file| strays.push(file))?;
        for file in strays {
            report.findings.push(Finding {
                code: "path",
                file: Some(file),
                ..Finding::default()
            });
        }
        for (id, version, path) in found {
            let Some(bytes) = read_capped(&path, MAX_VERSION_BYTES)? else {
                report.findings.push(Finding {
                    code: "size",
                    flow: Some(id),
                    version: Some(version.to_string()),
                    needs: Some(format!("<={MAX_VERSION_BYTES}")),
                    ..Finding::default()
                });
                continue;
            };
            let mut file = File {
                id,
                version,
                folder: index,
                sha256: hex_sha256(&bytes),
                flow: None,
            };
            report
                .findings
                .extend(check_file(&mut file, &bytes, features));
            files.push(file);
        }
    }
    files.sort_by(|a, b| (&a.id, a.version).cmp(&(&b.id, b.version)));
    report
        .findings
        .sort_by(|a, b| (&a.flow, &a.version, &a.file).cmp(&(&b.flow, &b.version, &b.file)));
    for f in &files {
        if f.flow.is_some() {
            report.checked.push(Checked {
                id: f.id.clone(),
                version: f.version.to_string(),
                sha256: f.sha256.clone(),
            });
        }
    }
    let published = published(against)?;
    report.findings.extend(across(&files, &published));
    Ok(report)
}

/// One thing wrong inside a definition. `at` is a JSON pointer of names the format declares,
/// names in [`TRIGGERS`] and flow ids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub code: &'static str,
    pub at: Option<String>,
    pub needs: Option<String>,
}

/// The reason a person sees. It never quotes the definition.
impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self.code {
            "schema" => "it does not match the definition format",
            "action" => "a step names an action this engine does not have",
            "inputs" => "a step's parameters are not what its action takes",
            "floor" => "a parameter asks for more than its floor",
            "engine_too_new" | "engine_too_low" => "it needs another engine version",
            "more" => "there are more problems than these",
            "trigger" => "a trigger has a name that nothing fires",
            "step_twice" => "a step is named twice",
            "deliverable" => "the deliverable is not a step",
            "outcome" => "a trigger counts an outcome the last step never gives",
            "flow_undeclared" => "a step starts a flow that requires.flows does not list",
            "flow_unused" => "requires.flows lists a flow no step starts",
            "refusal_route" => "a refusal route goes to no step of the flow",
            _ => "it holds a value the app cannot read",
        })?;
        match self.at.as_deref() {
            None => {}
            Some("") => f.write_str(", at the top level")?,
            Some(at) => write!(f, ", at {at}")?,
        }
        if let Some(needs) = &self.needs {
            write!(f, " (needs {needs})")?;
        }
        Ok(())
    }
}

/// What reading one definition gave.
#[derive(Debug, Clone, PartialEq)]
pub struct Reading {
    /// The flow, when the app can read it. Reading stops early at a newer engine or a format
    /// mismatch. Only with no problems may it run.
    pub flow: Option<SharedFlow>,
    pub problems: Vec<Problem>,
}

/// Reads one definition and runs every check that needs nothing but the definition. The app's
/// loader and `tamma flow check` both use this, so they never disagree.
pub fn read_definition(doc: &Value, features: &BTreeMap<String, u32>) -> Reading {
    read_definition_for_engine(doc, features, ENGINE_API_VERSION)
}

/// [`read_definition`] as an engine of version `this_engine` would.
pub fn read_definition_for_engine(
    doc: &Value,
    features: &BTreeMap<String, u32>,
    this_engine: u32,
) -> Reading {
    let problem =
        |code: &'static str, at: Option<String>, needs: Option<String>| Problem { code, at, needs };
    let capped = |mut problems: Vec<Problem>| {
        if problems.len() > MAX_PROBLEMS {
            problems.truncate(MAX_PROBLEMS);
            problems.push(problem("more", None, None));
        }
        problems
    };
    let stopped = |problems: Vec<Problem>| Reading {
        flow: None,
        problems: capped(problems),
    };
    // The engine first: a definition for a newer engine may use what this one cannot read.
    let declared = doc["requires"]["engine"]
        .as_str()
        .and_then(|e| EngineAtLeast::try_from(e.to_owned()).ok());
    if let Some(engine) = declared.filter(|e| e.0 > this_engine) {
        let needs = Some(String::from(engine));
        return stopped(vec![problem("engine_too_new", None, needs)]);
    }
    let pointers = refused_at(schema_validator(), doc);
    if !pointers.is_empty() {
        let found = pointers
            .into_iter()
            .map(|at| problem("schema", Some(at), None));
        return stopped(found.collect());
    }
    let mut out = Vec::new();
    let stages = doc["stages"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let mut started: Vec<(String, String)> = Vec::new();
    let mut step_ids = BTreeSet::new();
    let (max_steps_cap, max_rounds_cap, max_review_cap, max_attempts_cap) =
        shared_flows::FLOW_BOUNDS_CEILINGS;
    if let Some(bounds) = doc.get("bounds").and_then(Value::as_object) {
        for (field, cap) in [
            ("max_steps", max_steps_cap),
            ("max_rounds", max_rounds_cap),
            ("max_review_rounds", max_review_cap),
        ] {
            if bounds
                .get(field)
                .and_then(Value::as_u64)
                .is_some_and(|v| v > cap as u64)
            {
                out.push(problem(
                    "floor",
                    Some(format!("/bounds/{field}")),
                    Some(format!("<={cap}")),
                ));
            }
        }
    }
    for (i, stage) in stages.iter().enumerate() {
        if !step_ids.insert(stage["stage_id"].as_str()) {
            let at = format!("/stages/{i}/stage_id");
            out.push(problem("step_twice", Some(at), None));
        }
        if stage["kind"].as_str() == Some("model") {
            if stage
                .get("max_attempts")
                .and_then(Value::as_u64)
                .is_some_and(|v| v > max_attempts_cap as u64)
            {
                out.push(problem(
                    "floor",
                    Some(format!("/stages/{i}/max_attempts")),
                    Some(format!("<={max_attempts_cap}")),
                ));
            }
            continue;
        }
        let action = stage["action"].as_str().unwrap_or_default();
        let params = &stage["params"];
        let base = format!("/stages/{i}/params");
        if let Some(flow) = params["flow"].as_str() {
            started.push((flow.to_owned(), format!("{base}/flow")));
        }
        let Some(takes) = inputs_validator(action) else {
            out.push(problem("action", Some(format!("/stages/{i}/action")), None));
            continue;
        };
        let mut floored = BTreeSet::new();
        for f in floors(action) {
            if params[f.param].as_u64().is_some_and(|asked| asked > f.max) {
                let at = format!("/{}", f.param);
                out.push(problem(
                    "floor",
                    Some(format!("{base}{at}")),
                    Some(format!("<={}", f.max)),
                ));
                floored.insert(at);
            }
        }
        let refused = refused_at(takes, params);
        if refused.is_empty() && !shared_flows::takes(action, params) {
            // The schema counts 2.0 as a whole number; the action does not.
            out.push(problem("unreadable", Some(base.clone()), None));
        }
        out.extend(
            refused
                .difference(&floored)
                .map(|at| problem("inputs", Some(format!("{base}{at}")), None)),
        );
    }
    if let Some(deliverable) = doc["deliverable"].as_str() {
        if !step_ids.contains(&Some(deliverable)) {
            out.push(problem("deliverable", Some("/deliverable".into()), None));
        }
    }
    // A refusal route names an outcome and a target this engine can go to: the schema checks
    // the keys, this the targets (a step of the flow, or `continue`, `same_stage`, `person`).
    if let Some(routes) = doc["refusal_routes"].as_object() {
        let ids: Vec<&str> = step_ids.iter().flatten().copied().collect();
        for (outcome, target) in routes {
            if !crate::devruns::refusal::route_reaches(target.as_str().unwrap_or_default(), &ids) {
                let at = format!("/refusal_routes/{outcome}");
                out.push(problem("refusal_route", Some(at), None));
            }
        }
    }
    let need = min_engine_with(features, doc);
    if declared.is_some_and(|d| d.0 < need) {
        out.push(problem("engine_too_low", None, Some(format!(">={need}"))));
    }
    let fired = |name: &str| Trigger::named(name).is_some();
    if doc["triggers"]
        .as_object()
        .is_some_and(|t| !t.keys().all(|name| fired(name)))
    {
        // The name is the author's own, so the pointer stops before it.
        let known: Vec<&str> = TRIGGERS.iter().map(|t| t.id).collect();
        let needs = format!("one of {}", known.join(", "));
        out.push(problem("trigger", Some("/triggers".into()), Some(needs)));
    }
    // The outcomes a trigger counts are ones its last step's primitive gives.
    let last = stages
        .last()
        .and_then(|s| s["action"].as_str())
        .and_then(shared_flows::primitive);
    if let (Some(last), Some(triggers)) = (last, doc["triggers"].as_object()) {
        for (name, rule) in triggers.iter().filter(|(name, _)| fired(name)) {
            let counted = rule["outcomes"].as_array().into_iter().flatten();
            for (j, o) in counted.enumerate() {
                if !o.as_str().is_some_and(|o| last.outcomes.contains(&o)) {
                    let at = format!("/triggers/{name}/outcomes/{j}");
                    out.push(problem("outcome", Some(at), None));
                }
            }
        }
    }
    let declared_flows = doc["requires"]["flows"].as_object();
    for (flow, at) in &started {
        if !declared_flows.is_some_and(|d| d.contains_key(flow)) {
            out.push(problem("flow_undeclared", Some(at.clone()), None));
        }
    }
    for flow in declared_flows.into_iter().flat_map(|d| d.keys()) {
        if !started.iter().any(|(s, _)| s == flow) {
            let at = format!("/requires/flows/{flow}");
            out.push(problem("flow_unused", Some(at), None));
        }
    }
    let flow = serde_json::from_value::<SharedFlow>(doc.clone()).ok();
    if flow.is_none() {
        // The format allows any number of digits; the app reads 32 or 64 bits.
        out.push(problem("unreadable", None, None));
    }
    Reading {
        flow,
        problems: capped(out),
    }
}

/// The checks on one file: where it sits, then [`read_definition`].
fn check_file(file: &mut File, bytes: &[u8], features: &BTreeMap<String, u32>) -> Vec<Finding> {
    let finding = |p: Problem| Finding {
        code: p.code,
        flow: Some(file.id.clone()),
        version: Some(file.version.to_string()),
        sha256: Some(file.sha256.clone()),
        file: None,
        at: p.at,
        needs: p.needs,
    };
    let only = |code: &'static str| {
        vec![finding(Problem {
            code,
            at: None,
            needs: None,
        })]
    };
    if shared_flows::built_in(&file.id) && !shared_flows::is_store_owned_devrun(&file.id) {
        return only("built_in");
    }
    let Ok(doc) = parse_json(bytes) else {
        return only("json");
    };
    if shared_flows::built_in_for(&file.id, shared_flows::doc_has_model_stages(&doc)) {
        return only("built_in");
    }
    if doc["id"].as_str() != Some(file.id.as_str())
        || doc["version"].as_str() != Some(file.version.to_string().as_str())
    {
        return only("path");
    }
    let reading = read_definition(&doc, features);
    let findings = reading.problems.into_iter().map(finding).collect();
    file.flow = reading.flow;
    findings
}

/// What `against` says was published: `(id, version) → sha256`, merged.
fn published(against: &[Against]) -> Result<BTreeMap<(String, FlowVersion), String>, CheckError> {
    let mut all = BTreeMap::new();
    for source in against {
        let found = match source {
            Against::Folder(dir) => {
                let mut strays = Vec::new();
                let found = walk(dir, &mut |file| strays.push(file))?;
                // A folder of another shape would read as nothing published, and pass.
                if let Some(stray) = strays.first() {
                    return Err(CheckError(format!(
                        "cannot compare with {}: {stray} is not <id>/<major.minor.patch>.json",
                        dir.display()
                    )));
                }
                let mut map = BTreeMap::new();
                for (id, version, path) in found {
                    let bytes = std::fs::read(&path)
                        .map_err(|e| CheckError(format!("cannot read {}: {e}", path.display())))?;
                    map.insert((id, version), hex_sha256(&bytes));
                }
                map
            }
            Against::Index(path) => index_hashes(path)?,
        };
        for (key, sha) in found {
            if let Some(was) = all.insert(key.clone(), sha.clone()) {
                if was != sha {
                    return Err(CheckError(format!(
                        "two --against sources disagree on {}@{}",
                        key.0, key.1
                    )));
                }
            }
        }
    }
    Ok(all)
}

/// The hashes a store index lists. A signed index is decoded, not verified: the deploy and
/// the app verify it; here it only says what was published.
fn index_hashes(path: &Path) -> Result<BTreeMap<(String, FlowVersion), String>, CheckError> {
    let bad = |why: &str| CheckError(format!("{} is not a flow index: {why}", path.display()));
    let bytes = read_capped(path, MAX_INDEX_BYTES)?.ok_or_else(|| bad("too large"))?;
    let mut doc = parse_json(&bytes).map_err(|_| bad("not JSON"))?;
    if doc["schema"] == SIGNED_INDEX_SCHEMA {
        use base64::Engine as _;
        let payload = doc["payload"].as_str().ok_or_else(|| bad("no payload"))?;
        let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(payload.trim_end_matches('='))
            .map_err(|_| bad("the payload is not base64url"))?;
        doc = parse_json(&raw).map_err(|_| bad("the payload is not JSON"))?;
    }
    if doc["schema"] != INDEX_SCHEMA {
        return Err(bad(&format!("its schema is not {INDEX_SCHEMA}")));
    }
    let flows = doc["flows"].as_object().ok_or_else(|| bad("no flows"))?;
    let mut map = BTreeMap::new();
    for (id, entry) in flows {
        if !is_flow_id(id) {
            return Err(bad("a flow id is not one"));
        }
        let versions = entry["versions"]
            .as_object()
            .ok_or_else(|| bad("a flow has no versions"))?;
        for (version, v) in versions {
            let parsed = FlowVersion::try_from(version.clone())
                .map_err(|_| bad("a version is not major.minor.patch"))?;
            let sha = v["sha256"]
                .as_str()
                .filter(|s| s.len() == 64 && s.bytes().all(|b| b"0123456789abcdef".contains(&b)))
                .ok_or_else(|| bad("a version has no sha256"))?;
            map.insert((id.clone(), parsed), sha.to_owned());
        }
    }
    Ok(map)
}

/// The checks across files: duplicates, published versions, bumps and required flows.
fn across(files: &[File], published: &BTreeMap<(String, FlowVersion), String>) -> Vec<Finding> {
    let mut out = Vec::new();
    let of = |id: &str, version: FlowVersion| Finding {
        flow: Some(id.to_owned()),
        version: Some(version.to_string()),
        ..Finding::default()
    };
    let mut by_id: BTreeMap<&str, Vec<&File>> = BTreeMap::new();
    for f in files {
        by_id.entry(f.id.as_str()).or_default().push(f);
    }
    for (id, versions) in &by_id {
        let folders: BTreeSet<usize> = versions.iter().map(|f| f.folder).collect();
        if folders.len() > 1 {
            out.push(Finding {
                code: "duplicate",
                flow: Some((*id).to_owned()),
                ..Finding::default()
            });
        }
        let newest_published = published
            .keys()
            .filter(|(p, _)| p == id)
            .map(|(_, v)| *v)
            .max();
        for (i, new) in versions.iter().enumerate() {
            if published.contains_key(&(new.id.clone(), new.version)) {
                continue;
            }
            if newest_published.is_some_and(|n| n > new.version) {
                out.push(Finding {
                    code: "below_newest",
                    sha256: Some(new.sha256.clone()),
                    ..of(id, new.version)
                });
                continue;
            }
            // The same version twice is already a `duplicate`.
            let old = i.checked_sub(1).map(|p| versions[p]);
            let Some(old) = old.filter(|o| o.version != new.version) else {
                continue;
            };
            if let (Some(o), Some(n)) = (&old.flow, &new.flow) {
                let needs = needed_bump(o, n);
                if !needs.met_by(old.version, new.version) {
                    out.push(Finding {
                        code: "bump",
                        sha256: Some(new.sha256.clone()),
                        needs: Some(needs.name().to_owned()),
                        ..of(id, new.version)
                    });
                }
            }
        }
    }
    // Every range a flow requires matches a version here or published.
    let known: BTreeSet<(&str, FlowVersion)> = files
        .iter()
        .map(|f| (f.id.as_str(), f.version))
        .chain(published.keys().map(|(id, v)| (id.as_str(), *v)))
        .collect();
    for f in files {
        let flows = f.flow.iter().flat_map(|flow| &flow.requires.flows);
        for (flow, range) in flows {
            let met = known
                .iter()
                .any(|(id, v)| *id == flow.as_str() && range.matches(*v));
            if !met {
                out.push(Finding {
                    code: "flow_range",
                    sha256: Some(f.sha256.clone()),
                    at: Some(format!("/requires/flows/{flow}")),
                    ..of(&f.id, f.version)
                });
            }
        }
    }
    for ((id, version), sha) in published {
        match files.iter().find(|f| &f.id == id && f.version == *version) {
            Some(f) if &f.sha256 != sha => out.push(Finding {
                code: "changed",
                sha256: Some(f.sha256.clone()),
                ..of(id, *version)
            }),
            Some(_) => {}
            None => out.push(Finding {
                code: "removed",
                sha256: Some(sha.clone()),
                ..of(id, *version)
            }),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[should_panic(expected = "the step sample.step has no action in the shipped matrix")]
    fn a_step_with_no_matrix_action_is_never_in_the_catalog() {
        matrix_action(&Primitive {
            id: "sample.step",
            level: 0,
            action_key: "platform-task:no.such.action",
            mutating: false,
            title: "Sample",
            description: "A made-up step.",
            outcomes: &[],
            after: &[],
            needs_own_run: false,
        });
    }
}
