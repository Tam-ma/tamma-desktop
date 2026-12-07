//! Whether a tool call may have changed something outside the turn's worktree that another
//! account could change again (#525): a push, a pull request or issue opened or edited, a
//! publish or deploy, a request that sends data, a remote shell.
//!
//! An account that stops partway hands its task to the next account in the same worktree,
//! which is safe for reads and for edits in the worktree: the next account inspects them and
//! continues. A call that reached outside cannot be inspected there and may not be safe to
//! repeat (a second pull request, a second post), so such an attempt is never handed over;
//! a person reconciles it.
//!
//! The judgement is lexical and errs towards "outside": a command it cannot read, or a
//! program known to publish whose subcommand it does not know, counts. Reading from outside
//! (`git fetch`, `gh pr view`, a plain `curl` GET) does not.

/// Whether a tool call with this input may have changed something outside the worktree.
/// Only commands are judged (an input with a `command` or `cmd`): file tools stay in the
/// worktree.
pub fn reaches_outside(input: &serde_json::Value) -> bool {
    let command = ["command", "cmd"].iter().find_map(|k| match &input[*k] {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Array(parts) => Some(
            parts
                .iter()
                .map(|p| match p {
                    serde_json::Value::String(s) => quote(s),
                    other => other.to_string(),
                })
                .collect::<Vec<_>>()
                .join(" "),
        ),
        _ => None,
    });
    command.is_some_and(|c| command_reaches_outside(&c, 0))
}

/// An argv part joined back into a command line, quoted when it holds a space.
fn quote(s: &str) -> String {
    if s.chars().any(char::is_whitespace) {
        format!("'{}'", s.replace('\'', r"'\''"))
    } else {
        s.to_owned()
    }
}

/// How deep `sh -c '…'` nesting is read before the command counts as outside.
const MAX_DEPTH: usize = 4;

fn command_reaches_outside(command: &str, depth: usize) -> bool {
    if depth > MAX_DEPTH {
        return true;
    }
    let Some(segments) = segments(command) else {
        // Unbalanced quotes: Tamma cannot read it.
        return true;
    };
    segments
        .iter()
        .any(|words| segment_reaches_outside(words, depth))
}

/// The command's simple commands, each as its words (quotes removed). Operators (`&&`, `||`,
/// `;`, `|`, `&`, newlines, parentheses, `$(`, backticks) separate them. `None` when a quote
/// is left open.
fn segments(command: &str) -> Option<Vec<Vec<String>>> {
    let mut out: Vec<Vec<String>> = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = command.chars().peekable();
    let end_word = |words: &mut Vec<String>, word: &mut String, in_word: &mut bool| {
        if *in_word {
            words.push(std::mem::take(word));
            *in_word = false;
        }
    };
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '\'' => break,
                        ch => word.push(ch),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => {
                            if let Some(ch) = chars.next() {
                                word.push(ch);
                            }
                        }
                        ch => word.push(ch),
                    }
                }
            }
            '\\' => {
                in_word = true;
                if let Some(ch) = chars.next() {
                    if ch != '\n' {
                        word.push(ch);
                    }
                }
            }
            ';' | '&' | '|' | '\n' | '(' | ')' | '`' => {
                end_word(&mut words, &mut word, &mut in_word);
                if !words.is_empty() {
                    out.push(std::mem::take(&mut words));
                }
            }
            '$' if chars.peek() == Some(&'(') => {
                chars.next();
                end_word(&mut words, &mut word, &mut in_word);
                if !words.is_empty() {
                    out.push(std::mem::take(&mut words));
                }
            }
            c if c.is_whitespace() => end_word(&mut words, &mut word, &mut in_word),
            c => {
                in_word = true;
                word.push(c);
            }
        }
    }
    end_word(&mut words, &mut word, &mut in_word);
    if !words.is_empty() {
        out.push(words);
    }
    Some(out)
}

