//! Git's settings for the commands Codex runs.
//!
//! The person's own Git settings can hold tokens and name programs that hand out passwords, so
//! they are closed to these commands ([`super::codex_reads`]). `GIT_CONFIG_GLOBAL` names a file
//! Tamma writes instead, with what a commit needs: the name, the email and how files are stored.
//! Nothing with a web address goes in.
//!
//! Signing a commit needs a key that is closed too. Then the commit stops with a message
//! ([`NO_SIGN`]): it is never made unsigned because Tamma left the setting out.

use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::driver::{DriverContext, ProviderError};
use crate::drivers::codex_refuse::refuse;

const TIMEOUT: Duration = Duration::from_secs(10);

/// What is taken over, as Git prints the names.
const KEPT: &[&str] = &[
    "user.name",
    "user.email",
    "user.useconfigonly",
    "user.signingkey",
    "author.name",
    "author.email",
    "committer.name",
    "committer.email",
    "commit.gpgsign",
    "commit.cleanup",
    "tag.gpgsign",
    "tag.forcesignannotated",
    "gpg.format",
    "core.autocrlf",
    "core.eol",
    "core.safecrlf",
    "core.whitespace",
    "core.quotepath",
    "core.longpaths",
    "core.precomposeunicode",
    "core.hookspath",
    "core.fscache",
    "core.symlinks",
    "core.protectntfs",
    "http.sslbackend",
    "http.sslcainfo",
    "http.sslcapath",
    "i18n.commitencoding",
    "init.defaultbranch",
    "merge.conflictstyle",
    "merge.ff",
    "pull.ff",
    "pull.rebase",
    "rebase.autosquash",
    "rebase.autostash",
    "diff.algorithm",
    "push.default",
    "safe.directory",
];

/// Git LFS as its own installer sets it up: without it a large file would be committed whole.
const LFS: &str = "[filter \"lfs\"]\n\tclean = \"git-lfs clean -- %f\"\n\tsmudge = \"git-lfs smudge -- %f\"\n\tprocess = \"git-lfs filter-process\"\n\trequired = true\n";

/// Clears any credential helper from lower-priority config scopes.
const CLEAR_CREDENTIAL_HELPER: &str = "[credential]\n\thelper =\n";

/// Stands in for the program that signs.
const NO_SIGN: &str = "#!/bin/sh\n\
echo 'This computer signs its commits, and Tamma keeps the signing key closed to Codex. The commit was not made. Do not turn signing off: tell the person, who can make this commit.' >&2\n\
exit 1\n";

