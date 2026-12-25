//! The contract's examples this client does not carry yet, by name. The contract tests skip
//! exactly these. `every_gap_is_still_one` fails when one of them round-trips (remove it here), when
//! it fails in another way than listed, or when the contract no longer has it.
//!
//! What the server does is from tamma-brain f5eb13b: `STEP_CAPABILITY_RULES` and
//! `AwaitHumanDirective::lacks` (`tamma-brain-protocol/src/v1.rs`), applied by `deliver`
//! (`tamma-brain-server/src/routes.rs`) to every next-step and respond answer, stored ones
//! included. A cell refuses the start of such a flow (`422 client_update_required`). This
//! client declares `optional_max_turns`, `reads_stages`, `for_each`, `calls_and_fill`, `seats`,
//! `stage_prompts` and `file_issue`, and none of the capabilities named below.

/// How this client fails an example.
#[derive(Debug)]
pub enum Gap {
    /// It does not parse, so nothing runs on a part of it.
    Refused,
    /// It parses, and these fields (JSON pointers) are gone without a word.
    Loses(&'static [&'static str]),
}
use Gap::{Loses, Refused};

pub struct Group {
    /// What it is, and the issue or branch that will carry it.
    pub support: &'static str,
    /// What this client does today with one, and whether the server can send it one.
    pub today: &'static str,
    /// `(section, name, how it fails)`; the names are `example_name`'s.
    pub examples: &'static [(&'static str, &'static str, Gap)],
}

pub const NOT_SUPPORTED_YET: &[Group] = &[
    Group {
        support: "engine 17, `read_only` steps: #1174",
        today: "It would run the step with every tool the call allows, so the step could change \
                something. The server does not send it: held back without `read_only_steps`.",
        examples: &[
            ("steps", "inspect_target", Loses(&["/read_only"])),
            ("decisions", "inspect_target", Loses(&["/body/read_only"])),
        ],
    },
    Group {
        support: "a wait option's `approves`: tamma#892, #1215",
        today: "CAN REACH THIS CLIENT: no capability gates it. It asks the person as before. When \
                the bound plan cannot be verified, a fixed list of rejecting names decides which \
                answers it still takes: an approving option called `edit` would pass.",
        examples: &[(
            "waits.kinds",
            "ask_post wait-approves",
            Loses(&["/options/0/approves"]),
        )],
    },
    Group {
        support: "`nothing_to_do`: tamma#893, branch feat/nothing-to-do-outcome",
        today:
            "CAN REACH THIS CLIENT: `accepts_action_outcomes` has no capability, and leaving it \
                unread is allowed. It means that the client sends no other outcome, and this one \
                does not: nothing to commit stays a failed step. The receipt is only ever sent by \
                a client.",
        examples: &[
            ("steps", "commit", Loses(&["/accepts_action_outcomes"])),
            (
                "receipts",
                "commit failed nothing_to_do git_action.nothing_to_commit",
                Refused,
            ),
        ],
    },
    Group {
        support: "engine 18, pull request delivery: #1171, and `preview.teardown`: #1218",
        today: "Only ever sent by a client, and this one makes none of these calls: held back \
                without `pr_delivery` or `preview_teardown`. Its receipts leave out any action key \
                but the delivery ones, and the note.",
        examples: &[
            (
                "receipts",
                "succeeded done no_checks passed",
                Loses(&["/notes"]),
            ),
            (
                "receipts",
                "merge_pull_request succeeded done",
                Loses(&["/action_key"]),
            ),
            (
                "receipts",
                "merge_pull_request failed",
                Loses(&["/action_key"]),
            ),
            (
                "receipts",
                "merge_pull_request failed denied",
                Loses(&["/action_key"]),
            ),
            (
                "receipts",
                "forge.pr.checks.wait failed",
                Loses(&["/action_key"]),
            ),
            (
                "receipts",
                "forge.pr.checks.wait failed denied",
                Loses(&["/action_key"]),
            ),
            (
                "receipts",
                "preview.teardown succeeded done",
                Loses(&["/action_key"]),
            ),
            (
                "receipts",
                "preview.teardown failed",
                Loses(&["/action_key"]),
            ),
            (
                "receipts",
                "preview.teardown failed denied",
                Loses(&["/action_key"]),
            ),
        ],
    },
    Group {
        support: "engine 19, shared local flows (`local_flow.run`): #1216",
        today: "Only ever sent by a client, and this one makes no such call: held back without \
                `local_flows`.",
        examples: &[
            (
                "receipts",
                "local_flow.run succeeded done",
                Loses(&["/action_key"]),
            ),
            ("receipts", "local_flow.run failed", Loses(&["/action_key"])),
            (
                "receipts",
                "local_flow.run failed denied",
                Loses(&["/action_key"]),
            ),
        ],
    },
    Group {
        support: "engine 21, `forge_action` and `params` on a `git_action`: #1217",
        today: "The server does not send them: held back without `git_branch_delete_local`, \
                `forge_pr_comment` or `forge_pr_review_comment`.",
        examples: &[
            ("exact_calls", "git_action git.branch.delete.local", Refused),
            ("exact_calls", "forge_action forge.pr.comment", Refused),
            (
                "exact_calls",
                "forge_action forge.pr.review.comment",
                Refused,
            ),
        ],
    },
    Group {
        support: "engine 21, the `red_tests_edited` question: #1142",
        today: "Only ever sent by a client; this one does not send the value.",
        examples: &[("receipts", "succeeded criterion_backed", Refused)],
    },
    Group {
        support: "engine 22, refusals, disputes and measured failures: #1146 (PR #1149)",
        today: "It would run a step sent back for a refusal as any retry, and ask a `needs_debug` \
                question without its measured failure. The server does not send them: held back \
                without `refusal_dispute`. The receipts and the start are only ever sent by a \
                client. The errors answer requests this client does not make.",
        examples: &[
            ("steps", "green red_tests_edited", Loses(&["/refusal"])),
            ("steps", "green evidence_missing", Loses(&["/refusal"])),
            ("steps", "red_review red_tests_edited", Loses(&["/refusal"])),
            ("steps", "verify_refusal", Refused),
            ("exact_calls", "verify_refusal", Refused),
            (
                "waits.kinds",
                "green wait-green-2",
                Loses(&["/measured_failure"]),
            ),
            ("receipts", "needs_revision existing_tests_edited", Refused),
            (
                "receipts",
                "needs_revision not_edited lifted",
                Loses(&["/dispute", "/verification"]),
            ),
            (
                "receipts",
                "needs_revision tests_wrong",
                Loses(&["/dispute"]),
            ),
            ("receipts", "succeeded upheld", Loses(&["/verification"])),
            ("start_requests", "desktop-debug", Refused),
            ("cell_errors", "no_measured_failure", Refused),
            ("cell_errors", "outcome_not_allowed", Refused),
            ("cell_errors", "unexpected_dispute", Refused),
            ("cell_errors", "unexpected_measured_failure", Refused),
        ],
    },
    Group {
        support: "runs the cell cannot read (tamma#888): #1168",
        today: "CAN REACH THIS CLIENT, as the gateway's `conflict` with this name in its message. \
                That parses, and the run fails as on any conflict.",
        examples: &[("cell_errors", "run_unreadable", Refused)],
    },
];

/// Whether the contract tests skip the example `name` of `section`.
pub fn is_gap(section: &str, name: &str) -> bool {
    NOT_SUPPORTED_YET
        .iter()
        .flat_map(|g| g.examples)
        .any(|(s, n, _)| *s == section && *n == name)
}
