//! `tamma hook pre-commit` (run by Git) and `tamma hooks remove --all`.
//!
//! Neither talks to the daemon or makes a state root: the hook must be quick and work with
//! Tamma closed, and the Windows uninstaller runs `remove --all` after stopping Tamma.

use std::path::{Path, PathBuf};

use serde_json::json;
use tamma_git::secret_hook::{staged_secret_names, Store};

use crate::commands::Outcome;
use crate::exit::{CliError, Exit};
use crate::format::sanitize;

/// Most names printed for one blocked commit.
const MAX_NAMES: usize = 50;

/// The `git` that ran the hook: Git's own exec dir when it says, else `git` (Git puts its
/// exec dir first on the hook's `PATH`).
fn hook_git() -> PathBuf {
    let name = if cfg!(windows) { "git.exe" } else { "git" };
    std::env::var_os("GIT_EXEC_PATH")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .filter(|git| git.is_file())
        .unwrap_or_else(|| PathBuf::from("git"))
}

/// What the person sees for a blocked commit. Names go to their own terminal only.
pub fn blocked_message(names: &[String]) -> String {
    let mut text =
        String::from("Tamma stopped this commit: these staged files look like secrets.\n");
    for name in names.iter().take(MAX_NAMES) {
        text.push_str("  ");
        text.push_str(&sanitize(name, false));
        text.push('\n');
    }
    if names.len() > MAX_NAMES {
        text.push_str(&format!("  …and {} more\n", names.len() - MAX_NAMES));
    }
    text.push_str(
        "Unstage them (git restore --staged <file>) and add them to .gitignore.\n\
         To commit anyway, run git commit --no-verify. You can turn this check off in \
         Tamma's Settings > Projects.",
    );
    text
}

/// The check Tamma's pre-commit hook runs. Exit 0 lets the commit through.
pub fn pre_commit() -> Result<Outcome, CliError> {
    let cwd = std::env::current_dir()?;
    let names = match staged_secret_names(&hook_git(), &cwd) {
        Ok(names) => names,
        Err(_) => {
            // Tamma is here but couldn't look: stop rather than guess.
            eprintln!(
                "Tamma couldn't check the staged files, so this commit was stopped. To commit \
                 anyway, run git commit --no-verify."
            );
            return Ok(Outcome::with_exit(
                "hook.pre-commit",
                json!({"outcome": "failed"}),
                String::new(),
                Exit::Unavailable,
            ));
        }
    };
    if names.is_empty() {
        return Ok(Outcome::ok(
            "hook.pre-commit",
            json!({"outcome": "clean"}),
            String::new(),
        ));
    }
    eprintln!("{}", blocked_message(&names));
    Ok(Outcome::with_exit(
        "hook.pre-commit",
        json!({"outcome": "blocked-secret", "count": names.len()}),
        String::new(),
        Exit::GateFailed,
    ))
}

/// The state root `--home` / `TAMMA_HOME` names, else `~/.tamma`, without making it.
fn state_root(explicit: Option<PathBuf>) -> Result<PathBuf, CliError> {
    if let Some(root) = explicit {
        return Ok(root);
    }
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(h).join(".tamma"))
        .ok_or_else(|| CliError::usage("cannot find your home folder; set TAMMA_HOME"))
}

/// `tamma hooks remove --all`: removes every pre-commit hook Tamma installed, leaving every
/// byte that isn't Tamma's. The switches in Settings stay as they are.
pub fn remove_all(explicit: Option<PathBuf>, all: bool) -> Result<Outcome, CliError> {
    if !all {
        return Err(CliError::usage(
            "say which hooks: `tamma hooks remove --all` removes every hook Tamma installed",
        ));
    }
    let path = Store::path(&state_root(explicit)?);
    remove_all_at(&path)
}

fn remove_all_at(path: &Path) -> Result<Outcome, CliError> {
    if !path.exists() {
        return Ok(Outcome::ok(
            "hooks.remove",
            json!({"removed": 0, "failed": 0}),
            "Tamma has no hooks installed.".into(),
        ));
    }
    let mut store = Store::load(path)
        .map_err(|_| CliError::new(Exit::Config, "Tamma's hook list can't be read"))?;
    let (removed, failed) = store.remove_all();
    store
        .save(path)
        .map_err(|_| CliError::internal("Tamma's hook list can't be saved"))?;
    let human = if failed == 0 {
        format!("Removed Tamma's pre-commit hook from {removed} project(s).")
    } else {
        format!(
            "Removed Tamma's pre-commit hook from {removed} project(s); {failed} couldn't be \
             removed."
        )
    };
    Ok(Outcome::with_exit(
        "hooks.remove",
        json!({"removed": removed, "failed": failed}),
        human,
        if failed == 0 {
            Exit::Ok
        } else {
            Exit::Internal
        },
    ))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn the_message_lists_names_without_control_characters() {
        let names = vec![".env".to_owned(), "a\u{1b}[31m.pem".to_owned()];
        let text = blocked_message(&names);
        assert!(text.contains("  .env\n"));
        assert!(!text.contains('\u{1b}'));
        assert!(text.contains("--no-verify"));
        let many: Vec<String> = (0..60).map(|i| format!("{i}.pem")).collect();
        assert!(blocked_message(&many).contains("…and 10 more"));
    }

    #[test]
    fn remove_all_without_a_list_does_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let out = remove_all(Some(dir.path().join("none")), true).unwrap();
        assert_eq!(out.exit, Exit::Ok);
        assert!(!dir.path().join("none").exists());
        assert_eq!(
            remove_all(Some(dir.path().into()), false).unwrap_err().exit,
            Exit::Usage
        );
    }
}