/// Writes the settings for a turn in `ctx` and returns their folder and file.
pub(super) fn write(
    ctx: &DriverContext,
    homes: &[PathBuf],
) -> Result<(PathBuf, PathBuf), ProviderError> {
    let home = homes.first().map(PathBuf::as_path);
    let mut env: Vec<(String, String)> = ctx
        .env
        .vars()
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    // `run_probe_command` clears the child environment before spawning `git config --global`.
    // When `own_files` found a `.gitconfig` under `homes` but `ctx.env` omitted `HOME`, supply
    // the resolved home to the read-only probe so Git does not fail with `fatal: $HOME not set`.
    if let Some(h) = home {
        let has_home = env.iter().any(|(k, v)| {
            (k == "HOME" || (cfg!(windows) && k.eq_ignore_ascii_case("USERPROFILE")))
                && !v.is_empty()
        });
        if !has_home {
            let home_val = h.to_string_lossy().into_owned();
            env.push(("HOME".into(), home_val.clone()));
            if cfg!(windows) {
                env.push(("USERPROFILE".into(), home_val));
            }
        }
    }
    // Read system settings too because `GIT_CONFIG_NOSYSTEM=1` is set on the child environment:
    // on Windows, Git's system config carries line-ending, SSL CA, symlink, fscache and LFS
    // settings that local commands still need.
    let system_args = ["config", "--system", "--includes", "-z", "--list"].map(str::to_owned);
    let system_listed = match crate::detect::run_probe_command(
        "git",
        &system_args,
        &env,
        ctx.cwd.as_deref(),
        TIMEOUT,
        &ctx.agent_pids.for_quiet_checks(),
    ) {
        Ok(out) if out.success => out.stdout,
        _ => String::new(),
    };
    let own: Vec<PathBuf> = own_files(ctx, homes);
    let global_listed = if own.iter().any(|f| f.exists()) {
        let args = ["config", "--global", "--includes", "-z", "--list"].map(str::to_owned);
        let out = crate::detect::run_probe_command(
            "git",
            &args,
            &env,
            ctx.cwd.as_deref(),
            TIMEOUT,
            &ctx.agent_pids.for_quiet_checks(),
        );
        match out {
            Ok(out) if out.success => out.stdout,
            // Without Git there is no commit to get wrong.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            _ => return Err(unusable()),
        }
    } else {
        String::new()
    };
    let mut listed = system_listed;
    if !global_listed.is_empty() {
        if !listed.is_empty() && !listed.ends_with('\0') {
            listed.push('\0');
        }
        listed.push_str(&global_listed);
    }
    let beside = |name: &str| {
        // What Git falls back to when the setting is missing.
        let listed = listed
            .split('\0')
            .filter_map(|e| e.split_once('\n'))
            .rfind(|(k, _)| *k == format!("core.{name}sfile"))
            .map(|(_, v)| match (v.strip_prefix("~/"), home) {
                (Some(rest), Some(home)) => home.join(rest),
                _ => PathBuf::from(v),
            });
        let file = listed.or_else(|| {
            let xdg = ctx.env.get("XDG_CONFIG_HOME").filter(|v| !v.is_empty());
            let base = xdg
                .map(PathBuf::from)
                .or_else(|| Some(home?.join(".config")));
            let name = if name == "exclude" {
                "ignore"
            } else {
                "attributes"
            };
            Some(base?.join("git").join(name))
        });
        file.and_then(|f| std::fs::read_to_string(f).ok())
            .unwrap_or_default()
    };
    let (ignore, attributes) = (beside("exclude"), beside("attribute"));
    let text = settings(&listed);
    let mut hash = Sha256::new();
    for part in [
        &text,
        &ignore,
        &attributes,
        NO_SIGN,
        CLEAR_CREDENTIAL_HELPER,
    ] {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part.as_bytes());
    }
    let mark: String = hash
        .finalize()
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect();
    // Named for what is in it: turns side by side don't write over each other.
    let dir = ctx.profile_root.join("codex-git").join(mark);
    let at = |name: &str| dir.join(name);
    let text = format!(
        "{text}[core]\n\texcludesfile = {}\n\tattributesfile = {}\n{CLEAR_CREDENTIAL_HELPER}[gpg]\n\tprogram = {no}\n[gpg \"ssh\"]\n\tprogram = {no}\n[gpg \"x509\"]\n\tprogram = {no}\n",
        quoted(&at("ignore").to_string_lossy()),
        quoted(&at("attributes").to_string_lossy()),
        no = quoted(&at("no-sign").to_string_lossy()),
    );
    put(&dir, "ignore", &ignore)
        .and_then(|()| put(&dir, "attributes", &attributes))
        .and_then(|()| put(&dir, "no-sign", NO_SIGN))
        .and_then(|()| put(&dir, "config", &text))
        .map_err(|_| unusable())?;
    let file = at("config");
    Ok((dir, file))
}

/// The person's Git settings files, which are closed.
pub(super) fn own_files(ctx: &DriverContext, homes: &[PathBuf]) -> Vec<PathBuf> {
    let var = |n: &str| ctx.env.get(n).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(file) = var("GIT_CONFIG_GLOBAL") {
        return vec![file];
    }
    let mut files = Vec::new();
    for h in homes {
        let p = h.join(".gitconfig");
        if !files.contains(&p) {
            files.push(p);
        }
    }
    if let Some(xdg) = var("XDG_CONFIG_HOME") {
        let p = xdg.join("git/config");
        if !files.contains(&p) {
            files.push(p);
        }
    } else {
        for h in homes {
            let p = h.join(".config/git/config");
            if !files.contains(&p) {
                files.push(p);
            }
        }
    }
    files
}

fn unusable() -> ProviderError {
    refuse(
        "Tamma did not start Codex: it can't read your Git settings. Check `.gitconfig` with `git config --global --list`, or use another tool."
            .into(),
    )
}

