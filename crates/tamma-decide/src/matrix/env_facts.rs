//! Matrix-driven environment facts for agent turns.
//!
//! Flows define steps; agents choose tools. Rather than prescribing tool names
//! ("use Edit", "don't use Bash"), this module queries the real [`ActionMatrix`]
//! (with any active [`LevelResolver`] or policy evaluator) for the turn's effective
//! dial, `sandbox_verified` state, read/write scope, and confirmed-check eligibility,
//! and renders a short, factual environment note describing what runs automatically
//! vs what asks the person.

use crate::decision::{ALWAYS_HUMAN, DIAL_MAX};

use super::{ActionMatrix, LevelResolver};

/// Inputs describing a turn's effective execution and approval environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnvFactsContext {
    /// Effective automation dial for this turn (`0..=100`).
    pub dial: u8,
    /// Whether the turn's shell runs inside an OS sandbox verified to have applied.
    pub sandbox_verified: bool,
    /// Whether this turn is permitted to edit files in the run folder (`false` on
    /// read-only turns such as planning, reviewing, or research).
    pub worktree_edits: bool,
    /// Whether this turn has at least one runtime-validated confirmed command or
    /// unchanged pinned project check eligible for `test.run`.
    pub confirmed_checks: bool,
    /// Whether this turn has an attached checkout/worktree root. Without a checkout,
    /// runtime marks file and shell requests out of scope so they ask the person.
    pub has_checkout: bool,
}

impl EnvFactsContext {
    /// Context for an editing/coding turn with a checkout and confirmed project checks at `dial`.
    pub const fn read_write(dial: u8, sandbox_verified: bool) -> Self {
        Self {
            dial,
            sandbox_verified,
            worktree_edits: true,
            confirmed_checks: true,
            has_checkout: true,
        }
    }

    /// Context for a read-only turn with a checkout and without confirmed project checks at `dial`.
    pub const fn read_only(dial: u8, sandbox_verified: bool) -> Self {
        Self {
            dial,
            sandbox_verified,
            worktree_edits: false,
            confirmed_checks: false,
            has_checkout: true,
        }
    }

    /// Context for a turn without an attached checkout/worktree root.
    pub const fn without_checkout(dial: u8, sandbox_verified: bool) -> Self {
        Self {
            dial,
            sandbox_verified,
            worktree_edits: false,
            confirmed_checks: false,
            has_checkout: false,
        }
    }
}

/// Static catalog entry mapping a matrix action ID to its plain, tool-neutral fact label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EnvFactSpec {
    action_id: &'static str,
    label: &'static str,
    requires_write: bool,
    requires_confirmed_checks: bool,
}

/// Representative agent-facing action categories reported in the environment note.
///
/// Levels are NEVER hardcoded here: every status is derived from the matrix + resolver.
/// Engine-owned git actions (`git.commit`, `git.push`) are intentionally omitted because
/// Tamma owns committing/pushing and the shell matcher raises hook-running commits and
/// shell pushes to >= 85 without a verified sandbox.
const ENV_FACT_SPECS: &[EnvFactSpec] = &[
    EnvFactSpec {
        action_id: "fs.read",
        label: "reading files in the run folder",
        requires_write: false,
        requires_confirmed_checks: false,
    },
    EnvFactSpec {
        action_id: "fs.write",
        label: "editing files in the run folder",
        requires_write: true,
        requires_confirmed_checks: false,
    },
    EnvFactSpec {
        action_id: "test.run",
        label: "running the confirmed project checks",
        requires_write: false,
        requires_confirmed_checks: true,
    },
    EnvFactSpec {
        action_id: "shell.run.local",
        label: "inline interpreter scripts and unconfirmed local scripts",
        requires_write: true,
        requires_confirmed_checks: false,
    },
    EnvFactSpec {
        action_id: "shell.run",
        label: "unconfirmed commands",
        requires_write: true,
        requires_confirmed_checks: false,
    },
    EnvFactSpec {
        action_id: "fs.read.outside",
        label: "reads outside the run folder",
        requires_write: false,
        requires_confirmed_checks: false,
    },
    EnvFactSpec {
        action_id: "fs.write.outside",
        label: "writes outside the run folder",
        requires_write: true,
        requires_confirmed_checks: false,
    },
];

