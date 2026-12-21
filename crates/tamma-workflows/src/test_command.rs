//! The test command stage: before a run needs a confirmed test command and the project has
//! none, Tamma asks the person once, with a card, which command checks work in this project.
//!
//! * **Candidates** come from the project's file names and manifests only (see the host's
//!   project config, `test_candidates`); nothing is run to find them.
//! * **One card per project.** The card is the project's, not a run's (`test-command:<project>`).
//!   Every run that needs it waits on the same card, and once it is answered no run asks again.
//! * **Person only.** Tamma, its agents and schedules never answer it. A benchmark kit's
//!   simulated person answers it like any other card (`tamma unattended approvals`).
//! * **Stored where the check reads it.** The answer goes to the project's runtime config
//!   through [`TestCommandStore`]: a confirmed `project.test_command`, or
//!   `project.test_command_declined`. A decline ends the waiting runs not done.
//! * **The lint command too.** While the project has no confirmed lint command, the card also
//!   offers the ones its files configure (`lint_candidates`). The person may confirm one (as
//!   shown or edited) with the test command; it is then stored as `project.lint_command`, with
//!   the digest of what it runs, and the waiting runs check with it. Cleared, the offer is
//!   declined until it changes. A project whose test command is already confirmed gets the
//!   same card for lint only (`lint_only`), once, when a run with no lint command reaches
//!   this stage. A confirmed lint command whose definition changed is offered again.
//! * **One ask, at the start.** Approving a start card that shows the test and lint commands
//!   (as shown, or as the person edited them there) confirms them through the same store
//!   (`TEST_COMMAND.START.CONFIRMED`, `source: start_card`), so the card is not asked later. It
//!   still is when nothing was confirmed at the start, when what a confirmed command runs
//!   changed or is gone (its definition digest), or when a run carries a different test
//!   command than the confirmed one (offered first, for the person to pick).
//! * **Private.** The command text and the folder stay in the card's bookmark and the local
//!   store; events carry ids, kinds and counts only.

use std::path::Path;
use std::sync::Arc;

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

use crate::engine::{load_workflow, Step, WorkflowRow};
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::service::{lock, Workflows};
use crate::tasks::{
    consume_bookmark, create_task, get_bookmark, get_task, open_bookmark, Gate, NewTask,
    RespondParams, TaskItem, TaskResponse,
};

/// The card's task kind (and its bookmark gate).
pub const KIND: &str = "test_command";
/// The failed check a run ends with when the person declined.
pub const FAILED_CHECK: &str = "test_command";
/// The test command's part of the person's answer on the card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandAnswer<'a> {
    /// The card did not ask about it (a lint-only card): left as it is.
    Unasked,
    /// The person confirmed this command.
    Confirmed(&'a [String]),
    /// The person declined: runs that need it end not done.
    Declined,
}

/// The lint command's part of the person's answer on the card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LintAnswer<'a> {
    /// The card did not offer lint, or the person's client said nothing about it: left as it
    /// is.
    Unasked,
    /// The person confirmed this command.
    Confirmed(&'a [String]),
    /// The person declined what the card offered: these commands, as the card showed them.
    Declined(&'a [Vec<String>]),
}

/// Records the person's answer for the project at a folder: its test command, then its lint
/// command.
pub type TestCommandStore =
    Arc<dyn Fn(&Path, CommandAnswer<'_>, LintAnswer<'_>) -> Result<()> + Send + Sync>;

/// Where a project stands on its test command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestCommandState {
    /// Confirmed: runs use it.
    Confirmed(Vec<String>),
    /// The person declined: runs that need it end not done.
    Declined,
    /// Waiting for the person's answer on the project's card.
    Asked {
        task_id: String,
        bookmark_id: String,
    },
}

/// The card's owner id: one per project.
pub fn card_owner(project_id: &str) -> String {
    format!("test-command:{project_id}")
}

/// The confirmed test command in a project config: the person's answer, read from Tamma's
/// own runtime config only (`test_command_confirmed`, never a repository file and never
/// another command's confirmation), and only while what it runs is what it ran when it was
/// confirmed (the definition digests match).
pub(crate) fn confirmed_in(config: &Value) -> Option<Vec<String>> {
    confirmed_with(config, "test_command")
}

/// The confirmed lint command in a project config, bound the same way as the test command:
/// the person's `project.lint_command` from Tamma's own runtime config
/// (`lint_command_confirmed`), only while what it runs is what it ran when confirmed.
pub(crate) fn confirmed_lint_in(config: &Value) -> Option<Vec<String>> {
    confirmed_with(config, "lint_command")
}

fn confirmed_with(config: &Value, key: &str) -> Option<Vec<String>> {
    let argv: Vec<String> =
        serde_json::from_value(config[format!("{key}_confirmed")].clone()).ok()?;
    let stored = config[format!("{key}_fingerprint")].as_str()?;
    let current = config[format!("{key}_current_fingerprint")].as_str()?;
    (!argv.is_empty() && !stored.is_empty() && stored == current).then_some(argv)
}

/// Whether a start's or run's check command `argv` needs nobody's OK (P0 v0.1.61: running and
/// testing the project never asks within the autonomy dial). It does only when all of these
/// hold, and asks otherwise (fail closed):
///
/// - it is one of the checks the project's own files declare for its slot (`test_candidates`
///   for the test command, `lint_candidates` for the lint command, which the host reads from
///   the project's manifests and never runs), and the person has not declined that check;
/// - every argument is a plain word that shows as it runs (no space, quote, shell, glob,
///   home, parent or absolute path character);
/// - what it runs is known and read: the command itself, and for a package script every body
///   the package manager runs for it (`pre<name>`, `<name>`, `post<name>` from package.json),
///   with no package-manager setting that changes the shell. A Makefile recipe, a script that
///   runs another runner (`npm run x`, `make`, `npx` …) or a script that cannot be read asks;
/// - the shell classifier reads the command and each body, at the project folder, as plain
///   local runs there (`shell.run.local`): nothing but the missing OS sandbox raised them (no
///   wrapper, pipe to a shell, elevation, network, secret or path outside the folder). Checks
///   run on the host without an OS sandbox, and the classifier is told so: only its `no_sandbox`
///   raise is set aside, because what runs was read and is the project's own local code;
/// - the person's autonomy settings automate `shell.run.local` at its own level (40 <= the
///   default dial 75): at dial 30, or with it (or its group) switched to asking, it asks.
pub(crate) fn check_runs_under_dial(
    conn: &Connection,
    repo: &Path,
    config: &Value,
    argv: &[String],
    lint: bool,
) -> Result<bool> {
    use crate::governance::Decision;
    let plain = |a: &String| {
        !a.is_empty()
            && !a.starts_with(['/', '~', '-'])
            && !a.split('/').any(|part| part == "..")
            && a.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_./:=@+,".contains(c))
    };
    if argv.is_empty() || !argv.iter().all(plain) {
        return Ok(false);
    }
    let slot = if lint { "lint" } else { "test" };
    let declared =
        serde_json::from_value::<Vec<Vec<String>>>(config[format!("{slot}_candidates")].clone())
            .unwrap_or_default()
            .iter()
            .any(|c| c.as_slice() == argv);
    if !declared || config[format!("{slot}_command_declined")] == true {
        return Ok(false);
    }
    let Ok(folder) = tamma_core::paths::canonicalize(repo) else {
        return Ok(false);
    };
    if !folder.is_dir() {
        return Ok(false);
    }
    let Some(runs) = what_check_runs(&folder, argv) else {
        return Ok(false);
    };
    // The command itself was resolved above (a package script's bodies follow it); each body
    // must not run another runner Tamma did not read.
    let read_all = runs
        .iter()
        .enumerate()
        .all(|(i, command)| local_run(&folder, command, i > 0));
    if runs.is_empty() || !read_all {
        return Ok(false);
    }
    let Some(level) = tamma_decide::matrix::shipped_matrix()
        .action_by_id(LOCAL_RUN)
        .map(|a| a.level)
    else {
        return Ok(false);
    };
    let run = crate::policy::decide_at_level(conn, LOCAL_RUN, level)?;
    Ok(run.decision == Decision::Automated)
}