/// Words that run the next word as the program (`sudo git push`, `env X=1 npm publish`).
const WRAPPERS: &[&str] = &[
    "sudo",
    "env",
    "command",
    "exec",
    "time",
    "nohup",
    "nice",
    "timeout",
    "xargs",
    "doas",
    "stdbuf",
    "caffeinate",
];
/// Wrapper options that take the next word as their value (`sudo -u deploy`, `nice -n 5`,
/// `timeout -k 5 30`, `env -u NAME`).
const WRAPPER_VALUE_OPTIONS: &[&str] = &[
    "-u", "-g", "-n", "-k", "-s", "-p", "-C", "-U", "-r", "-t", "-h", "-S", "-D", "-P", "-L",
];
const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "fish"];

fn program_name(word: &str) -> String {
    let base = word.rsplit(['/', '\\']).next().unwrap_or(word);
    base.trim_end_matches(".exe").to_ascii_lowercase()
}

fn segment_reaches_outside(words: &[String], depth: usize) -> bool {
    let mut i = 0;
    // Leading assignments and wrappers with their options.
    while i < words.len() {
        let w = &words[i];
        let is_assignment = w.split_once('=').is_some_and(|(name, _)| {
            !name.is_empty() && name.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
        });
        if is_assignment {
            i += 1;
            continue;
        }
        let name = program_name(w);
        if WRAPPERS.contains(&name.as_str()) {
            i += 1;
            // `timeout 30 cmd`, `nice -n 5 cmd`, `sudo -u x cmd`: skip options and their values.
            while i < words.len()
                && (words[i].starts_with('-') || words[i].chars().all(|c| c.is_ascii_digit()))
            {
                if WRAPPER_VALUE_OPTIONS.contains(&words[i].as_str()) {
                    i += 1;
                }
                i += 1;
            }
            continue;
        }
        break;
    }
    let Some(program) = words.get(i).map(|w| program_name(w)) else {
        return false;
    };
    let args = &words[i + 1..];
    if SHELLS.contains(&program.as_str()) {
        // `bash -lc 'git push'`: the script is the word after the option holding `c`.
        let script = args
            .iter()
            .position(|a| a.starts_with('-') && !a.starts_with("--") && a.contains('c'))
            .and_then(|p| args.get(p + 1));
        return script.is_some_and(|s| command_reaches_outside(s, depth + 1));
    }
    if program == "eval" {
        return command_reaches_outside(&args.join(" "), depth + 1);
    }
    let positional: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .filter(|a| !a.starts_with('-'))
        .collect();
    let first = positional.first().copied().unwrap_or("");
    let has = |names: &[&str]| args.iter().any(|a| names.contains(&a.as_str()));
    let has_prefix = |prefixes: &[&str]| {
        args.iter()
            .any(|a| prefixes.iter().any(|p| a.starts_with(p)))
    };
    match program.as_str() {
        "git" => git_reaches_outside(args),
        "gh" => gh_reaches_outside(args),
        "glab" | "hub" | "tea" => !matches!(
            positional.get(1).copied().unwrap_or(first),
            "view" | "list" | "ls" | "status" | "diff" | "checkout" | "clone" | "browse" | ""
        ),
        "curl" => curl_sends(args),
        "wget" => {
            has_prefix(&["--post-data", "--post-file", "--body-data", "--body-file"])
                || args
                    .windows(2)
                    .any(|w| w[0] == "--method" && !w[1].eq_ignore_ascii_case("get"))
                || (has_prefix(&["--method="]) && !has(&["--method=GET", "--method=get"]))
        }
        "http" | "https" | "xh" | "xhs" => positional.first().is_some_and(|m| {
            matches!(
                m.to_ascii_uppercase().as_str(),
                "POST" | "PUT" | "PATCH" | "DELETE"
            )
        }),
        "npm" | "pnpm" | "yarn" | "bun" => matches!(
            first,
            "publish" | "unpublish" | "deprecate" | "dist-tag" | "owner" | "access" | "team"
        ),
        "cargo" => matches!(first, "publish" | "yank" | "owner"),
        "twine" | "flit" => matches!(first, "upload" | "publish"),
        "poetry" | "uv" | "hatch" | "pdm" => first == "publish",
        "gem" => matches!(first, "push" | "yank" | "owner"),
        "docker" | "podman" | "nerdctl" => {
            first == "push"
                || (first == "buildx" && has(&["--push"]))
                || (first == "manifest" && positional.get(1) == Some(&"push"))
        }
        "kubectl" | "oc" => matches!(
            first,
            "apply"
                | "create"
                | "delete"
                | "patch"
                | "replace"
                | "scale"
                | "rollout"
                | "set"
                | "edit"
                | "label"
                | "annotate"
                | "expose"
                | "run"
                | "exec"
                | "cordon"
                | "drain"
                | "taint"
                | "autoscale"
                | "cp"
        ),
        "helm" => matches!(
            first,
            "install" | "upgrade" | "uninstall" | "delete" | "rollback" | "push"
        ),
        "terraform" | "tofu" | "terragrunt" => {
            matches!(first, "apply" | "destroy" | "import" | "taint" | "untaint")
                || (first == "state"
                    && positional
                        .get(1)
                        .is_some_and(|s| *s != "list" && *s != "show"))
        }
        "pulumi" => matches!(first, "up" | "destroy" | "import" | "refresh" | "cancel"),
        "aws" | "gcloud" | "az" | "gsutil" | "doctl" | "linode-cli" => {
            !positional.iter().all(|w| {
                !w.contains("create")
                    && !w.contains("delete")
                    && !w.starts_with("put")
                    && !w.starts_with("update")
                    && !w.starts_with("deploy")
                    && !w.starts_with("set")
                    && !w.starts_with("remove")
                    && !w.starts_with("start")
                    && !w.starts_with("stop")
                    && !w.starts_with("terminate")
                    && !w.starts_with("invoke")
                    && !w.starts_with("publish")
                    && !w.starts_with("send")
                    && !w.starts_with("attach")
                    && !w.starts_with("detach")
                    && !w.starts_with("modify")
                    && !w.starts_with("run")
                    && !matches!(*w, "cp" | "mv" | "rm" | "sync" | "rb" | "mb")
            })
        }
        "vercel" | "now" => !matches!(
            first,
            "ls" | "list"
                | "inspect"
                | "logs"
                | "whoami"
                | "login"
                | "dev"
                | "build"
                | "pull"
                | "help"
        ),
        "netlify" => matches!(
            first,
            "deploy" | "env:set" | "env:unset" | "sites:create" | "sites:delete"
        ),
        "wrangler" => {
            matches!(first, "deploy" | "publish" | "delete" | "rollback")
                || ((first.starts_with("kv")
                    || first.starts_with("r2")
                    || first.starts_with("d1")
                    || first == "secret"
                    || first == "queues")
                    && positional.iter().any(|w| {
                        matches!(
                            *w,
                            "put" | "delete" | "create" | "execute" | "bulk" | "migrations"
                        )
                    }))
        }
        "fly" | "flyctl" => {
            matches!(
                first,
                "deploy"
                    | "launch"
                    | "destroy"
                    | "secrets"
                    | "scale"
                    | "apps"
                    | "machine"
                    | "volumes"
            ) && !positional
                .iter()
                .any(|w| matches!(*w, "list" | "ls" | "show" | "status"))
        }
        "firebase" => {
            first.starts_with("deploy") || first.contains(":delete") || first.contains(":set")
        }
        "heroku" => {
            !matches!(
                first,
                "logs" | "ps" | "info" | "apps" | "config" | "login" | "auth:whoami" | ""
            ) || (first == "config"
                && positional
                    .get(1)
                    .is_some_and(|w| w.starts_with("set") || w.starts_with("unset")))
        }
        "railway" => matches!(first, "up" | "deploy" | "down" | "delete" | "variables"),
        "supabase" => {
            (first == "db"
                && positional
                    .get(1)
                    .is_some_and(|w| matches!(*w, "push" | "reset")))
                || (first == "functions" && positional.get(1) == Some(&"deploy"))
                || first == "secrets"
        }
        "prisma" => {
            (first == "migrate" && positional.get(1) == Some(&"deploy"))
                || (first == "db" && positional.get(1) == Some(&"push"))
        }
        "ssh" | "scp" | "sftp" | "mosh" | "telnet" | "ftp" | "lftp" | "sshpass" => true,
        "rsync" => positional
            .iter()
            .any(|w| w.contains(':') && !w.starts_with('/') && !w.starts_with('.')),
        "sendmail" | "mail" | "mailx" | "mutt" | "msmtp" => true,
        "nc" | "ncat" | "socat" => true,
        _ => false,
    }
}

