//! Whether a shell command changes Tamma's own governance: its dial, decisions, policy,
//! config, inbox answers, device approvals (`tamma dial 100`, `tammad`, the daemon socket, any
//! path, alias or wrapper form). Such a command always asks, at every dial. Pure text: shared by
//! the desktop's approval policy and `tamma-shell-reader`.

use crate::matrix::InheritedEnv;

/// Whether `token` names a Tamma program (`tamma`, `tammad`, `tamma-*`), by path or not, with
/// or without a Windows or script suffix.
pub fn is_tamma_binary(token: &str) -> bool {
    let trimmed = token.trim_matches(|c| c == '\'' || c == '"');
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    let lower = base.to_ascii_lowercase();
    let stem = lower
        .strip_suffix(".exe")
        .or_else(|| lower.strip_suffix(".cmd"))
        .or_else(|| lower.strip_suffix(".bat"))
        .or_else(|| lower.strip_suffix(".sh"))
        .unwrap_or(&lower);
    stem == "tamma" || stem == "tammad" || stem.starts_with("tamma-") || stem.starts_with("tammad-")
}

/// Whether shell word `word` assigns a variable (`NAME=value`).
pub fn is_env_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Checks whether tokenized argv for one simple command invokes a Tamma governance/policy action.
fn argv_is_governance(words: &[String], env: &InheritedEnv) -> bool {
    if words.is_empty() {
        return false;
    }
    // Check alias definitions referencing tamma (e.g. `alias td=tamma`).
    if words[0].eq_ignore_ascii_case("alias")
        && words
            .iter()
            .skip(1)
            .any(|w| w.to_ascii_lowercase().contains("tamma"))
    {
        return true;
    }

    // Peel leading env assignments and common command-prefix wrappers.
    let mut i = 0;
    while i < words.len() {
        let w = words[i].as_str();
        if is_env_assignment(w) {
            i += 1;
            continue;
        }
        let base = w.rsplit(['/', '\\']).next().unwrap_or(w);
        let lower = base.to_ascii_lowercase();
        let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
        match stem {
            "env" | "command" | "exec" | "nohup" | "nice" | "time" | "sudo" | "doas" | "xargs" => {
                i += 1;
                while i < words.len() && (words[i].starts_with('-') || is_env_assignment(&words[i]))
                {
                    // Skip flag value for `-u`, `-C`, `-n`, `-S` etc. when separate.
                    let flag = words[i].as_str();
                    i += 1;
                    if matches!(flag, "-u" | "-C" | "-n" | "-p" | "-P" | "-I") && i < words.len() {
                        i += 1;
                    }
                }
            }
            "timeout" => {
                i += 1;
                while i < words.len() && words[i].starts_with('-') {
                    i += 1;
                }
                // Skip duration operand.
                if i < words.len() {
                    i += 1;
                }
            }
            // Shell wrappers: recursively inspect the `-c` / `/c` command string.
            "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish" | "cmd" | "powershell" | "pwsh" => {
                for j in (i + 1)..words.len() {
                    let arg = words[j].to_ascii_lowercase();
                    if matches!(arg.as_str(), "-c" | "/c" | "-lc" | "-command" | "--command") {
                        if let Some(script) = words.get(j + 1) {
                            if is_governance_command(script, env) {
                                return true;
                            }
                        }
                    }
                }
                return false;
            }
            _ => break,
        }
    }

    let Some(prog) = words.get(i) else {
        return false;
    };
    if !is_tamma_binary(prog) {
        return false;
    }
    let base = prog.rsplit(['/', '\\']).next().unwrap_or(prog);
    let lower_prog = base.to_ascii_lowercase();
    if lower_prog == "tammad"
        || lower_prog.starts_with("tammad.")
        || lower_prog.starts_with("tammad-")
    {
        return true;
    }

    // Walk past global `tamma` flags (`--home DIR`, `--home=DIR`, `--json`, `--no-bootstrap`).
    let mut sub = i + 1;
    while sub < words.len() {
        let w = words[sub].as_str();
        if w == "--home" {
            sub += 2;
        } else if w.starts_with('-') {
            sub += 1;
        } else {
            break;
        }
    }
    let Some(cmd) = words.get(sub).map(|s| s.to_ascii_lowercase()) else {
        return false;
    };
    let next = words.get(sub + 1).map(|s| s.to_ascii_lowercase());
    match cmd.as_str() {
        "dial" | "decide" | "policy" | "approve" | "consent" | "remote" | "keys" | "brain"
        | "unattended" => true,
        "decision" => matches!(
            next.as_deref(),
            Some("key" | "keys" | "set" | "clear" | "verify")
        ),
        "ai" => matches!(next.as_deref(), Some("enable" | "disable" | "configure")),
        "config" => matches!(next.as_deref(), Some("set" | "reset")),
        "inbox" => matches!(next.as_deref(), Some("approve" | "reject" | "respond")),
        "devices" => matches!(next.as_deref(), Some("approve")),
        "lawh" => matches!(next.as_deref(), Some("answer")),
        _ => false,
    }
}