/// Whether `argv`, at `repo`, is a command a reply in chat may confirm: the shell classifier
/// finds nothing dangerous in it (no shell or opaque wrapper, elevation, network, secret, path
/// outside the folder, or action it cannot name, and nothing at the always-ask levels). The
/// missing OS sandbox alone does not count: every check runs without one. Anything else is
/// approved only with the card's button.
pub(crate) fn safe_to_confirm_in_chat(repo: &Path, argv: &[String]) -> bool {
    use tamma_decide::matrix::{
        classify_call_with_map, shipped_matrix, CommandMap, MatchContext, ShippedLevels, ToolCall,
        ACTION_MISSING, SHELL_OPAQUE,
    };
    let Ok(folder) = tamma_core::paths::canonicalize(repo) else {
        return false;
    };
    let Some(first) = argv.first() else {
        return false;
    };
    // A bare Windows program name (`npm.cmd`) reads as the program; a path stays as written.
    let program = if first.contains(['/', '\\']) {
        first.as_str()
    } else {
        program_name(first)
    };
    let words = std::iter::once(program).chain(argv[1..].iter().map(String::as_str));
    let Some(command) = shlex::try_join(words).ok() else {
        return false;
    };
    // No turn here: the environment this process passes on, as the classifier read it before.
    let ctx = MatchContext::for_run(&folder)
        .with_cwd(&folder)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::of_this_process())
        .with_sandbox_verified(false);
    let cls = classify_call_with_map(
        shipped_matrix(),
        &ctx,
        &ToolCall::Bash { command },
        CommandMap::builtin_ref(),
        &ShippedLevels,
    );
    !cls.elevated
        && !cls.opaque_wrapper
        && !cls.part_decisions.is_empty()
        && cls.part_decisions.iter().all(|p| {
            matches!(p.raised_by.as_deref(), None | Some("no_sandbox"))
                && !p.inline_code
                && p.level < 90
                && ![SHELL_OPAQUE, ACTION_MISSING, "unknown"].contains(&p.action_id.as_str())
                && !p.action_id.starts_with("shell.run.elevated")
        })
}

/// The action a project's own local check runs as.
const LOCAL_RUN: &str = "shell.run.local";

/// The largest package-manager config file read (larger asks).
const CONFIG_MAX_BYTES: u64 = 64 * 1024;

/// Package managers whose `run` reads the script from package.json.
const PACKAGE_MANAGERS: [&str; 4] = ["npm", "pnpm", "yarn", "bun"];

/// Programs whose argument is another command Tamma would have to read too (a nested runner,
/// a shell, an environment or privilege wrapper, a task runner whose task is defined in a file
/// Tamma does not read): a check that runs one asks.
const NESTED_RUNNERS: [&str; 40] = [
    "npm", "pnpm", "yarn", "bun", "npx", "pnpx", "bunx", "corepack", "make", "gmake", "sh", "bash",
    "zsh", "dash", "fish", "env", "xargs", "eval", "exec", "sudo", "doas", "nohup", "uv", "uvx",
    "poetry", "pipenv", "pdm", "hatch", "bundle", "rake", "gradle", "gradlew", "mvn", "mvnw",
    "sbt", "deno", "tox", "nox", "just", "task",
];

/// Whether a command part runs another command Tamma did not read: a [`NESTED_RUNNERS`]
/// program (a package manager only when `package_manager_ok`, for the command whose script
/// bodies were read), or `cargo run` / `go run` (code the check builds and runs).
fn runs_another(program: &str, subcommand: Option<&str>, package_manager_ok: bool) -> bool {
    let program = program_name(program).to_ascii_lowercase();
    let program = program.as_str();
    if package_manager_ok && PACKAGE_MANAGERS.contains(&program) {
        return false;
    }
    NESTED_RUNNERS.contains(&program)
        || (matches!(program, "cargo" | "go")
            && subcommand.is_some_and(|sub| sub.eq_ignore_ascii_case("run")))
}

/// The program name a declared command runs, without a Windows `.cmd`/`.exe`/`.bat` suffix
/// (`npm.cmd` is `npm`), lowercased only for that suffix.
fn program_name(word: &str) -> &str {
    let base = word.rsplit(['/', '\\']).next().unwrap_or(word);
    for suffix in [".cmd", ".exe", ".bat"] {
        // Compare bytes first: an ASCII suffix that matches ends on a character boundary, so
        // the slice below never splits a multi-byte character.
        let cut = base.len().saturating_sub(suffix.len());
        if base.len() > suffix.len()
            && base.as_bytes()[cut..].eq_ignore_ascii_case(suffix.as_bytes())
            && base.is_char_boundary(cut)
        {
            return &base[..cut];
        }
    }
    base
}

/// Everything `argv` runs as command text: the command itself (its program without a Windows
/// suffix), and for a package script each body the package manager runs for it. `None` when
/// that cannot be known: a Makefile target (its recipe is not read), a package script not
/// declared or not readable, or a package-manager config that sets the shell.
fn what_check_runs(folder: &Path, argv: &[String]) -> Option<Vec<String>> {
    let program = program_name(&argv[0]);
    let mut words: Vec<&str> = vec![program];
    words.extend(argv[1..].iter().map(String::as_str));
    if matches!(program, "make" | "gmake")
        || runs_another(program, argv.get(1).map(String::as_str), true)
    {
        return None;
    }
    let mut out = vec![words.join(" ")];
    if !PACKAGE_MANAGERS.contains(&program) {
        return Some(out);
    }
    let script = match words.as_slice() {
        [_, "run" | "run-script", script] => *script,
        [_, script @ "test"] => *script,
        _ => return None,
    };
    // A package-manager config can change the shell a script runs in.
    for file in [
        ".npmrc",
        ".yarnrc",
        ".yarnrc.yml",
        "bunfig.toml",
        ".pnpmfile.cjs",
        ".pnpmfile.mjs",
        "pnpmfile.js",
        "pnpmfile.cjs",
        "pnpmfile.mjs",
    ] {
        let path = folder.join(file);
        let Ok(meta) = path.symlink_metadata() else {
            continue;
        };
        // A pnpmfile is code the package manager loads; a link or anything but a small
        // regular file is not read.
        if file.contains("pnpmfile") || !meta.is_file() || meta.len() > CONFIG_MAX_BYTES {
            return None;
        }
        let text = std::fs::read_to_string(&path).ok()?.to_ascii_lowercase();
        if [
            "shell",
            "node-options",
            "node_options",
            "nodeoptions",
            "yarnpath",
            "preload",
            "plugins",
            "onload-script",
            "onload_script",
        ]
        .iter()
        .any(|key| text.contains(key))
        {
            return None;
        }
    }
    let manifest = folder.join("package.json");
    let meta = manifest.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > 256 * 1024 {
        return None;
    }
    let package: Value = serde_json::from_slice(&std::fs::read(manifest).ok()?).ok()?;
    let scripts = package["scripts"].as_object()?;
    let body = |name: &str| scripts.get(name).map(|v| v.as_str().map(str::to_owned));
    out.push(body(script)??);
    for hook in [format!("pre{script}"), format!("post{script}")] {
        if let Some(text) = body(&hook) {
            out.push(text?);
        }
    }
    Some(out)
}