/// The kept settings from `git config -z --list`, as a settings file.
fn settings(listed: &str) -> String {
    let mut out = String::from("# Written by Tamma for the commands Codex runs.\n");
    let mut lfs = false;
    for entry in listed.split('\0').filter(|e| !e.is_empty()) {
        // Without a value Git prints the name alone: it means true.
        let (name, value) = entry.split_once('\n').unwrap_or((entry, "true"));
        lfs |= name == "filter.lfs.clean" || name == "filter.lfs.process";
        let Some((section, key)) = name.split_once('.').filter(|_| KEPT.contains(&name)) else {
            continue;
        };
        if value.contains("://") {
            continue;
        }
        out.push_str(&format!("[{section}]\n\t{key} = {}\n", quoted(value)));
    }
    if lfs {
        out.push_str(LFS);
    }
    out
}

fn quoted(value: &str) -> String {
    let mut out = String::from("\"");
    for c in value.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Writes `dir/name` in one step, unless it is there as it should be.
fn put(dir: &Path, name: &str, text: &str) -> std::io::Result<()> {
    let to = dir.join(name);
    if std::fs::read_to_string(&to).is_ok_and(|now| now == text) {
        return Ok(());
    }
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{name}.{}", uuid::Uuid::new_v4()));
    std::fs::write(&tmp, text)?;
    #[cfg(unix)]
    if name == "no-sign" {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::rename(&tmp, &to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_a_commit_needs_is_taken_over() {
        let listed = [
            "user.name\nA \"B\" \\ C",
            "user.email\na@example.com",
            "commit.gpgsign",
            "credential.helper\nstore",
            "credential.https://example.com.helper\nmanager",
            "url.https://u:tok@host/.insteadof\nhttps://host/",
            "http.https://host/.extraheader\nAuthorization: tok",
            "http.sslbackend\nopenssl",
            "http.sslcainfo\n/etc/ssl/ca-bundle.crt",
            "core.fscache\ntrue",
            "core.symlinks\nfalse",
            "core.fsmonitor\ntok",
            "include.path\n~/tok.inc",
            "alias.x\n!sh -c tok",
            "core.sshcommand\nssh -i tok",
            "core.hookspath\nhttps://u:tok@host",
            "gpg.program\n/x/tok",
            "safe.directory\n/a",
            "safe.directory\n/b",
            "filter.lfs.clean\ntok",
        ]
        .join("\0");
        let text = settings(&listed);
        assert!(!text.contains("tok"), "{text}");
        assert!(!text.contains("credential") && !text.contains("include"));
        assert!(!text.contains("fsmonitor"), "{text}");
        assert!(text.contains(r#"name = "A \"B\" \\ C""#), "{text}");
        assert!(text.contains("gpgsign = \"true\""), "{text}");
        assert!(text.contains("sslbackend = \"openssl\""), "{text}");
        assert!(
            text.contains("sslcainfo = \"/etc/ssl/ca-bundle.crt\""),
            "{text}"
        );
        assert!(text.contains("fscache = \"true\""), "{text}");
        assert!(text.contains("symlinks = \"false\""), "{text}");
        assert_eq!(text.matches("directory = ").count(), 2);
        assert!(text.contains("git-lfs clean"), "{text}");
    }

    #[test]
    fn system_git_settings_reach_written_config_while_credential_helpers_do_not() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        let sys_cfg = tmp.path().join("sys-gitconfig");
        std::fs::write(
            &sys_cfg,
            "[core]\n\tfscache = true\n\tsymlinks = false\n[http]\n\tsslbackend = openssl\n[credential]\n\thelper = sysglobal\n[credential \"https://example.com\"]\n\thelper = sysurl\n",
        )
        .unwrap();

        let layout = crate::profiles::ProfileLayout::new(tmp.path().join("providers")).unwrap();
        let mut reg = crate::registry::Registry::default();
        let mut env_overrides = std::collections::BTreeMap::new();
        env_overrides.insert(
            "GIT_CONFIG_SYSTEM".into(),
            sys_cfg.to_string_lossy().into_owned(),
        );
        let inst = reg
            .create(
                crate::registry::InstanceSpec {
                    account_home: crate::registry::AccountHome::System,
                    instance_id: "codex".into(),
                    driver: "codex".into(),
                    env: env_overrides,
                    ..crate::registry::InstanceSpec::default()
                },
                1,
            )
            .unwrap()
            .clone();
        let profile = layout.ensure(&inst.instance_id, &inst.driver).unwrap();
        let path_env = std::env::var("PATH").unwrap_or_default();
        let home_str = home.to_string_lossy().into_owned();
        let env = crate::launch_env::LaunchEnv::build(
            &inst,
            &profile,
            &[
                ("PATH".into(), path_env),
                ("HOME".into(), home_str.clone()),
                ("USERPROFILE".into(), home_str),
            ],
            None,
        );
        let ctx = DriverContext {
            instance: inst,
            env,
            profile_root: profile.root,
            cwd: Some(ws),
            mcp_servers: Vec::new(),
            agent_pids: tamma_core::agent_pids::AgentPidRegistry::new(),
            sandbox_write_roots: Vec::new(),
            read_roots: Vec::new(),
            dial: None,
        };
        let (_dir, written_file) = write(&ctx, std::slice::from_ref(&home)).unwrap();
        let written = std::fs::read_to_string(&written_file).unwrap();
        assert!(written.contains("fscache = \"true\""), "{written}");
        assert!(written.contains("symlinks = \"false\""), "{written}");
        assert!(written.contains("sslbackend = \"openssl\""), "{written}");
        assert!(written.contains("[credential]\n\thelper =\n"), "{written}");
        assert!(!written.contains("sysglobal"), "{written}");
        assert!(!written.contains("sysurl"), "{written}");
    }

    #[test]
    fn write_reads_global_gitconfig_even_when_ctx_env_omits_home() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(
            home.join(".gitconfig"),
            "[user]\n\tname = Ada Lovelace\n\temail = ada@example.invalid\n",
        )
        .unwrap();

        let layout = crate::profiles::ProfileLayout::new(tmp.path().join("providers")).unwrap();
        let mut reg = crate::registry::Registry::default();
        let inst = reg
            .create(
                crate::registry::InstanceSpec {
                    account_home: crate::registry::AccountHome::System,
                    instance_id: "codex".into(),
                    driver: "codex".into(),
                    ..crate::registry::InstanceSpec::default()
                },
                1,
            )
            .unwrap()
            .clone();
        let profile = layout.ensure(&inst.instance_id, &inst.driver).unwrap();
        let path_env = std::env::var("PATH").unwrap_or_default();
        // Deliberately omit HOME / USERPROFILE from `ctx.env` while `homes` contains `home`.
        let env = crate::launch_env::LaunchEnv::build(
            &inst,
            &profile,
            &[("PATH".into(), path_env)],
            None,
        );
        let ctx = DriverContext {
            instance: inst,
            env,
            profile_root: profile.root,
            cwd: Some(ws),
            mcp_servers: Vec::new(),
            agent_pids: tamma_core::agent_pids::AgentPidRegistry::new(),
            sandbox_write_roots: Vec::new(),
            read_roots: Vec::new(),
            dial: None,
        };
        let (_dir, written_file) = write(&ctx, std::slice::from_ref(&home)).unwrap();
        let written = std::fs::read_to_string(&written_file).unwrap();
        assert!(written.contains("Ada Lovelace"), "{written}");
        assert!(written.contains("ada@example.invalid"), "{written}");
    }

    #[test]
    fn write_refuses_when_global_gitconfig_cannot_be_read() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        // Malformed .gitconfig causes `git config --global --includes -z --list` to exit non-zero.
        std::fs::write(home.join(".gitconfig"), "[user\n\tname = broken\n").unwrap();

        let layout = crate::profiles::ProfileLayout::new(tmp.path().join("providers")).unwrap();
        let mut reg = crate::registry::Registry::default();
        let inst = reg
            .create(
                crate::registry::InstanceSpec {
                    account_home: crate::registry::AccountHome::System,
                    instance_id: "codex".into(),
                    driver: "codex".into(),
                    ..crate::registry::InstanceSpec::default()
                },
                1,
            )
            .unwrap()
            .clone();
        let profile = layout.ensure(&inst.instance_id, &inst.driver).unwrap();
        let path_env = std::env::var("PATH").unwrap_or_default();
        let env = crate::launch_env::LaunchEnv::build(
            &inst,
            &profile,
            &[("PATH".into(), path_env)],
            None,
        );
        let ctx = DriverContext {
            instance: inst,
            env,
            profile_root: profile.root,
            cwd: Some(ws),
            mcp_servers: Vec::new(),
            agent_pids: tamma_core::agent_pids::AgentPidRegistry::new(),
            sandbox_write_roots: Vec::new(),
            read_roots: Vec::new(),
            dial: None,
        };
        let err = write(&ctx, std::slice::from_ref(&home)).unwrap_err();
        assert!(
            err.message
                .contains("Tamma did not start Codex: it can't read your Git settings"),
            "unexpected error: {err:?}"
        );
    }
}
