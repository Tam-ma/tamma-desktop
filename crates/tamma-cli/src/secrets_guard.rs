//! `tamma secrets check-staged` / `install-hook`: the pre-commit side of the commit guard.
//!
//! The check runs in the background service, which knows the secrets Tamma saved (by keyed
//! fingerprint only). Without the service it still blocks secret files (`.env*`, keys).

use serde_json::json;

use crate::cli::SecretsAction;
use crate::commands::{Ctx, Outcome};
use crate::exit::{CliError, Exit};

fn repo_root() -> Result<std::path::PathBuf, CliError> {
    let cwd = std::env::current_dir()?;
    let git = tamma_git::runner::Git::system()
        .map_err(|_| CliError::new(Exit::Config, "Git is not installed"))?;
    let out = git
        .cmd(&cwd)
        .args(["rev-parse", "--show-toplevel"])
        .run()
        .map_err(|_| CliError::usage("run this inside a Git repository"))?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().into())
}

pub async fn run(ctx: &Ctx, action: &SecretsAction) -> Result<Outcome, CliError> {
    match action {
        SecretsAction::CheckStaged => check_staged(ctx).await,
        SecretsAction::InstallHook => install_hook(),
    }
}

async fn check_staged(ctx: &Ctx) -> Result<Outcome, CliError> {
    let repo = repo_root()?;
    let remote = match ctx.session().await {
        Ok(mut s) => s
            .client
            .call("secret.guard.check_staged", json!({"repo": repo}))
            .await
            .ok(),
        Err(_) => None,
    };
    let result = match remote {
        Some(v) => v,
        None => {
            let git = tamma_git::runner::Git::system()
                .map_err(|_| CliError::new(Exit::Config, "Git is not installed"))?;
            match tamma_git::secret_guard::check_staged(&git, &repo, false) {
                Ok(()) => json!({"ok": true}),
                Err(e) => json!({"ok": false, "message": e.to_string()}),
            }
        }
    };
    if result["ok"] == true {
        Ok(Outcome::ok(
            "secrets.check_staged",
            result,
            "No secrets in the staged changes.".to_owned(),
        ))
    } else {
        Err(CliError::new(
            Exit::GateFailed,
            result["message"]
                .as_str()
                .unwrap_or("Tamma blocked this commit because it would add a secret to Git."),
        ))
    }
}

fn install_hook() -> Result<Outcome, CliError> {
    let repo = repo_root()?;
    let git = tamma_git::runner::Git::system()
        .map_err(|_| CliError::new(Exit::Config, "Git is not installed"))?;
    let out = git
        .cmd(&repo)
        .args(["rev-parse", "--git-path", "hooks/pre-commit"])
        .run()
        .map_err(|_| CliError::usage("run this inside a Git repository"))?;
    let rel = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let hook = repo.join(rel);
    if hook.exists() {
        return Err(CliError::new(
            Exit::Conflict,
            format!(
                "{} already exists; add `tamma secrets check-staged` to it yourself",
                hook.display()
            ),
        ));
    }
    if let Some(dir) = hook.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&hook, "#!/bin/sh\n# Added by Tamma: block commits that add a secret.\nexec tamma secrets check-staged\n")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(Outcome::ok(
        "secrets.install_hook",
        json!({"hook": hook}),
        format!("Added the secret check to {}", hook.display()),
    ))
}
