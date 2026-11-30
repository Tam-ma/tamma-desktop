//! Narrow approval rules for a daemon-owned project turn.
use crate::driver::ApprovalRequest;
use serde::{Deserialize, Serialize};
use std::path::{Component, Path};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadPolicy {
    pub dial: u8,
    #[serde(default)]
    pub worktree_edits: bool,
    pub commands: Vec<Vec<String>>,
}

impl ReadPolicy {
    pub(crate) fn allows(&self, root: Option<&Path>, req: &ApprovalRequest) -> bool {
        if self.dial < 75 {
            return false;
        }
        let Some(root) = root.and_then(|p| tamma_core::paths::canonicalize(p).ok()) else {
            return false;
        };
        let cwd = match req.input.get("cwd") {
            None => root.clone(),
            Some(v) => {
                let Some(dir) = v
                    .as_str()
                    .and_then(|s| scoped_path(&root, &root, s))
                    .filter(|dir| dir.is_dir())
                else {
                    return false;
                };
                dir
            }
        };
        match req.tool_name.as_str() {
            "Edit" | "Write" | "MultiEdit" if self.worktree_edits => req.input["file_path"]
                .as_str()
                .is_some_and(|p| writable(&root, &cwd, p)),
            "apply_patch" if self.worktree_edits && req.input["grantRoot"].is_null() => {
                req.input["changes"].as_array().is_some_and(|changes| {
                    !changes.is_empty()
                        && changes.iter().all(|change| {
                            let valid = |p: &serde_json::Value| {
                                p.as_str().is_some_and(|path| writable(&root, &cwd, path))
                            };
                            valid(&change["path"])
                                && ["move_path", "movePath"].iter().all(|key| {
                                    let target = &change["kind"][*key];
                                    target.is_null() || valid(target)
                                })
                        })
                })
            }
            "Read" => req.input["file_path"]
                .as_str()
                .is_some_and(|s| contained(&root, &cwd, s)),
            "Bash" | "shell" => {
                let Some(command) = req.input["command"].as_str() else {
                    return false;
                };
                if req
                    .input
                    .get("networkApprovalContext")
                    .is_some_and(|v| !v.is_null())
                    || req
                        .input
                        .get("additionalPermissions")
                        .is_some_and(|v| !v.is_null())
                    || req.input.get("dangerouslyDisableSandbox")
                        == Some(&serde_json::Value::Bool(true))
                {
                    return false;
                }
                command
                    .split("&&")
                    .flat_map(|part| part.split(';'))
                    .flat_map(|part| part.split('|'))
                    .all(|part| {
                        // A deliberately small literal grammar. Shell expansions, redirections,
                        // escapes and control characters require a decision.
                        if !part
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b" ./_-'\"".contains(&b))
                        {
                            return false;
                        }
                        let Some(argv) = shlex::split(part) else {
                            return false;
                        };
                        let words = argv.iter().map(String::as_str).collect::<Vec<_>>();
                        if cwd == root
                            && !words.is_empty()
                            && command == part
                            && self.commands.contains(&argv)
                            && !matches!(
                                words[0],
                                "git"
                                    | "rm"
                                    | "mv"
                                    | "cp"
                                    | "curl"
                                    | "wget"
                                    | "ssh"
                                    | "tee"
                                    | "sh"
                                    | "bash"
                                    | "sudo"
                            )
                            && !words
                                .iter()
                                .any(|w| matches!(*w, "install" | "uninstall" | "--fix"))
                        {
                            return words.iter().all(|word| {
                                let path = cwd.join(word);
                                if word.contains('/') || path.exists() || path.is_symlink() {
                                    contained(&root, &cwd, word)
                                } else {
                                    true
                                }
                            });
                        }
                        read_command(&words, &root, &cwd)
                    })
            }
            _ => false,
        }
    }
}

