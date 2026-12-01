//! Plain-English labels for the built-in action levels, as people see them in Settings →
//! Automation → Autonomy, the status-bar dial and the welcome screen. The catalog's own
//! descriptions are internal; these are the words shown.

use crate::documents::DocumentTypeKey;
use crate::governance::{MCP_TOOL_INVOKE_KEY, PEER_MESSAGE_ACTION_KEY};

/// The label for one catalog action, or `None` for a key that has none (a test pins that
/// every shipped key has one).
pub fn plain_label(key: &str) -> Option<&'static str> {
    if let Some(wire) = key.strip_prefix("document-type:") {
        return DocumentTypeKey::parse(wire).ok().map(document_label);
    }
    Some(match key {
        "agent-action:thread.agent_message.cross_project" => "Message a thread in another project",
        "agent-action:triage-issue" => "Sort and route an issue",
        "agent-action:research-context" => "Research the background",
        "agent-action:assess-ambiguity" => "Check how clear a request is",
        "agent-action:plan-work" => "Plan the work",
        "agent-action:implement-task" => "Write code and tests in a separate working copy",
        "agent-action:diagnose-failure" => "Work out why something failed",
        "agent-action:review-diff" => "Review a change",
        "agent-action:write-release-notes" => "Write release notes and other text",
        "agent-action:visual-verify" => "Check the app's screens in a hidden browser",
        "agent-action:visual-verify-accept-blocking" => "Carry on past a screen problem",
        "tool:browser.open" => "Open a page in a hidden browser",
        "tool:browser.click" => "Click on a page in a hidden browser",
        "tool:browser.type" => "Type on a page in a hidden browser",
        "tool:browser.screenshot" => "Take a picture of a page in a hidden browser",
        PEER_MESSAGE_ACTION_KEY => "Message another project's Tamma",
        "agent-action:design-ux" => "Prepare a design brief from the project's styles",
        "tool:visual_verify.preview_command" => "Start a preview of the app for screen checks",
        "platform-task:roles.ranking.update" => "Change which accounts do each kind of work",
        "platform-task:roles.switching.update" => "Change how Tamma switches accounts",
        "tool:issue.read" => "Read an issue",
        "tool:issue.update" => "Comment on or update an issue",
        "tool:issue.work" => "Take on an issue and start work on it",
        "tool:watch.file" => "Watch project files for changes",
        "tool:watch.alert" => "Watch issues or alerts for changes",
        "tool:wake.schedule" => "Schedule a wake-up for Tamma",
        "tool:watch.list" => "List watchers and wake-ups",
        "tool:watch.cancel" => "Cancel a watcher or wake-up",
        "tool:file_read" => "Read project files",
        "tool:git_status" => "Check a working copy's status",
        "tool:file_write" => "Edit project files in a working copy",
        "effect:worktree.create" => "Create a working copy",
        "tool:shell_execute" => "Run a terminal command",
        "tool:test_run" => "Run the project's tests",
        "effect:ci.run.trigger" => "Start an online test run",
        "tool:git_operations.read" => "Read Git history and changes",
        "effect:git.push" => "Push a branch",
        "effect:forge.pr.create" => "Open a pull request",
        "effect:forge.pr.merge" => "Merge a pull request",
        "effect:git.push.force" => "Force-push, rewriting shared history",
        "effect:repo.delete" => "Delete a repository or branch",
        "effect:tracker.issue.update" => "Update an issue",
        "effect:deploy.production" => "Deploy to production",
        "effect:external.message.send" => "Send a message outside this computer",
        "effect:model.turn.run" => "Ask an AI account to work",
        MCP_TOOL_INVOKE_KEY => "Use a tool from a connected app",
        "platform-task:provider.account.switch" => "Move a thread to another AI account",
        "effect:secret.rotate" => "Replace or reveal a secret",
        "effect:secret.request" => "Ask you for a secret privately",
        "effect:secret.store.github_secret" => "Save a secret to GitHub",
        "effect:secret.store.github_env_secret" => "Save a secret to a GitHub environment",
        "effect:secret.store.cloudflare_secret" => "Save a secret to Cloudflare",
        "effect:secret.store.keychain" => "Save a secret in this computer's keychain",
        "effect:secret.store.file" => "Save a secret in a project file kept out of Git",
        "effect:secret.gitignore.add" => "Keep a secret file out of Git",
        "effect:secret.file.read" => "Read a file that holds secrets",
        "automation:schedule.dispatch" => "Start scheduled work",
        "automation:trigger.ingest" => "React to a file, Git or web event",
        "automation:projection-rebuild" => "Refresh Tamma's saved views",
        "platform-task:schedule.control" => "Create, pause or run a schedule",
        "platform-task:workflow.control" => "Start, resume or cancel a run",
        "platform-task:governance.policy.update" => "Change the automation level",
        _ => return None,
    })
}

/// "Accept a plan", "Accept a threat model", …
pub fn document_label(key: DocumentTypeKey) -> &'static str {
    use DocumentTypeKey as K;
    match key {
        K::Findings => "Accept research findings",
        K::AmbiguityAssessment => "Accept a clarity check",
        K::Clarification => "Accept a clarification",
        K::Decomposition => "Accept a breakdown of the work",
        K::Plan => "Accept a plan",
        K::Design => "Accept a design",
        K::Review => "Accept a review",
        K::TriageDecision => "Accept how an issue was sorted",
        K::Diagnosis => "Accept a diagnosis",
        K::TestSpec => "Accept a test specification",
        K::AcceptanceCriteria => "Accept acceptance criteria",
        K::BacklogOrdering => "Accept a backlog order",
        K::SprintPlan => "Accept a sprint plan",
        K::TestPlan => "Accept a test plan",
        K::ThreatModel => "Accept a threat model",
        K::UxSpec => "Accept a user experience specification",
        K::Prose => "Accept written text",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::governance::shipped_catalog;

    /// The desktop copy guard's banned words (apps/desktop/src/lib/copy-guard.test.ts), plus
    /// catalog jargon that must never reach a person.
    const BANNED: &[&str] = &[
        "acpregistry:",
        "tammad",
        "daemon",
        "orchestrat",
        "brain",
        "tammaai",
        "lawh",
        "saqr",
        "pool",
        "failover",
        "fail over",
        "rotation",
        "coarse",
        "mcp",
        "projection",
        "dispatch",
        "ingest",
        "override",
        "dial",
        "forge",
        "effect:",
        "tool:",
        "document-type",
        "{",
    ];

    #[test]
    fn every_shipped_action_has_a_plain_label() {
        for d in &shipped_catalog().descriptors {
            let label = plain_label(&d.key).unwrap_or_else(|| panic!("no label for {}", d.key));
            let lower = label.to_lowercase();
            for word in BANNED {
                assert!(
                    !lower.contains(word),
                    "{}: `{label}` contains `{word}`",
                    d.key
                );
            }
            assert!(label.len() <= 60, "{}: label too long", d.key);
            assert!(!label.ends_with('.'), "{}: labels are not sentences", d.key);
        }
    }
}