/// Returns `true` when a shell command invokes a Tamma governance/policy-mutating command
/// (`tamma dial|decide|policy|config set|approve`, `tamma inbox approve|reject|respond`,
/// `tamma devices approve`, `tamma lawh answer`, `tammad`, or any path/alias/wrapper form).
///
/// Such commands are ALWAYS treated as always-ask and NEVER auto-allowed at any dial.
///
/// A heredoc that is only data (`cat >> f <<'EOF'`, #353) is text written to its target, so its
/// body is not read as commands: the write is decided by the target's own rules. Its body still
/// counts when it spells out a Tamma governance command itself (`tamma dial 100`, `tammad`, the
/// daemon socket). A heredoc a program reads (`python3 - <<EOF`, `cat <<EOF | sh`) is code and
/// is read whole, and a command #320's normalizer cannot read is read as written. `env` is the
/// environment the agent's shell inherits.
pub fn is_governance_command(command: &str, env: &InheritedEnv) -> bool {
    match crate::matrix::shell_without_data_heredocs(command, env) {
        Some(data) => {
            governance_scan(&data.text, true, env)
                || data
                    .bodies
                    .iter()
                    .any(|body| governance_scan(body, false, env))
        }
        None => governance_scan(command, true, env),
    }
}

/// [`is_governance_command`]'s text check. `loose` adds the guesses that can't tell code from
/// prose: dynamic `eval`, encoded PowerShell, and an interpreter named next to a governance word.
fn governance_scan(command: &str, loose: bool, env: &InheritedEnv) -> bool {
    // Split on top-level shell separators (outside quotes) as well as newlines.
    let mut segments = Vec::new();
    let mut start = 0usize;
    let mut quote: Option<u8> = None;
    let bytes = command.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && q == b'"' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
        } else {
            match b {
                b'\'' | b'"' => quote = Some(b),
                b';' | b'|' | b'&' | b'\n' => {
                    segments.push(&command[start..i]);
                    start = i + 1;
                }
                _ => {}
            }
        }
        i += 1;
    }
    segments.push(&command[start..]);

    let mut tamma_vars: Vec<String> = Vec::new();
    for seg in segments {
        let trimmed = seg.trim();
        if trimmed.is_empty() {
            continue;
        }
        let tokens = shlex::split(trimmed)
            .unwrap_or_else(|| trimmed.split_whitespace().map(str::to_owned).collect());

        // Track shell variable assignments pointing at `tamma` (e.g. `T=tamma`,
        // `export T=/usr/local/bin/tamma`, `T=$(which tamma)`) across segments.
        for tok in &tokens {
            if let Some((name, val)) = tok.split_once('=') {
                if !name.is_empty()
                    && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    && (is_tamma_binary(val) || val.to_ascii_lowercase().contains("tamma"))
                {
                    tamma_vars.push(name.to_owned());
                }
            }
        }

        // Substitute tracked `$VAR` / `${VAR}` command references with `tamma`.
        let resolved: Vec<String> = tokens
            .iter()
            .map(|t| {
                let unquoted = t.trim_matches(|c| c == '"' || c == '\'');
                let var_name = unquoted
                    .strip_prefix("${")
                    .and_then(|s| s.strip_suffix('}'))
                    .or_else(|| unquoted.strip_prefix('$'));
                if let Some(name) = var_name {
                    if tamma_vars.iter().any(|v| v == name) {
                        return "tamma".to_owned();
                    }
                }
                t.clone()
            })
            .collect();

        if argv_is_governance(&resolved, env) {
            return true;
        }
        // Fallback for aliases / command substitution like `$(which tamma) dial 100`
        // where the first token isn't literally `tamma`.
        let lower_tokens: Vec<String> = resolved.iter().map(|t| t.to_ascii_lowercase()).collect();
        let mentions_tamma = lower_tokens
            .iter()
            .any(|t| is_tamma_binary(t) || t.contains("tamma"));
        if mentions_tamma {
            let has_gov_verb = lower_tokens.iter().any(|t| {
                matches!(
                    t.as_str(),
                    "dial"
                        | "decide"
                        | "policy"
                        | "approve"
                        | "respond"
                        | "reject"
                        | "consent"
                        | "remote"
                        | "keys"
                        | "brain"
                        | "unattended"
                        | "decisions-key"
                        | "decisions-consent"
                )
            }) || lower_tokens.windows(2).any(|w| {
                (w[0] == "config" && matches!(w[1].as_str(), "set" | "reset"))
                    || (w[0] == "decision" && matches!(w[1].as_str(), "key" | "keys"))
            });
            if has_gov_verb {
                return true;
            }
        }
    }

    // Whole-command defence-in-depth scan covering PowerShell, subshells `(...)`, here-strings
    // `<<<`, process substitution `<(...)`, shell functions, variable indirection, and script
    // interpreters (`python3 -c`, `node -e`, `perl -e`, `ruby -e`, `Invoke-Expression`, etc.).
    let lower_all = command.to_ascii_lowercase();
    if lower_all.contains("daemon.sock") || lower_all.contains("\\pipe\\tamma") {
        return true;
    }
    let words: Vec<&str> = lower_all
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
        .filter(|w| !w.is_empty())
        .collect();
    // Cross-command dynamic evaluation (`eval "$T"`, `eval $cmd`, `Invoke-Expression $x`, `iex $x`):
    // a variable defined in an earlier turn can hide a governance command, so dynamic eval is
    // always-ask regardless of whether `tamma` appears in the current command string.
    let has_dynamic_eval = loose
        && words
            .iter()
            .any(|w| matches!(*w, "eval" | "iex" | "invoke-expression"))
        && (lower_all.contains('$') || lower_all.contains('`'));
    if has_dynamic_eval {
        return true;
    }
    // Obfuscated PowerShell (`-EncodedCommand` / `-enc`) is always-ask.
    let has_pwsh = words
        .iter()
        .any(|w| matches!(*w, "powershell" | "pwsh" | "powershell-exe" | "pwsh-exe"));
    if loose
        && has_pwsh
        && words
            .iter()
            .any(|w| matches!(*w, "-encodedcommand" | "-enc" | "-ec" | "encodedcommand"))
    {
        return true;
    }
    let has_tamma_word = words
        .iter()
        .any(|w| *w == "tamma" || *w == "tammad" || *w == "tamma-cli");
    let has_interpreter = loose
        && words.iter().any(|w| {
            matches!(
                *w,
                "python"
                    | "python3"
                    | "py"
                    | "node"
                    | "perl"
                    | "ruby"
                    | "php"
                    | "pwsh"
                    | "powershell"
                    | "cmd"
                    | "start-process"
                    | "invoke-expression"
                    | "iex"
                    | "eval"
            )
        });
    let has_gov_keyword = words.iter().any(|w| is_gov_keyword(w));
    // Next to an interpreter, only a word that could be a command-line argument counts: a name
    // read as a member (`Object.keys(p)`, `d.keys()`, `cfg.config`) is the code's own, not a
    // word it passes to `tamma` (gridcalc v0.1.54: `node -e '… Object.keys(f.cells) …'` and a
    // `python3` heredoc's `Object.keys(pkg.scripts)` asked as `governance.change`). A governance
    // word spelled as a string or an argument (`['tamma', 'keys']`, `tamma keys`) still counts.
    let has_gov_argument = argument_words(&lower_all).any(is_gov_keyword);
    (has_tamma_word && has_gov_keyword) || (has_interpreter && has_gov_argument)
}