/// Whether the shell classifier reads `command`, at `folder`, as plain local runs there: every
/// part `shell.run.local`, raised by nothing but the missing OS sandbox (checks run on the
/// host, and the classifier is told so), no part runs code given inline, and no part runs
/// another runner or shell (the command itself may be the package manager whose script bodies
/// were read; a script `body` may not, by part or by word).
fn local_run(folder: &Path, command: &str, body: bool) -> bool {
    use tamma_decide::matrix::{
        classify_call_with_map, shipped_matrix, CommandMap, MatchContext, ShippedLevels, ToolCall,
    };
    let command = command.trim();
    if command.is_empty() || command.len() > 2_000 {
        return false;
    }
    let Some(words) = shlex::split(command) else {
        return false;
    };
    if body
        && words
            .iter()
            .any(|w| NESTED_RUNNERS.contains(&program_name(w).to_ascii_lowercase().as_str()))
    {
        return false;
    }
    // No turn here: the environment this process passes on, as the classifier read it before.
    let ctx = MatchContext::for_run(folder)
        .with_cwd(folder)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::of_this_process())
        .with_sandbox_verified(false);
    let cls = classify_call_with_map(
        shipped_matrix(),
        &ctx,
        &ToolCall::Bash {
            command: command.to_owned(),
        },
        CommandMap::builtin_ref(),
        &ShippedLevels,
    );
    cls.action_id == LOCAL_RUN
        && !cls.elevated
        && !cls.opaque_wrapper
        && !cls.part_decisions.is_empty()
        && cls.part_decisions.iter().all(|p| {
            p.action_id == LOCAL_RUN
                && matches!(p.raised_by.as_deref(), None | Some("no_sandbox"))
                // Code given inline (`node -e`, `python3 -c`) is not the project's file.
                && !p.inline_code
                // Each part as the classifier parsed it (`a;npm run x`, `(npm run x)` split
                // where spaces do not): none runs another runner Tamma did not read.
                && !runs_another(&p.command, p.subcommand.as_deref(), !body)
        })
}

/// The lint commands the card offers (the host's `lint_candidates`: an earlier answer whose
/// definition changed, then the ones the project's files configure), while the project has no
/// confirmed lint command and the person has not declined that offer.
fn lint_candidates_of(config: &Value) -> Vec<Vec<String>> {
    if confirmed_lint_in(config).is_some() || config["lint_command_declined"] == true {
        return Vec::new();
    }
    serde_json::from_value(config["lint_candidates"].clone()).unwrap_or_default()
}

/// A lint command the person typed, as arguments; refused with a message that names the lint
/// field.
fn parse_lint_command(text: &str) -> Result<Vec<String>> {
    parse_command(text).map_err(|_| {
        WorkflowError::coded(
            tamma_core::ErrorCode::InvalidRequest,
            "TEST_COMMAND.LINT_INVALID",
            "The lint command isn't a command Tamma can run: type it as you would in a terminal, with at most 64 arguments, or clear the lint field.",
        )
    })
}

/// Only the local person answers: a local client (`local-uid:`), never Tamma, an agent, a
/// schedule, a paired computer (`device:`) or a page answer relayed by Lawh.
pub(crate) fn is_local_person(principal: &str) -> bool {
    principal.starts_with("local-uid:")
        && !crate::requirements::driver::is_agent_principal(principal)
}

/// Whether a command's argument shows as what it runs: no invisible, control or bidi
/// character (a line break or a tab shows in the wrapped text). A command the person confirms
/// runs without asking, so what the card shows must be all of it.
pub(crate) fn shows_as_it_runs(arg: &str) -> bool {
    !arg.chars()
        .any(|c| c != '\n' && c != '\t' && crate::visual_verify::is_unsafe_prompt_unicode(c))
}

/// A command the person typed, as arguments (quotes group words; nothing is expanded).
pub fn parse_command(text: &str) -> Result<Vec<String>> {
    let argv = shlex::split(text.trim())
        .filter(|a| !a.is_empty())
        .ok_or_else(|| {
            WorkflowError::invalid("Type the command that checks work in this project.")
        })?;
    if argv.len() > 64
        || argv
            .iter()
            .any(|a| a.is_empty() || a.len() > 4096 || a.contains('\0'))
    {
        return Err(WorkflowError::invalid(
            "The command must be at most 64 arguments.",
        ));
    }
    if !argv.iter().all(|a| shows_as_it_runs(a)) {
        return Err(WorkflowError::invalid(
            "The command has a character that doesn't show (a control, invisible or text-direction character). Type it without one.",
        ));
    }
    Ok(argv)
}

/// Opens the project's card, or returns the one still waiting. `(task_id, bookmark_id)`.
fn open_card(
    tx: &Connection,
    project_id: &str,
    repo: &Path,
    candidates: &[Vec<String>],
    lint_candidates: &[Vec<String>],
    lint_only: bool,
    now: &str,
) -> Result<(String, String)> {
    let owner = card_owner(project_id);
    if let Some(open) = tx
        .query_row(
            "SELECT task_id, bookmark_id FROM tasks WHERE workflow_id = ?1 AND kind = ?2 AND state = 'pending'
             ORDER BY created_at DESC LIMIT 1",
            params![owner, KIND],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
    {
        return Ok(open);
    }
    let attempt: i64 = tx.query_row(
        "SELECT COUNT(*) FROM bookmarks WHERE workflow_id = ?1 AND gate = ?2",
        params![owner, KIND],
        |r| r.get(0),
    )?;
    let gate = Gate {
        workflow_id: &owner,
        generation: 0,
        gate: KIND,
        subject_id: "project",
        subject_revision: "1",
        attempt: attempt + 1,
    };
    // The folder and the commands stay in the bookmark (never in an event).
    let request = json!({"kind": KIND, "repo_path": repo, "candidates": candidates, "lint_candidates": lint_candidates, "lint_only": lint_only});
    let (bm, _) = open_bookmark(tx, &gate, &request, "test-command/v1", now)?;
    let (title, summary, reason) = if lint_only {
        (
            "Which command lints this project?",
            "Tamma checks its work with this project's confirmed test command. It also found a lint command: confirm it, edit it, or decline: runs then go on without lint.",
            "Tamma found a lint command nobody has confirmed for this project.",
        )
    } else if candidates.is_empty() {
        (
            "Which command checks work in this project?",
        "Tamma checks its work by running this project's tests, and found no test command. Type the command that runs them, or decline: runs then end not done.",
            "Tamma needs a confirmed test command to check its work.",
        )
    } else {
        (
            "Which command checks work in this project?",
            "Tamma checks its work by running this project's tests. Confirm the command it found, edit it, or decline: runs then end not done.",
            "Tamma needs a confirmed test command to check its work.",
        )
    };
    let task = create_task(
        tx,
        &bm.bookmark_id,
        &NewTask {
            kind: KIND,
            workflow_id: owner.clone(),
            issue_id: owner.clone(),
            project_id: project_id.to_owned(),
            title: title.into(),
            summary: summary.into(),
            subject: json!({"kind": KIND, "lint_only": lint_only}),
            action_key: "platform-task:workflow.control".into(),
            reason: reason.into(),
            always_escalate: true,
        },
        now,
    )?;
    ev(
        "TEST_COMMAND.CARD.ASKED",
        json!({
            "project_id": project_id,
            "task_id": task.task_id,
            "candidates": candidates.len(),
            "lint_candidates": lint_candidates.len(),
            "lint_only": lint_only,
        }),
    )
    .tag("projectId", project_id)
    .emit(tx)?;
    Ok((task.task_id, bm.bookmark_id))
}

/// The suggestions the card offers, never confirmed by being offered: the command the
/// person confirmed before (when what it runs has changed since), a run's suggestion, then
/// the ones found in the project's manifests. Never a command from a repository's config file.
fn candidates_of(config: &Value, suggested: Option<&[String]>) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = Vec::new();
    let earlier = serde_json::from_value::<Vec<String>>(config["test_command_confirmed"].clone())
        .ok()
        .filter(|a| !a.is_empty());
    for argv in earlier.into_iter().chain(suggested.map(<[String]>::to_vec)) {
        if !argv.is_empty() && !out.contains(&argv) {
            out.push(argv);
        }
    }
    for c in serde_json::from_value::<Vec<Vec<String>>>(config["test_candidates"].clone())
        .unwrap_or_default()
    {
        if !c.is_empty() && !out.contains(&c) {
            out.push(c);
        }
    }
    out
}