/// Walk from the canonical root so missing leaves can be created safely. Reject
/// symlinks, including dangling ones, before treating any component as new.
fn writable(root: &Path, cwd: &Path, arg: &str) -> bool {
    let path = cwd.join(arg);
    let Ok(relative) = tamma_core::paths::simplified(&path).strip_prefix(root) else {
        return false;
    };
    if arg.is_empty() || relative.as_os_str().is_empty() {
        return false;
    }
    let mut current = root.to_owned();
    for part in relative.components() {
        let Component::Normal(name) = part else {
            return false;
        };
        let name_text = name.to_string_lossy();
        if name_text
            .trim_end_matches(['.', ' '])
            .eq_ignore_ascii_case(".git")
            || (cfg!(windows)
                && (name_text.contains([':', '~']) || name_text.ends_with(['.', ' '])))
        {
            return false;
        }
        current.push(name);
        match std::fs::symlink_metadata(&current) {
            Ok(meta)
                if !meta.is_symlink()
                    && tamma_core::paths::canonicalize(&current).is_ok_and(|p| p == current) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            _ => return false,
        }
    }
    true
}

fn contained(root: &Path, cwd: &Path, arg: &str) -> bool {
    scoped_path(root, cwd, arg).is_some()
}

fn scoped_path(root: &Path, cwd: &Path, arg: &str) -> Option<std::path::PathBuf> {
    let path = cwd.join(arg);
    if (cfg!(windows) && !tamma_core::paths::simplified(&path).starts_with(root))
        || path.components().any(|c| c == Component::ParentDir)
    {
        return None;
    }
    tamma_core::paths::canonicalize(path)
        .ok()
        .filter(|path| path.starts_with(root))
}