/// The words of `lower` (split as [`governance_scan`] splits them) that are not a member name:
/// a word right after a `.` that follows a name (`x.keys`, `a().config`) is left out.
fn argument_words(lower: &str) -> impl Iterator<Item = &str> {
    let word_char = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    let bytes = lower.as_bytes();
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in lower
        .char_indices()
        .chain(std::iter::once((lower.len(), ' ')))
    {
        if word_char(c) {
            start.get_or_insert(i);
            continue;
        }
        let Some(s) = start.take() else { continue };
        let member = s >= 2
            && bytes[s - 1] == b'.'
            && (bytes[s - 2].is_ascii_alphanumeric() || matches!(bytes[s - 2], b'_' | b')' | b']'));
        // A segment of a path (`config/git`, `a/config`) names a folder or file, not a word
        // passed to `tamma` (gridcalc v0.1.54 ask 59, `node --test … | grep -v 'config/git'`).
        let path_part = (s > 0 && bytes[s - 1] == b'/') || bytes.get(i) == Some(&b'/');
        if !member && !path_part {
            out.push(&lower[s..i]);
        }
    }
    out.into_iter()
}

/// A word that names a governance verb or object.
fn is_gov_keyword(w: &str) -> bool {
    matches!(
        w,
        "dial"
            | "decide"
            | "decision"
            | "policy"
            | "approve"
            | "respond"
            | "reject"
            | "consent"
            | "autonomy"
            | "config"
            | "remote"
            | "keys"
            | "brain"
            | "unattended"
            | "decisions-key"
            | "decisions-consent"
    )
}