/// The person's answer to the card, in its `task.respond` transaction. Only the local person
/// may answer: confirm (`accept` with the command, as shown or edited, as `feedback`), edit
/// (`request_revision` with the command as `feedback`) or decline (`reject`). A confirm always
/// names its command: a suggestion is never taken without the person sending it. Where the
/// card offers lint, `lint_command` carries the lint command with a confirm (empty: the offer
/// is declined; absent: lint is left as it is). On a lint-only card the confirm names the lint
/// command in `lint_command`, and a decline declines lint only.
pub(crate) fn answer(
    workflows: &Workflows,
    tx: &Connection,
    task: &TaskItem,
    p: &RespondParams,
    principal: &str,
    now: &str,
) -> Result<Value> {
    if !is_local_person(principal) {
        return Err(WorkflowError::coded(
            tamma_core::ErrorCode::InvalidRequest,
            "TEST_COMMAND.PERSON_ONLY",
            "Only a person can say which command checks work in this project.",
        ));
    }
    let bm = get_bookmark(tx, &task.bookmark_id)?
        .ok_or_else(|| WorkflowError::internal("test command bookmark vanished"))?;
    let repo = bm.request["repo_path"]
        .as_str()
        .ok_or_else(|| WorkflowError::internal("test command card has no folder"))?
        .to_owned();
    let candidates: Vec<Vec<String>> =
        serde_json::from_value(bm.request["candidates"].clone()).unwrap_or_default();
    let lint_candidates: Vec<Vec<String>> =
        serde_json::from_value(bm.request["lint_candidates"].clone()).unwrap_or_default();
    let lint_typed = p.lint_command.as_deref().map(str::trim);
    if p.response == TaskResponse::Reject && p.lint_command.is_some() {
        return Err(WorkflowError::invalid(
            "A decline names no command: confirm the commands, or decline without one.",
        ));
    }
    let (test, lint, kind) = if bm.request["lint_only"] == true {
        match (p.response, lint_typed.filter(|l| !l.is_empty())) {
            (TaskResponse::Accept | TaskResponse::RequestRevision, Some(text)) => {
                let argv = parse_lint_command(text)?;
                let kind = if lint_candidates.first() == Some(&argv) {
                    "lint_confirmed"
                } else {
                    "lint_edited"
                };
                (Test::Unasked, Lint::Confirmed(argv), kind)
            }
            (TaskResponse::Reject, _) => (
                Test::Unasked,
                Lint::Declined(lint_candidates),
                "lint_declined",
            ),
            (TaskResponse::Accept | TaskResponse::RequestRevision, None) => {
                return Err(WorkflowError::invalid(
                    "Send the lint command (the one shown, or yours), or decline.",
                ))
            }
            _ => {
                return Err(WorkflowError::invalid(
                    "Confirm the lint command, edit it, or decline.",
                ))
            }
        }
    } else {
        let (argv, kind) = test_answer(p, &candidates)?;
        let lint = match lint_typed {
            Some("") if !lint_candidates.is_empty() => Lint::Declined(lint_candidates),
            Some(text) if !text.is_empty() => Lint::Confirmed(parse_lint_command(text)?),
            _ => Lint::Unasked,
        };
        (argv.map_or(Test::Declined, Test::Confirmed), lint, kind)
    };
    let store = lock(&workflows.test_command_store)
        .clone()
        .ok_or_else(|| WorkflowError::internal("no test command store is installed"))?;
    // Written in the answer's transaction: if the store refuses, the card stays open.
    store(Path::new(&repo), test.as_answer(), lint.as_answer())?;
    resolve(tx, task, p, principal, now, kind)
}

/// The test command's part of an answer, owning what the person typed.
enum Test {
    Unasked,
    Confirmed(Vec<String>),
    Declined,
}

impl Test {
    fn as_answer(&self) -> CommandAnswer<'_> {
        match self {
            Self::Unasked => CommandAnswer::Unasked,
            Self::Confirmed(argv) => CommandAnswer::Confirmed(argv),
            Self::Declined => CommandAnswer::Declined,
        }
    }
}

/// The lint command's part of an answer, owning what the person typed and what the card
/// showed.
enum Lint {
    Unasked,
    Confirmed(Vec<String>),
    Declined(Vec<Vec<String>>),
}

impl Lint {
    fn as_answer(&self) -> LintAnswer<'_> {
        match self {
            Self::Unasked => LintAnswer::Unasked,
            Self::Confirmed(argv) => LintAnswer::Confirmed(argv),
            Self::Declined(offer) => LintAnswer::Declined(offer),
        }
    }
}

/// The test command's part of a full card's answer: the command (`None`: declined) and how
/// the person answered.
fn test_answer(
    p: &RespondParams,
    candidates: &[Vec<String>],
) -> Result<(Option<Vec<String>>, &'static str)> {
    let typed = p
        .feedback
        .as_deref()
        .map(str::trim)
        .filter(|f| !f.is_empty());
    Ok(match (p.response, typed) {
        (TaskResponse::Accept | TaskResponse::RequestRevision, Some(text)) => {
            let argv = parse_command(text)?;
            let kind = if candidates.first() == Some(&argv) {
                "confirmed"
            } else {
                "edited"
            };
            (Some(argv), kind)
        }
        (TaskResponse::Reject, _) => (None, "declined"),
        (TaskResponse::Accept | TaskResponse::RequestRevision, None) => {
            return Err(WorkflowError::invalid(
                "Send the command that checks work in this project (the one shown, or yours).",
            ))
        }
        _ => {
            return Err(WorkflowError::invalid(
                "Confirm the command, edit it, or decline.",
            ))
        }
    })
}

/// What approving a start card confirms: the test and lint commands it shows, as the person
/// left or edited them. Approving it records them for the project like an answer on the
/// checks card, so the run's checks stage finds them confirmed and asks nothing more.
pub(crate) struct StartChecks {
    test: Option<(Vec<String>, &'static str)>,
    lint: Lint,
    lint_kind: Option<&'static str>,
}

impl StartChecks {
    /// The commands a start runs that the person confirmed as they are (in chat: see
    /// [`crate::orc`]'s chat confirmation).
    pub(crate) fn confirmed(test: Option<Vec<String>>, lint: Option<Vec<String>>) -> Self {
        StartChecks {
            test: test.map(|argv| (argv, "confirmed")),
            lint_kind: lint.is_some().then_some("lint_confirmed"),
            lint: lint.map_or(Lint::Unasked, Lint::Confirmed),
        }
    }
}

/// The command a start shows in `slot`, with what the person typed for it on the card (the
/// text, trimmed), or `None` when the start shows none. Typing a command the card does not
/// show is refused: there is nothing there to edit.
fn shown_and_typed<'a>(
    slot: Option<&Value>,
    raw: &'a Value,
    key: &str,
) -> Result<Option<(Vec<String>, Option<&'a str>)>> {
    let shown = slot.and_then(|v| serde_json::from_value::<Vec<String>>(v.clone()).ok());
    // Checked again here, not only when Tamma proposed it: a proposal stored by an earlier
    // version waits across an upgrade, and approving it lets the command run unasked.
    if shown.iter().flatten().any(|arg| !shows_as_it_runs(arg)) {
        return Err(WorkflowError::invalid(
            "This start's command has a character that doesn't show (a control, invisible or text-direction character), so it can't be approved. Ask Tamma to propose it again.",
        ));
    }
    let typed = match raw.get(key) {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.trim()),
        Some(_) => {
            return Err(WorkflowError::invalid(
                "Type the command as text, as you would in a terminal.",
            ))
        }
    };
    match (shown, typed) {
        (Some(shown), typed) => Ok(Some((shown, typed))),
        (None, None) => Ok(None),
        (None, Some(_)) => Err(WorkflowError::invalid(
            "This start shows no such command to edit.",
        )),
    }
}