/// Evaluated status of one action category in the environment note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvFactEntry {
    pub action_id: &'static str,
    pub label: &'static str,
    pub effective_level: u8,
    pub automated: bool,
    pub disabled: bool,
}

/// Matrix-derived environment facts for one turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvFacts {
    pub dial: u8,
    pub sandbox_verified: bool,
    pub worktree_edits: bool,
    pub confirmed_checks: bool,
    pub has_checkout: bool,
    pub entries: Vec<EnvFactEntry>,
}

impl EnvFacts {
    /// Looks up the evaluated entry for a canonical action ID.
    pub fn entry(&self, action_id: &str) -> Option<&EnvFactEntry> {
        self.entries.iter().find(|e| e.action_id == action_id)
    }

    /// Labels of categories that run without asking in this environment.
    pub fn automated_labels(&self) -> Vec<&'static str> {
        self.entries
            .iter()
            .filter(|e| e.automated && !e.disabled)
            .map(|e| e.label)
            .collect()
    }

    /// Labels of categories that ask the person in this environment.
    pub fn asks_labels(&self) -> Vec<&'static str> {
        self.entries
            .iter()
            .filter(|e| !e.automated && !e.disabled)
            .map(|e| e.label)
            .collect()
    }

    /// Labels of categories explicitly disabled by policy.
    pub fn disabled_labels(&self) -> Vec<&'static str> {
        self.entries
            .iter()
            .filter(|e| e.disabled)
            .map(|e| e.label)
            .collect()
    }

    /// Renders a compact, factual environment note (never prescribing tool names or
    /// revealing host filesystem paths).
    pub fn render(&self) -> String {
        let sandbox = if self.sandbox_verified {
            "verified OS sandbox"
        } else {
            "no verified OS sandbox"
        };
        let mode = if !self.has_checkout {
            ", no checkout"
        } else if self.worktree_edits {
            ""
        } else {
            ", read-only turn"
        };
        let auto = self.automated_labels();
        let asks = self.asks_labels();
        let disabled = self.disabled_labels();

        let auto_line = if auto.is_empty() {
            "none".to_owned()
        } else {
            auto.join(", ")
        };
        let asks_line = if asks.is_empty() {
            "always-ask actions only".to_owned()
        } else {
            asks.join(", ")
        };

        let mut out = format!(
            "Environment (dial {}, {sandbox}{mode}):\n- Runs automatically: {auto_line}.\n- Asks the person: {asks_line}.",
            self.dial
        );
        if !disabled.is_empty() {
            out.push_str(&format!("\n- Disabled by policy: {}.", disabled.join(", ")));
        }
        out
    }
}

/// Evaluates environment facts directly from `matrix` and `resolver` for `ctx`.
pub fn evaluate_env_facts(
    matrix: &ActionMatrix,
    ctx: EnvFactsContext,
    resolver: &dyn LevelResolver,
) -> EnvFacts {
    evaluate_env_facts_with_decision(matrix, ctx, |action_id| {
        matrix
            .effective_level_with(action_id, resolver)
            .map(|(level, _)| (level, true))
    })
}