/// Global options of `git` that take a value in the next word.
const GIT_VALUE_OPTIONS: &[&str] = &["-C", "-c", "--git-dir", "--work-tree", "--namespace"];

fn git_reaches_outside(args: &[String]) -> bool {
    let mut i = 0;
    while i < args.len() && args[i].starts_with('-') {
        if GIT_VALUE_OPTIONS.contains(&args[i].as_str()) {
            i += 1;
        }
        i += 1;
    }
    let Some(sub) = args.get(i) else {
        return false;
    };
    let rest = &args[i + 1..];
    match sub.as_str() {
        "push" | "send-email" | "request-pull" => true,
        "svn" => rest.first().is_some_and(|w| w == "dcommit"),
        "lfs" => rest.first().is_some_and(|w| w == "push"),
        "remote" => false,
        _ => false,
    }
}

/// `gh` groups whose actions only read.
const GH_READS: &[&str] = &[
    "view", "list", "ls", "status", "diff", "checks", "checkout", "clone", "download", "watch",
    "browse", "search", "help", "--help", "-h", "",
];

fn gh_reaches_outside(args: &[String]) -> bool {
    let positional: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .filter(|a| !a.starts_with('-'))
        .collect();
    let group = positional.first().copied().unwrap_or("");
    let action = positional.get(1).copied().unwrap_or("");
    match group {
        "" | "auth" | "config" | "help" | "version" | "completion" | "search" | "browse"
        | "status" | "alias" | "extension" | "ext" => false,
        "api" => {
            let method = args.windows(2).find_map(|w| {
                (w[0] == "-X" || w[0] == "--method").then(|| w[1].to_ascii_uppercase())
            });
            let attached = args.iter().find_map(|a| {
                a.strip_prefix("--method=")
                    .or_else(|| a.strip_prefix("-X").filter(|m| !m.is_empty()))
                    .map(str::to_ascii_uppercase)
            });
            let sends_fields = args.iter().any(|a| {
                matches!(
                    a.as_str(),
                    "-f" | "-F" | "--field" | "--raw-field" | "--input"
                ) || a.starts_with("--field=")
                    || a.starts_with("--raw-field=")
                    || a.starts_with("--input=")
            });
            match method.or(attached) {
                Some(m) => m != "GET" && m != "HEAD",
                None => sends_fields,
            }
        }
        // `gh repo clone`, `gh run view`, `gh pr diff`…
        _ => !GH_READS.contains(&action),
    }
}