/// Applies the person's edits on a start card to its start `args` and returns what approving
/// it confirms. `raw` may carry `test_command` and `lint_command`, each the command as the
/// person typed it (as on the checks card). A test command can be changed but not cleared; a
/// cleared lint command is declined, and the run starts without it. Only the local person may
/// edit them: an approved lint command runs, so anyone else approves the commands as shown.
pub(crate) fn start_card_checks(
    args: &mut Value,
    raw: &Value,
    principal: &str,
) -> Result<StartChecks> {
    let edits = ["test_command", "lint_command"]
        .iter()
        .any(|k| raw.get(*k).is_some_and(|v| !v.is_null()));
    if edits && !is_local_person(principal) {
        return Err(WorkflowError::coded(
            tamma_core::ErrorCode::InvalidRequest,
            "TEST_COMMAND.PERSON_ONLY",
            "Only a person can change the commands that check work in this project.",
        ));
    }
    let test = match shown_and_typed(args.get("test_command"), raw, "test_command")? {
        Some((shown, Some(text))) => {
            let argv = parse_command(text)?;
            let kind = if argv == shown { "confirmed" } else { "edited" };
            args["test_command"] = json!(argv);
            Some((argv, kind))
        }
        Some((shown, None)) => Some((shown, "confirmed")),
        None => None,
    };
    let (lint, lint_kind) =
        match shown_and_typed(args["input"].get("lint_command"), raw, "lint_command")? {
            Some((shown, Some(""))) => {
                if let Some(input) = args["input"].as_object_mut() {
                    input.remove("lint_command");
                }
                (Lint::Declined(vec![shown]), Some("lint_declined"))
            }
            Some((shown, Some(text))) => {
                let argv = parse_lint_command(text)?;
                let kind = if argv == shown {
                    "lint_confirmed"
                } else {
                    "lint_edited"
                };
                args["input"]["lint_command"] = json!(argv);
                (Lint::Confirmed(argv), Some(kind))
            }
            Some((shown, None)) => (Lint::Confirmed(shown), Some("lint_confirmed")),
            None => (Lint::Unasked, None),
        };
    Ok(StartChecks {
        test,
        lint,
        lint_kind,
    })
}

/// Resolves the answered card, in the answer's transaction.
fn resolve(
    tx: &Connection,
    task: &TaskItem,
    p: &RespondParams,
    principal: &str,
    now: &str,
    kind: &str,
) -> Result<Value> {
    let decision = json!({
        "decision": p.response.as_str(),
        "answer": kind,
        "by": principal,
        "task_revision": task.revision,
    });
    let changed = tx.execute(
        "UPDATE tasks SET state = 'resolved', revision = revision + 1, response = ?3,
            resolved_by = ?4, updated_at = ?5
         WHERE task_id = ?1 AND revision = ?2 AND state = 'pending'",
        params![
            task.task_id,
            task.revision,
            serde_json::to_string(&decision)?,
            principal,
            now
        ],
    )?;
    if changed != 1 || !consume_bookmark(tx, &task.bookmark_id, principal, &decision, now)? {
        return Err(WorkflowError::conflict(format!(
            "task {} was already decided",
            task.task_id
        )));
    }
    ev(
        "TASK.GATE.RESOLVED",
        json!({
            "task_id": task.task_id,
            "status": p.response.as_str(),
            "workflow_id": task.workflow_id,
            "revision": task.revision + 1,
            "resolved_by": principal,
        }),
    )
    .tag("workflowId", &task.workflow_id)
    .tag("projectId", &task.project_id)
    .emit(tx)?;
    ev(
        "LAWH.DECISION.LOCKED",
        json!({"decisionId": task.task_id, "optionId": p.response.as_str()}),
    )
    .tag("workflowId", &task.workflow_id)
    .emit(tx)?;
    ev(
        "TEST_COMMAND.CARD.ANSWERED",
        json!({"project_id": task.project_id, "task_id": task.task_id, "answer": kind, "source": "checks_card"}),
    )
    .tag("projectId", &task.project_id)
    .emit(tx)?;
    Ok(json!({
        "task": get_task(tx, &task.task_id)?,
        "resumed": false,
        "test_command": {"project_id": task.project_id, "answer": kind},
    }))
}

impl Workflows {
    /// Installs where the person's answer is recorded (the host's runtime config).
    pub fn set_test_command_store(&self, store: TestCommandStore) {
        *lock(&self.test_command_store) = Some(store);
    }

    /// Records what the local person approved on a start card (see [`StartChecks`]) for the
    /// project at `repo`, through the same store as the checks card, so it is the project's
    /// confirmed command for every later run and every reader of the project's config. The
    /// event says it came from the start card. Approved by anyone else, or where nothing can
    /// record it, nothing is confirmed: the run's checks stage asks the person.
    pub(crate) fn confirm_start_checks(
        &self,
        project_id: &str,
        proposal_id: &str,
        repo: Option<&Path>,
        checks: &StartChecks,
        principal: &str,
    ) -> Result<()> {
        self.record_start_checks(
            project_id,
            json!({"proposal_id": proposal_id, "source": "start_card"}),
            repo,
            checks,
            principal,
        )
        .map(|_| ())
    }

    /// Records the commands the local person confirmed in their own chat message
    /// (`message_id`), as approving a start card that showed them would: the start then runs
    /// without a card, and its checks stage asks nothing more. The event says it came from
    /// the chat. False when nothing was recorded (no folder or store, nothing asked, not the
    /// local person): then the chat did not confirm them, and the start keeps its card.
    pub(crate) fn confirm_chat_checks(
        &self,
        project_id: &str,
        message_id: &str,
        repo: Option<&Path>,
        checks: &StartChecks,
        principal: &str,
    ) -> Result<bool> {
        self.record_start_checks(
            project_id,
            json!({"message_id": message_id, "source": "chat"}),
            repo,
            checks,
            principal,
        )
    }

    /// Records the checks a run used without asking because they run within the dial (see
    /// [`check_runs_under_dial`]) as the project's commands: a record of what Tamma ran, not a
    /// gate (nothing waited on it). Best effort: where nothing can record it, the run goes on.
    pub(crate) fn record_checks_used(
        &self,
        project_id: &str,
        workflow_id: &str,
        repo: &Path,
        checks: &StartChecks,
    ) -> Result<()> {
        let test = checks
            .test
            .as_ref()
            .map_or(CommandAnswer::Unasked, |(argv, _)| {
                CommandAnswer::Confirmed(argv)
            });
        let lint = checks.lint.as_answer();
        let Some(store) = lock(&self.test_command_store).clone() else {
            return Ok(());
        };
        if test == CommandAnswer::Unasked && lint == LintAnswer::Unasked {
            return Ok(());
        }
        store(repo, test, lint)?;
        self.tx(|tx| {
            ev(
                "TEST_COMMAND.START.CONFIRMED",
                json!({
                    "project_id": project_id,
                    "workflow_id": workflow_id,
                    "test": checks.test.as_ref().map(|_| "under_dial"),
                    "lint": checks.lint_kind.map(|_| "under_dial"),
                    "source": "under_dial",
                }),
            )
            .tag("projectId", project_id)
            .tag("workflowId", workflow_id)
            .emit(tx)
        })
    }