/// Evaluates environment facts directly from `matrix` using a custom `(effective_level, enabled)`
/// lookup.
pub fn evaluate_env_facts_with_decision<F>(
    matrix: &ActionMatrix,
    ctx: EnvFactsContext,
    mut resolve: F,
) -> EnvFacts
where
    F: FnMut(&str) -> Option<(u8, bool)>,
{
    let dial = ctx.dial.min(DIAL_MAX);
    // Matches matcher.rs H6: without a verified OS sandbox, actions in UNSANDBOXED_CODE
    // (e.g. `shell.run.local`) are raised to `shell.run`'s shipped level.
    let unsandboxed_floor = matrix.action_by_id("shell.run").map(|a| a.level);

    let confirmed_checks = ctx.has_checkout && ctx.confirmed_checks;
    let worktree_edits = ctx.has_checkout && ctx.worktree_edits;

    let entries = ENV_FACT_SPECS
        .iter()
        .filter(|spec| !spec.requires_confirmed_checks || confirmed_checks)
        .map(|spec| {
            let (mut level, enabled) = resolve(spec.action_id).unwrap_or((ALWAYS_HUMAN, false));
            if matrix
                .action_by_id(spec.action_id)
                .is_some_and(|a| a.locked)
            {
                level = ALWAYS_HUMAN;
            }
            if !ctx.sandbox_verified && super::matcher::UNSANDBOXED_CODE.contains(&spec.action_id) {
                if let Some(floor) = unsandboxed_floor {
                    level = level.max(floor);
                }
            }
            let disabled = !enabled;
            let in_turn_scope = ctx.has_checkout && (!spec.requires_write || worktree_edits);
            let automated = enabled && in_turn_scope && level < ALWAYS_HUMAN && dial >= level;
            EnvFactEntry {
                action_id: spec.action_id,
                label: spec.label,
                effective_level: level,
                automated,
                disabled,
            }
        })
        .collect();

    EnvFacts {
        dial,
        sandbox_verified: ctx.sandbox_verified,
        worktree_edits,
        confirmed_checks,
        has_checkout: ctx.has_checkout,
        entries,
    }
}