fn read_command(words: &[&str], root: &Path, cwd: &Path) -> bool {
    let Some((&program, args)) = words.split_first() else {
        return false;
    };
    let (args, flags): (&[&str], &[&str]) = match program {
        "cat" => (args, &["-n", "-b"]),
        "ls" => (args, &["-a", "-l", "-la", "-al", "-lh"]),
        "head" | "tail" => {
            let args = match args {
                ["-n", n, rest @ ..] if n.parse::<u32>().is_ok() => rest,
                _ => args,
            };
            (args, &[])
        }
        "find" => {
            let first = args
                .iter()
                .position(|a| a.starts_with('-'))
                .unwrap_or(args.len());
            let mut predicates = args[first..].iter().copied();
            while let Some(flag) = predicates.next() {
                match flag {
                    "-type" if matches!(predicates.next(), Some("f" | "d" | "l")) => {}
                    "-name" if predicates.next().is_some_and(|s| !s.contains('/')) => {}
                    "-maxdepth" if predicates.next().is_some_and(|s| s.parse::<u32>().is_ok()) => {}
                    "-print" => {}
                    _ => return false,
                }
            }
            (&args[..first], &[])
        }
        "rg" if args == ["--files"] => return true,
        "grep" | "rg" => {
            let args = &args[args
                .iter()
                .take_while(|s| matches!(**s, "-n" | "-i" | "-r" | "-rn" | "-l"))
                .count()..];
            let Some((pattern, paths)) = args.split_first() else {
                return false;
            };
            if pattern.starts_with('-') {
                return false;
            }
            (paths, &[])
        }
        "git" => match args {
            ["show" | "log" | "diff", "HEAD"] => return true,
            ["log", "-n", n] if n.parse::<u32>().is_ok() => return true,
            ["status" | "diff" | "log" | "show", rest @ ..] => (
                rest,
                &[
                    "--short",
                    "--stat",
                    "--oneline",
                    "--name-only",
                    "--porcelain",
                    "--cached",
                    "--staged",
                    "--",
                ],
            ),
            _ => return false,
        },
        _ => return false,
    };
    args.iter()
        .all(|a| flags.contains(a) || (!a.starts_with('-') && contained(root, cwd, a)))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn project_tool_decisions() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("sample file"), "data").unwrap();
        std::fs::write(tmp.path().join("outside"), "").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(tmp.path(), root.join("link")).unwrap();
        let mut policy = ReadPolicy {
            dial: 75,
            worktree_edits: false,
            commands: vec![vec!["cargo".into(), "test".into()]],
        };
        let mut req = ApprovalRequest {
            request_id: "1".into(),
            tool_name: "Bash".into(),
            input: json!({}),
            tool_use_id: None,
            suggestions: None,
        };
        for (expected, commands) in [
            (
                true,
                vec![
                    "ls -la",
                    "cat 'sample file'",
                    "rg data . | head -n 2",
                    "grep -n data 'sample file'",
                    "find . -type f",
                    "tail 'sample file'",
                    "git status && git diff; git log --oneline",
                    "git show HEAD",
                    "cargo test",
                ],
            ),
            (
                false,
                vec![
                    "cat ../outside",
                    "ls link/outside",
                    "cat 'sample file' > out",
                    "ls; rm file",
                    "git status && git reset --hard",
                    "cat 'sample file' | tee copy",
                    "ls $(touch marker)",
                    "cargo test --other",
                    "npm install",
                    "curl host",
                    "find . -delete",
                    "find . -exec sh",
                    "rg --pre cmd data .",
                    "git diff --output file",
                    "git status\nls",
                    "ls || ls",
                    "env ls",
                    "git -C / status",
                ],
            ),
        ] {
            for cmd in commands {
                req.input = json!({"command":cmd});
                assert_eq!(policy.allows(Some(&root), &req), expected, "{cmd}");
            }
        }
        req.input = json!({"command":"ls","cwd":tmp.path()});
        assert!(!policy.allows(Some(&root), &req));
        req.tool_name = "Read".into();
        req.input = json!({"file_path":root.join("sample file")});
        assert!(policy.allows(Some(&root), &req));
        for dial in [70, 74] {
            policy.dial = dial;
            assert!(!policy.allows(Some(&root), &req));
        }
        policy.dial = 75;
        req.input = json!({"file_path":tmp.path().join("outside")});
        assert!(!policy.allows(Some(&root), &req));
        req.tool_name = "Write".into();
        req.input = json!({"file_path":root.join("sample file")});
        assert!(!policy.allows(Some(&root), &req));
        policy.worktree_edits = true;
        let canonical = tamma_core::paths::canonicalize(&root).unwrap();
        for dial in [74, 75, 90, 100] {
            policy.dial = dial;
            for tool in ["Write", "Edit", "MultiEdit", "apply_patch"] {
                req.tool_name = tool.into();
                for (path, valid) in [
                    ("sample file", true),
                    ("new/sub/file", true),
                    ("../outside", false),
                    (".git/config", false),
                    ("nested/.GiT/index", false),
                    (tmp.path().to_str().unwrap(), false),
                    (canonical.join("new").to_str().unwrap(), true),
                ] {
                    req.input = if tool == "apply_patch" {
                        json!({"changes":[{"path":"sample file"},{"path":path}]})
                    } else {
                        json!({"file_path":path})
                    };
                    assert_eq!(
                        policy.allows(Some(&root), &req),
                        valid && dial >= 75,
                        "{dial} {tool} {path}"
                    );
                }
            }
        }
        req.tool_name = "apply_patch".into();
        for input in [
            json!({"changes":[]}),
            json!({"changes":[{"path":"ok","kind":{"type":"update","movePath":"../outside"}}]}),
            json!({"grantRoot":"..","changes":[{"path":"ok"}]}),
        ] {
            req.input = input;
            assert!(!policy.allows(Some(&root), &req));
        }
        #[cfg(unix)]
        {
            req.tool_name = "Write".into();
            req.input = json!({"file_path":"link/new"});
            assert!(!policy.allows(Some(&root), &req));
        }
    }
}