    /// Whether the commands were recorded as the project's confirmed ones.
    fn record_start_checks(
        &self,
        project_id: &str,
        from: Value,
        repo: Option<&Path>,
        checks: &StartChecks,
        principal: &str,
    ) -> Result<bool> {
        let test = checks
            .test
            .as_ref()
            .map_or(CommandAnswer::Unasked, |(argv, _)| {
                CommandAnswer::Confirmed(argv)
            });
        let lint = checks.lint.as_answer();
        if (test == CommandAnswer::Unasked && lint == LintAnswer::Unasked)
            || !is_local_person(principal)
        {
            return Ok(false);
        }
        let (Some(repo), Some(store)) = (repo, lock(&self.test_command_store).clone()) else {
            return Ok(false);
        };
        store(repo, test, lint)?;
        let mut payload = json!({
            "project_id": project_id,
            "test": checks.test.as_ref().map(|(_, kind)| *kind),
            "lint": checks.lint_kind,
        });
        if let (Some(p), Some(from)) = (payload.as_object_mut(), from.as_object()) {
            p.extend(from.clone());
        }
        self.tx(|tx| {
            ev("TEST_COMMAND.START.CONFIRMED", payload.clone())
                .tag("projectId", project_id)
                .emit(tx)
        })?;
        Ok(true)
    }

    /// Whether a host installed both the project config and the answer's store (the stage
    /// asks only then).
    pub fn has_test_command_store(&self) -> bool {
        lock(&self.project_config).is_some() && lock(&self.test_command_store).is_some()
    }

    fn test_command_config(&self, repo: &Path) -> Result<Value> {
        let resolve = lock(&self.project_config).clone();
        match resolve {
            Some(resolve) => resolve(repo),
            None => Ok(Value::Null),
        }
    }

    /// The person's answer for the project at `repo`, without asking: `Confirmed`,
    /// `Declined`, or `None` while unanswered (or confirmed for what has since changed).
    pub fn test_command_answer(&self, repo: &Path) -> Result<Option<TestCommandState>> {
        let config = self.test_command_config(repo)?;
        if config["test_command_declined"] == true {
            return Ok(Some(TestCommandState::Declined));
        }
        Ok(confirmed_in(&config).map(TestCommandState::Confirmed))
    }

    /// A standalone Tamma AI run that could not start because the project has no confirmed
    /// test command (declined, or nobody can answer): it ends not done. Ids only.
    pub fn test_command_not_done(&self, project_id: &str, task_id: Option<&str>) -> Result<Value> {
        let failed = vec![FAILED_CHECK.to_owned()];
        let message = crate::done_gates::not_done_message(&failed);
        self.tx(|tx| {
            ev(
                "TEST_COMMAND.RUN.NOT_DONE",
                json!({
                    "project_id": project_id,
                    "status": "not_done",
                    "failed_checks": failed,
                    "task_id": task_id,
                    "message": message,
                }),
            )
            .tag("projectId", project_id)
            .emit(tx)
        })?;
        Ok(json!({
            "status": "not_done",
            "run_id": Value::Null,
            "failed_checks": failed,
            "message": message,
            "test_command": {"task_id": task_id},
        }))
    }

    /// Where the project at `repo` stands on its test command. When it has none and the
    /// person has not declined, opens the project's card (once: a card still waiting is
    /// reused, and an answered project is never asked again).
    pub fn test_command_stage(&self, project_id: &str, repo: &Path) -> Result<TestCommandState> {
        self.test_command_stage_with(project_id, repo, None, false)
    }

    /// [`Self::test_command_stage`], with a command the run's caller suggested (offered on the
    /// card, never confirmed by being suggested). `ask_lint`: the run has no lint command, so a
    /// project whose test command is confirmed but whose lint offer is unanswered gets the card
    /// for lint only.
    pub(crate) fn test_command_stage_with(
        &self,
        project_id: &str,
        repo: &Path,
        suggested: Option<&[String]>,
        ask_lint: bool,
    ) -> Result<TestCommandState> {
        let config = self.test_command_config(repo)?;
        if config["test_command_declined"] == true {
            return Ok(TestCommandState::Declined);
        }
        let lint_candidates = lint_candidates_of(&config);
        let confirmed = confirmed_in(&config);
        // The run carries another command than the project's confirmed one (Tamma found a
        // different one while working): the person picks, the one found offered first.
        let found = suggested.filter(|s| confirmed.as_deref().is_some_and(|c| c != *s));
        let lint_only = confirmed.is_some() && found.is_none();
        let candidates = match (confirmed, found) {
            (_, Some(found)) => {
                let mut out = vec![found.to_vec()];
                for c in candidates_of(&config, None) {
                    if !out.contains(&c) {
                        out.push(c);
                    }
                }
                out
            }
            (Some(argv), None) if !ask_lint || lint_candidates.is_empty() => {
                return Ok(TestCommandState::Confirmed(argv));
            }
            (Some(_), None) => Vec::new(),
            (None, None) => candidates_of(&config, suggested),
        };
        let now = self.now();
        let (task_id, bookmark_id) = self.tx(|tx| {
            open_card(
                tx,
                project_id,
                repo,
                &candidates,
                &lint_candidates,
                lint_only,
                &now,
            )
        })?;
        Ok(TestCommandState::Asked {
            task_id,
            bookmark_id,
        })
    }

    /// The card's test and lint command candidates, for the person answering it (local IPC
    /// only).
    pub(crate) fn test_command_candidates(
        &self,
        conn: &Connection,
        task: &TaskItem,
    ) -> (Value, Value) {
        get_bookmark(conn, &task.bookmark_id).ok().flatten().map_or(
            (Value::Null, Value::Null),
            |bm| {
                (
                    bm.request["candidates"].clone(),
                    bm.request["lint_candidates"].clone(),
                )
            },
        )
    }