/// Convenience helper: evaluates and renders the factual environment note for `ctx`.
pub fn environment_facts_note(
    matrix: &ActionMatrix,
    ctx: EnvFactsContext,
    resolver: &dyn LevelResolver,
) -> String {
    evaluate_env_facts(matrix, ctx, resolver).render()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::matrix::{shipped_matrix, LevelSource, ShippedLevels};

    #[derive(Debug)]
    struct MapOverrides(HashMap<String, u8>);

    impl LevelResolver for MapOverrides {
        fn effective_level(
            &self,
            matrix: &ActionMatrix,
            action_id: &str,
        ) -> Option<(u8, LevelSource)> {
            if let Some(&lvl) = self.0.get(action_id) {
                return Some((lvl, LevelSource::Override));
            }
            ShippedLevels.effective_level(matrix, action_id)
        }
    }

    #[test]
    fn every_env_fact_action_exists_in_shipped_matrix_and_omits_engine_git_ops() {
        let matrix = shipped_matrix();
        for spec in ENV_FACT_SPECS {
            assert!(
                matrix.action_by_id(spec.action_id).is_some(),
                "env fact action `{}` missing from shipped matrix",
                spec.action_id
            );
            assert!(
                !matches!(spec.action_id, "git.commit" | "git.push"),
                "engine-owned git action `{}` should not be advertised to agents",
                spec.action_id
            );
        }
    }

    #[test]
    fn env_facts_change_accurately_across_dials_without_sandbox() {
        let matrix = shipped_matrix();

        let at_25 = evaluate_env_facts(
            matrix,
            EnvFactsContext::read_write(25, false),
            &ShippedLevels,
        );
        assert!(at_25.entry("fs.read").unwrap().automated);
        assert!(at_25.entry("fs.write").unwrap().automated);
        assert!(!at_25.entry("test.run").unwrap().automated);
        assert!(!at_25.entry("shell.run.local").unwrap().automated);
        assert!(!at_25.entry("shell.run").unwrap().automated);
        assert!(!at_25.entry("fs.read.outside").unwrap().automated);
        assert!(!at_25.entry("fs.write.outside").unwrap().automated);

        let at_50 = evaluate_env_facts(
            matrix,
            EnvFactsContext::read_write(50, false),
            &ShippedLevels,
        );
        assert!(at_50.entry("fs.read").unwrap().automated);
        assert!(at_50.entry("fs.write").unwrap().automated);
        assert!(at_50.entry("test.run").unwrap().automated);
        // Without a verified sandbox, shell.run.local is raised to shell.run (85).
        assert!(!at_50.entry("shell.run.local").unwrap().automated);
        assert_eq!(at_50.entry("shell.run.local").unwrap().effective_level, 85);
        assert!(!at_50.entry("shell.run").unwrap().automated);

        let at_75 = evaluate_env_facts(
            matrix,
            EnvFactsContext::read_write(75, false),
            &ShippedLevels,
        );
        assert!(at_75.entry("fs.read").unwrap().automated);
        assert!(at_75.entry("fs.write").unwrap().automated);
        assert!(at_75.entry("test.run").unwrap().automated);
        assert!(!at_75.entry("shell.run.local").unwrap().automated);
        assert!(!at_75.entry("shell.run").unwrap().automated);
        assert!(!at_75.entry("fs.read.outside").unwrap().automated);
        assert!(!at_75.entry("fs.write.outside").unwrap().automated);

        let at_90 = evaluate_env_facts(
            matrix,
            EnvFactsContext::read_write(90, false),
            &ShippedLevels,
        );
        assert!(at_90.entry("shell.run.local").unwrap().automated);
        assert!(at_90.entry("shell.run").unwrap().automated);
        assert!(at_90.entry("fs.read.outside").unwrap().automated);
        assert!(!at_90.entry("fs.write.outside").unwrap().automated);
    }

    #[test]
    fn sandbox_verified_flips_local_scripts_without_lowering_unconfirmed_commands() {
        let matrix = shipped_matrix();

        let unsandboxed = evaluate_env_facts(
            matrix,
            EnvFactsContext::read_write(75, false),
            &ShippedLevels,
        );
        let sandboxed = evaluate_env_facts(
            matrix,
            EnvFactsContext::read_write(75, true),
            &ShippedLevels,
        );

        assert!(!unsandboxed.entry("shell.run.local").unwrap().automated);
        assert!(sandboxed.entry("shell.run.local").unwrap().automated);
        assert_eq!(
            sandboxed.entry("shell.run.local").unwrap().effective_level,
            40
        );

        // Unconfirmed commands stay at shell.run (85) even inside a verified sandbox.
        assert!(!unsandboxed.entry("shell.run").unwrap().automated);
        assert!(!sandboxed.entry("shell.run").unwrap().automated);

        // At dial 50, flipping sandbox_verified also flips shell.run.local (40 <= 50).
        let unsandboxed_50 = evaluate_env_facts(
            matrix,
            EnvFactsContext::read_write(50, false),
            &ShippedLevels,
        );
        let sandboxed_50 = evaluate_env_facts(
            matrix,
            EnvFactsContext::read_write(50, true),
            &ShippedLevels,
        );
        assert!(!unsandboxed_50.entry("shell.run.local").unwrap().automated);
        assert!(sandboxed_50.entry("shell.run.local").unwrap().automated);

        // At dial 25, shell.run.local (40 > 25) still asks even with a verified sandbox.
        let sandboxed_25 = evaluate_env_facts(
            matrix,
            EnvFactsContext::read_write(25, true),
            &ShippedLevels,
        );
        assert!(!sandboxed_25.entry("shell.run.local").unwrap().automated);

        let unsandboxed_note = unsandboxed.render();
        let sandboxed_note = sandboxed.render();
        assert!(unsandboxed_note.contains("no verified OS sandbox"));
        assert!(sandboxed_note.contains("verified OS sandbox"));
        assert!(!sandboxed_note.contains("no verified OS sandbox"));
        assert_ne!(unsandboxed_note, sandboxed_note);
    }

    #[test]
    fn read_only_and_unconfirmed_checks_gate_turn_scope_accurately() {
        let matrix = shipped_matrix();
        let ro_no_checks =
            evaluate_env_facts(matrix, EnvFactsContext::read_only(75, true), &ShippedLevels);
        assert!(ro_no_checks.entry("fs.read").unwrap().automated);
        assert!(ro_no_checks.entry("test.run").is_none());
        assert!(!ro_no_checks.entry("fs.write").unwrap().automated);
        assert!(!ro_no_checks.entry("shell.run.local").unwrap().automated);
        let note = ro_no_checks.render();
        assert!(note.contains("read-only turn"), "{note}");
        assert!(!note.contains("confirmed project checks"), "{note}");

        let ro_with_checks = evaluate_env_facts(
            matrix,
            EnvFactsContext {
                dial: 75,
                sandbox_verified: false,
                worktree_edits: false,
                confirmed_checks: true,
                has_checkout: true,
            },
            &ShippedLevels,
        );
        assert!(ro_with_checks.entry("fs.read").unwrap().automated);
        assert!(ro_with_checks.entry("test.run").unwrap().automated);
        assert!(!ro_with_checks.entry("fs.write").unwrap().automated);

        let no_checkout = evaluate_env_facts(
            matrix,
            EnvFactsContext::without_checkout(90, true),
            &ShippedLevels,
        );
        assert!(no_checkout.automated_labels().is_empty());
        assert!(no_checkout.entry("test.run").is_none());
        let no_checkout_note = no_checkout.render();
        assert!(
            no_checkout_note.contains("no checkout"),
            "{no_checkout_note}"
        );
        assert!(
            no_checkout_note.contains("Runs automatically: none."),
            "{no_checkout_note}"
        );
    }

    #[test]
    fn respects_per_action_overrides_via_level_resolver() {
        let matrix = shipped_matrix();
        let overrides = MapOverrides(HashMap::from([
            ("fs.write".to_owned(), 80),
            ("fs.read.outside".to_owned(), 70),
            ("shell.run.local".to_owned(), 80),
        ]));

        let facts = evaluate_env_facts(matrix, EnvFactsContext::read_write(75, true), &overrides);
        assert!(!facts.entry("fs.write").unwrap().automated);
        assert!(facts.entry("fs.read.outside").unwrap().automated);
        assert!(!facts.entry("shell.run.local").unwrap().automated);

        let note = facts.render();
        let (auto_section, asks_section) = note.split_once("- Asks the person:").unwrap();
        assert!(auto_section.contains("reads outside the run folder"));
        assert!(asks_section.contains("editing files in the run folder"));
        assert!(asks_section.contains("inline interpreter scripts and unconfirmed local scripts"));
    }

    #[test]
    fn note_is_short_factual_tool_neutral_and_path_free() {
        let matrix = shipped_matrix();
        let forbidden_phrases = [
            "use Edit",
            "use Write",
            "use Read",
            "use Bash",
            "don't use",
            "do not use",
            "avoid using",
            "prefer ",
            "instead of",
            "Bash",
            "MultiEdit",
            "Grep",
            "Glob",
            "git commit",
            "git push",
            "/Users/",
            "/home/",
            "/tmp/",
            "C:\\",
            "~/",
        ];
        for dial in [0, 25, 50, 75, 90, 100] {
            for sandbox_verified in [false, true] {
                for worktree_edits in [false, true] {
                    for confirmed_checks in [false, true] {
                        for has_checkout in [false, true] {
                            let note = environment_facts_note(
                                matrix,
                                EnvFactsContext {
                                    dial,
                                    sandbox_verified,
                                    worktree_edits,
                                    confirmed_checks,
                                    has_checkout,
                                },
                                &ShippedLevels,
                            );
                            assert!(
                                note.lines().count() <= 4,
                                "note too many lines at dial {dial}: {note}"
                            );
                            assert!(
                                note.len() <= 500,
                                "note too long ({} bytes) at dial {dial}: {note}",
                                note.len()
                            );
                            for phrase in forbidden_phrases {
                                assert!(
                                    !note.contains(phrase),
                                    "note at dial {dial} contained forbidden phrase `{phrase}`: {note}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}