fn curl_sends(args: &[String]) -> bool {
    let mut iter = args.iter().peekable();
    while let Some(a) = iter.next() {
        let a = a.as_str();
        if matches!(a, "-X" | "--request") {
            if let Some(m) = iter.next() {
                if !m.eq_ignore_ascii_case("get") && !m.eq_ignore_ascii_case("head") {
                    return true;
                }
            }
            continue;
        }
        if let Some(m) = a
            .strip_prefix("--request=")
            .or_else(|| a.strip_prefix("-X"))
        {
            if !m.is_empty() && !m.eq_ignore_ascii_case("get") && !m.eq_ignore_ascii_case("head") {
                return true;
            }
            continue;
        }
        if a.starts_with("--data")
            || a.starts_with("--form")
            || a.starts_with("--json")
            || a.starts_with("--upload-file")
            || a == "-T"
            || a == "-F"
            || a == "-d"
            || (a.starts_with("-d") && !a.starts_with("--"))
            || (a.starts_with("-F") && !a.starts_with("--"))
        {
            return true;
        }
        // Short options together (`-sSd`, `-fsSLX`): any of d, F, T, X sends.
        if a.starts_with('-') && !a.starts_with("--") && a.len() > 2 {
            let flags = &a[1..];
            if flags.chars().all(|c| c.is_ascii_alphabetic())
                && flags.chars().any(|c| matches!(c, 'd' | 'F' | 'T' | 'X'))
            {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn outside(command: &str) -> bool {
        reaches_outside(&json!({ "command": command }))
    }

    #[test]
    fn calls_that_change_something_outside_count() {
        let mut wrong = Vec::new();
        for c in [
            "git push",
            "git push origin HEAD:main --force-with-lease",
            "git -C repo push",
            "git -c core.x=1 push",
            "cd repo && git add . && git commit -m x && git push -u origin step",
            "sudo -u deploy git push",
            "GIT_SSH_COMMAND=ssh git push",
            "bash -lc 'git push origin main'",
            "sh -c \"npm publish\"",
            "echo $(git push)",
            "gh pr create --fill",
            "gh pr merge 9 --squash",
            "gh pr comment 9 --body hi",
            "gh issue close 3",
            "gh release create v1",
            "gh api -X POST repos/o/r/issues",
            "gh api --method=DELETE repos/o/r",
            "gh api repos/o/r/issues -f title=x",
            "gh workflow run ci.yml",
            "curl -X POST https://x.test",
            "curl -XPUT https://x.test",
            "curl --request=DELETE https://x.test",
            "curl -d a=1 https://x.test",
            "curl -sSd @body.json https://x.test",
            "curl --json '{}' https://x.test",
            "curl -F f=@a https://x.test",
            "wget --post-data=a https://x.test",
            "http POST https://x.test a=1",
            "npm publish",
            "pnpm publish --access public",
            "cargo publish -p x",
            "twine upload dist/*",
            "docker push img",
            "docker buildx build --push .",
            "kubectl apply -f k.yaml",
            "helm upgrade x chart",
            "terraform apply -auto-approve",
            "aws s3 cp a s3://b/a",
            "gcloud run deploy svc",
            "vercel --prod",
            "wrangler deploy",
            "fly deploy",
            "firebase deploy",
            "ssh host 'rm -rf /tmp/x'",
            "scp a host:b",
            "rsync -a dist/ host:/srv",
            "nc host 25",
            "git push 'unterminated",
        ] {
            if !outside(c) {
                wrong.push(c);
            }
        }
        assert!(wrong.is_empty(), "not counted as outside: {wrong:#?}");
        assert!(reaches_outside(
            &json!({"command": ["bash", "-lc", "git push origin main"]})
        ));
        assert!(reaches_outside(&json!({"cmd": "git push"})));
    }

    #[test]
    fn reads_and_worktree_work_do_not_count() {
        let mut wrong = Vec::new();
        for c in [
            "cargo test",
            "git status",
            "git diff --stat",
            "git add -A && git commit -m wip",
            "git fetch origin",
            "git pull --ff-only",
            "git log --oneline | head -5",
            "git remote -v",
            "git checkout -b step-2",
            "gh pr view 9 --json state",
            "gh pr diff 9",
            "gh pr checks 9",
            "gh run view 1 --log",
            "gh issue list",
            "gh api repos/o/r/pulls",
            "gh api -X GET repos/o/r",
            "gh auth status",
            "curl -sS https://example.com/health",
            "curl -fsSL https://x.test -o out",
            "wget https://x.test/file",
            "npm install",
            "npm run build",
            "pnpm test",
            "cargo build --release",
            "docker build -t img .",
            "kubectl get pods",
            "terraform plan",
            "aws s3 ls",
            "rsync -a src/ dst/",
            "echo 'git push is not run here'",
            "grep -r 'git push' docs",
            "ls -la",
        ] {
            if outside(c) {
                wrong.push(c);
            }
        }
        assert!(wrong.is_empty(), "counted as outside: {wrong:#?}");
        assert!(!reaches_outside(&json!({"file_path": "a.rs"})));
    }
}