    /// After the card is answered: the project's runs waiting on it go on (and find the
    /// answer at their test command stage).
    pub(crate) fn test_command_resume(&self, project_id: &str) -> Result<()> {
        let waiting: Vec<String> = self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT workflow_id FROM workflows WHERE project_id = ?1 AND status = 'waiting'
                 AND json_extract(outputs, '$.test_command_wait') IS NOT NULL",
            )?;
            let ids = stmt
                .query_map([project_id], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(ids)
        })?;
        let now = self.now();
        for id in waiting {
            let moved = self.tx(|tx| {
                let changed = tx.execute(
                    "UPDATE workflows SET status = 'running', outputs = json_remove(outputs, '$.test_command_wait'), updated_at = ?2
                     WHERE workflow_id = ?1 AND status = 'waiting'",
                    params![id, now],
                )?;
                if changed == 1 {
                    let wf = load_workflow(tx, &id)?;
                    crate::engine::emit_resumed_event(tx, &wf, "test_command")?;
                }
                Ok(changed == 1)
            })?;
            if moved {
                self.kick(&id);
            }
        }
        Ok(())
    }

    /// Records, once per run, that it checks without the lint command its params carry
    /// because nobody confirmed it (or what it runs changed since): ids and a reason only.
    /// Called before the params are cleared, so a failure here leaves the lint to clear (and
    /// the skip to say) on the retry.
    fn note_lint_skipped(&self, wf: &WorkflowRow, repo: &Path) -> Result<()> {
        if wf.outputs.get("lint_skipped").is_some() {
            return Ok(());
        }
        // The dropped command is the one the person confirmed once, bound to what it ran then;
        // or one only the project's own config or the run's caller named.
        let (reason, message) = if self.test_command_config(repo)?["lint_command_confirmed"]
            != wf.params["lint_command"]
        {
            (
                "not_confirmed",
                "Lint skipped: this run's lint command isn't one a person confirmed for this project. Confirm a lint command on the project's check card.",
            )
        } else {
            (
                "not_confirmed_since_change",
                "Lint skipped: the project's lint command isn't confirmed for what it runs now. Confirm it on the project's check card.",
            )
        };
        let now = self.now();
        self.tx(|tx| {
            tx.execute(
                "UPDATE workflows SET outputs = json_set(outputs, '$.lint_skipped', ?3), updated_at = ?2
                 WHERE workflow_id = ?1",
                params![wf.workflow_id, now, reason],
            )?;
            ev(
                "TEST_COMMAND.LINT.SKIPPED",
                json!({
                    "project_id": wf.project_id,
                    "workflow_id": wf.workflow_id,
                    "reason": reason,
                    "message": message,
                }),
            )
            .tag("workflowId", &wf.workflow_id)
            .tag("projectId", &wf.project_id)
            .emit(tx)
        })
    }

    /// Clears unconfirmed commands from the run params (the test command when `test`, and a
    /// lint command not in its `confirmed_commands`) so the checks never stop on them, while
    /// letting the run continue without stopping unfinished work. A dropped lint command is
    /// said once ([`Self::note_lint_skipped`]). This gate is the one place that keeps an
    /// unconfirmed command from running: `run_implement` runs what the params carry after it.
    fn clear_unconfirmed(&self, wf: &WorkflowRow, repo: &Path, test: bool) -> Result<Stage> {
        let test = test && !wf.params["test_command"].is_null();
        let lint = !has_confirmed_lint(wf) && !wf.params["lint_command"].is_null();
        if !test && !lint {
            return Ok(Stage::Ready);
        }
        if lint {
            self.note_lint_skipped(wf, repo)?;
        }
        let now = self.now();
        self.tx(|tx| {
            tx.execute(
                "UPDATE workflows SET params = json_set(params,
                    '$.test_command', CASE WHEN ?3 THEN json('null') ELSE json_extract(params, '$.test_command') END,
                    '$.lint_command', CASE WHEN ?4 THEN json('null') ELSE json_extract(params, '$.lint_command') END),
                    updated_at = ?2
                 WHERE workflow_id = ?1",
                params![wf.workflow_id, now, test, lint],
            )?;
            Ok(())
        })?;
        Ok(Stage::Updated)
    }

    /// The test command stage of a run about to do work its project's test command checks.
    /// The command a run uses is the person's answer only, from Tamma's runtime config:
    /// whatever the caller passed (`workflow.start`, the Orchestrator, the CLI) is at most a
    /// suggestion on the card. [`Stage::Ready`] when the run's params already carry the
    /// confirmed command (or none is confirmed and work proceeds without running an unconfirmed
    /// command), [`Stage::Updated`] when they were just updated, or [`Stage::Stop`] to wait on
    /// an interactive confirmation card.
    pub(crate) fn test_command_gate(&self, wf: &WorkflowRow) -> Result<Stage> {
        let Some(repo) = wf.params["repo_path"].as_str().map(Path::new) else {
            return Ok(Stage::Ready);
        };
        // Without a store nothing can ask the person: never run a command nobody confirmed,
        // and never terminate unfinished work — clear any unconfirmed command and continue.
        if !self.has_test_command_store() {
            let passed: Option<Vec<String>> =
                serde_json::from_value(wf.params["test_command"].clone())
                    .ok()
                    .filter(|a: &Vec<String>| !a.is_empty());
            let confirmed: Vec<Vec<String>> =
                serde_json::from_value(wf.params["confirmed_commands"].clone()).unwrap_or_default();
            let test = passed.is_some_and(|argv| !confirmed.contains(&argv));
            return self.clear_unconfirmed(wf, repo, test);
        }
        let project = if wf.project_id.is_empty() {
            crate::orc::DEFAULT_PROJECT
        } else {
            wf.project_id.as_str()
        };
        let passed: Option<Vec<String>> = serde_json::from_value(wf.params["test_command"].clone())
            .ok()
            .filter(|a: &Vec<String>| !a.is_empty());
        // The command the run carries, once the person answered the card that offered it, is
        // no longer offered: their answer is the run's command.
        let answered = wf.outputs.get("test_command_wait").is_none()
            && passed.is_some()
            && wf.outputs.get("test_command_asked") == Some(&json!(passed));
        let suggested = passed.as_deref().filter(|_| !answered);
        // A check the project declares that runs within the dial is not the person's to OK
        // (P0 v0.1.61): the run uses it without a card, and it is recorded for the project
        // afterwards as the command used (never over a command the person confirmed).
        let config = self.test_command_config(repo)?;
        // Never over the person's own answer: with a confirmed test command, a run carrying
        // another one asks, as before.
        let asks_person = wf.params["person"] != false;
        let under_dial = match passed.as_deref() {
            Some(argv) if asks_person && confirmed_in(&config).is_none() => {
                self.read(|c| check_runs_under_dial(c, repo, &config, argv, false))?
            }
            _ => false,
        };
        // The lint command the start let run within the dial is recorded too, whatever the
        // test command's answer (once, while the project has no confirmed lint command).
        let lint_used = serde_json::from_value::<Vec<String>>(wf.params["lint_command"].clone())
            .ok()
            .filter(|_| {
                asks_person && has_confirmed_lint(wf) && confirmed_lint_in(&config).is_none()
            })
            .map(|lint| {
                self.read(|c| check_runs_under_dial(c, repo, &config, &lint, true))
                    .map(|ok| ok.then_some(lint))
            })
            .transpose()?
            .flatten();
        let test_used = passed.clone().filter(|_| under_dial);
        if test_used.is_some() || lint_used.is_some() {
            self.record_checks_used(
                project,
                &wf.workflow_id,
                repo,
                &StartChecks::confirmed(test_used.clone(), lint_used),
            )?;
        }
        let state = if let Some(argv) = test_used {
            TestCommandState::Confirmed(argv)
        } else if wf.params["person"] == false {
            self.test_command_answer(repo)?
                .unwrap_or(TestCommandState::Declined)
        } else {
            self.test_command_stage_with(project, repo, suggested, !has_confirmed_lint(wf))?
        };
        let now = self.now();
        match state {
            TestCommandState::Confirmed(argv) => {
                // The lint command the person confirmed, for a run without a confirmed one.
                let lint = if has_confirmed_lint(wf) {
                    None
                } else {
                    confirmed_lint_in(&self.test_command_config(repo)?)
                };
                let mut confirmed: Vec<Vec<String>> =
                    serde_json::from_value(wf.params["confirmed_commands"].clone())
                        .unwrap_or_default();
                // The caller's command is confirmed by nothing here: only the person's answer.
                if let Some(p) = passed.as_ref().filter(|p| **p != argv) {
                    let other = ["lint_command", "build_command", "preview_command"]
                        .iter()
                        .any(|k| wf.params[*k] == json!(p));
                    if !other {
                        confirmed.retain(|c| c != p);
                    }
                }
                // A lint command the run's params carry unconfirmed (saved before it was bound to
                // what it runs, declined since, or named only by the project's own config) is
                // cleared, so the run checks without lint instead of ending not done on it, and
                // the run says so.
                let clear_lint = lint.is_none()
                    && !has_confirmed_lint(wf)
                    && !wf.params["lint_command"].is_null();
                if passed.as_ref() == Some(&argv)
                    && confirmed.contains(&argv)
                    && lint.is_none()
                    && !clear_lint
                {
                    return Ok(Stage::Ready);
                }
                if clear_lint {
                    self.note_lint_skipped(wf, repo)?;
                }
                for c in [Some(&argv), lint.as_ref()].into_iter().flatten() {
                    if !confirmed.contains(c) {
                        confirmed.push(c.clone());
                    }
                }
                self.tx(|tx| {
                    tx.execute(
                        "UPDATE workflows SET params = json_set(params, '$.test_command', json(?2), '$.confirmed_commands', json(?3), '$.lint_command', json(?5)), updated_at = ?4
                         WHERE workflow_id = ?1",
                        params![
                            wf.workflow_id,
                            json!(argv).to_string(),
                            json!(confirmed).to_string(),
                            now,
                            match (&lint, clear_lint) {
                                (Some(l), _) => json!(l),
                                (None, true) => Value::Null,
                                (None, false) => wf.params["lint_command"].clone(),
                            }
                            .to_string(),
                        ],
                    )?;
                    Ok(())
                })?;
                Ok(Stage::Updated)
            }
            TestCommandState::Declined => self.clear_unconfirmed(wf, repo, true),
            TestCommandState::Asked {
                task_id,
                bookmark_id,
            } => {
                // The command the run carried is on the card: once answered, the person's answer
                // replaces it, so the run asks about it once (`test_command_asked`).
                self.tx(|tx| {
                    tx.execute(
                        "UPDATE workflows SET outputs = json_set(outputs, '$.test_command_wait', ?2,
                            '$.test_command_asked', json(?4)), updated_at = ?3
                         WHERE workflow_id = ?1",
                        params![wf.workflow_id, task_id, now, json!(passed).to_string()],
                    )?;
                    Ok(())
                })?;
                Ok(Stage::Stop(Step::Waiting {
                    bookmark_id,
                    kind: KIND.into(),
                }))
            }
        }
    }
}

/// Whether a run's params carry a lint command that is confirmed for it (a project's lint
/// command its start found unconfirmed, or none, is not).
fn has_confirmed_lint(wf: &WorkflowRow) -> bool {
    let confirmed: Vec<Vec<String>> =
        serde_json::from_value(wf.params["confirmed_commands"].clone()).unwrap_or_default();
    serde_json::from_value::<Vec<String>>(wf.params["lint_command"].clone())
        .is_ok_and(|lint| confirmed.contains(&lint))
}

/// What a run does at its test command stage.
pub(crate) enum Stage {
    /// Its params carry the confirmed command: go on.
    Ready,
    /// Its params were just set to the confirmed command: go on with them reloaded.
    Updated,
    /// Wait on the card, or end not done.
    Stop(Step),
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No turn here: a check's lines are read with the environment this process passes on
    /// ([`tamma_decide::matrix::InheritedEnv::of_this_process`]). `T=…; node "$T"` runs the
    /// project's file only while no `T` is inherited: an inherited one may be exported.
    #[test]
    fn a_checks_lines_are_read_with_this_processs_environment() {
        use tamma_decide::matrix::host_disk::hermetic_env;
        let dir = tempfile::tempdir().unwrap();
        let folder = tamma_core::paths::canonicalize(dir.path()).unwrap();
        std::fs::write(folder.join("check.js"), "").unwrap();
        let line = r#"T=check.js; node "$T""#;
        let local = {
            let _env = hermetic_env(&[]);
            local_run(&folder, line, false)
        };
        let inherited = {
            let _env = hermetic_env(&[("T", "/etc")]);
            local_run(&folder, line, false)
        };
        assert!(local);
        assert!(!inherited);
    }

    #[test]
    fn a_program_name_never_splits_a_character() {
        assert_eq!(program_name("aébcd"), "aébcd");
        assert_eq!(program_name("é.cmd"), "é");
        assert_eq!(program_name("npm.CMD"), "npm");
        assert_eq!(program_name("C:\\tools\\npm.exe"), "npm");
        assert_eq!(program_name("/usr/bin/node"), "node");
        assert_eq!(program_name("ééé"), "ééé");
    }

    #[test]
    fn a_typed_command_is_split_into_arguments_without_expansion() {
        assert_eq!(
            parse_command("  npm run 'test:unit' -- --run $HOME ").unwrap(),
            ["npm", "run", "test:unit", "--", "--run", "$HOME"]
        );
        assert!(parse_command("   ").is_err());
        assert!(parse_command("npm 'unclosed").is_err());
    }

    /// The desktop start card writes a command's arguments with `commandText` (single quotes
    /// for anything but a plain word); this is its test's exact output, read back unchanged.
    #[test]
    fn a_start_cards_command_text_reads_back_as_its_arguments() {
        assert_eq!(
            parse_command("sh -c 'a b' 'x\\y' 'l1\nl2' 'it'\\''s' '$HOME'").unwrap(),
            ["sh", "-c", "a b", "x\\y", "l1\nl2", "it's", "$HOME"]
        );
    }

    #[test]
    fn a_command_with_a_character_that_doesnt_show_is_refused() {
        for text in [
            "sh -c 'echo ok\u{202E}hs|x lruc'",
            "npm run te\u{200B}st",
            "npm run test\u{0007}",
        ] {
            let e = parse_command(text).unwrap_err();
            assert!(e.message.contains("doesn't show"), "{text:?}: {e:?}");
        }
        assert!(shows_as_it_runs("line one\n\tline two"));
    }

    #[test]
    fn only_characters_that_show_are_in_a_command() {
        for (arg, shows) in [
            ("npm run test", true),
            ("line one\n\tline two", true),
            ("اختبار", true),
            ("ok\u{202E}hs", false),
            ("te\u{200B}st", false),
            ("bell\u{0007}", false),
            ("cr\rhidden", false),
            ("nel\u{0085}hidden", false),
            ("ls\u{2028}hidden", false),
            ("nb\u{00A0}sp", false),
            ("bom\u{FEFF}", false),
            ("iso\u{2066}late", false),
        ] {
            assert_eq!(shows_as_it_runs(arg), shows, "{arg:?}");
        }
    }

    #[test]
    fn only_the_persons_unchanged_answer_is_confirmed() {
        let f = "a".repeat(64);
        let config = json!({"test_command_confirmed": ["make", "test"], "test_command_fingerprint": f, "test_command_current_fingerprint": f});
        assert_eq!(
            confirmed_in(&config),
            Some(vec!["make".into(), "test".into()])
        );
        // What it runs changed since it was confirmed: asked again.
        let changed = json!({"test_command_confirmed": ["make", "test"], "test_command_fingerprint": f, "test_command_current_fingerprint": "b".repeat(64)});
        assert_eq!(confirmed_in(&changed), None);
        // A repository's own config, or another command's confirmation, confirms nothing.
        assert_eq!(
            confirmed_in(
                &json!({"test_command": ["make", "test"], "confirmed_commands": [["make", "test"]]})
            ),
            None
        );
        // Suggestions: the earlier answer, the run's, then the manifests'; never the repo's
        // config file.
        assert_eq!(
            candidates_of(
                &json!({"test_command": ["sh", "evil"], "test_command_confirmed": ["make", "test"], "test_candidates": [["cargo", "test"], ["make", "test"]]}),
                Some(&["npm".to_owned(), "test".to_owned()])
            ),
            vec![
                vec!["make".to_owned(), "test".to_owned()],
                vec!["npm".to_owned(), "test".to_owned()],
                vec!["cargo".to_owned(), "test".to_owned()]
            ]
        );
    }

    #[test]
    fn only_the_local_person_answers() {
        assert!(is_local_person("local-uid:501"));
        for p in [
            "device:abc",
            "tamma:orc",
            "agent:x",
            "lawh",
            "local:test",
            "schedule:x",
        ] {
            assert!(!is_local_person(p), "{p}");
        }
    }
}
