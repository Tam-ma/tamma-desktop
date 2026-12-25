//! Refuses a Codex turn while Codex's own files could let a call through without Tamma.
//!
//! Codex reads rules, hooks and settings from its home folder, the project and the machine. In a
//! Tamma turn Tamma is the one that approves a call, and it cannot switch these off yet. So
//! [`check`] looks before Codex starts, and again once the thread is loaded, and the turn goes to
//! the next model instead ([`ReasonCode::OwnToolSettings`]).
//!
//! A hook of the person or the project counts only when Codex may run it: since 0.129 Codex keeps
//! what the person approved in the person's own settings and skips every other hook. Tamma never
//! writes there.
//!
//! Only reads; the message names the file and the kind of entry, never contents or a full path.

use std::io::ErrorKind as IoKind;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::driver::{DriverContext, ErrorKind, ProviderError, ReasonCode};

/// Whose files these are, as the message says it.
const PERSON: &str = "your Codex";
const PROJECT: &str = "this project's Codex";
const MACHINE: &str = "this computer's Codex";

fn refuse(message: String) -> ProviderError {
    ProviderError::new(ErrorKind::Unsupported, message).with_code(ReasonCode::OwnToolSettings)
}

/// Where a message goes on to what the person can do.
const WHAT_TO_DO: &str = " A full fix is coming.";

/// `message` up to [`WHAT_TO_DO`]: why the tool was not started, for a turn another model took.
pub(crate) fn reason_only(message: &str) -> &str {
    message
        .split_once(WHAT_TO_DO)
        .map_or(message, |(why, _)| why)
}

fn found(whose: &str, file: &str, kind: &str) -> ProviderError {
    refuse(format!(
        "Tamma did not start Codex: {whose} {file} has {kind}, and Tamma can't keep that from allowing calls yet.{WHAT_TO_DO} Until then, remove the entry or use another tool."
    ))
}

fn unreadable(whose: &str, file: &str) -> ProviderError {
    refuse(format!(
        "Tamma did not start Codex: it can't read or understand {whose} {file}, so it can't tell what that allows.{WHAT_TO_DO} Until then, correct the file or use another tool."
    ))
}

/// The Codex home folder of a turn (`CODEX_HOME`, else `.codex` in the person's home folder).
pub(super) fn codex_home(ctx: &DriverContext) -> Option<PathBuf> {
    let var = |name: &str| ctx.env.get(name).filter(|v| !v.is_empty());
    var("CODEX_HOME").map(PathBuf::from).or_else(|| {
        // As Codex finds it on each system.
        let names: [&str; 2] = if cfg!(windows) {
            ["USERPROFILE", "HOME"]
        } else {
            ["HOME", "USERPROFILE"]
        };
        names
            .iter()
            .find_map(|n| var(n))
            .map(|h| Path::new(h).join(".codex"))
    })
}

/// Codex's machine-wide settings folder.
pub(super) fn machine_folder() -> PathBuf {
    if cfg!(windows) {
        std::env::var_os("ProgramData")
            .map_or_else(|| PathBuf::from(r"C:\ProgramData"), PathBuf::from)
            .join("OpenAI")
            .join("Codex")
    } else {
        PathBuf::from("/etc/codex")
    }
}

/// The text of `dir/file`; `None` when there is no such file.
fn read(dir: &Path, whose: &str, file: &str) -> Result<Option<String>, ProviderError> {
    match std::fs::read_to_string(dir.join(file)) {
        Ok(text) => Ok(Some(text)),
        Err(e) if matches!(e.kind(), IoKind::NotFound | IoKind::NotADirectory) => Ok(None),
        Err(_) => Err(unreadable(whose, file)),
    }
}

fn read_toml(dir: &Path, whose: &str, file: &str) -> Result<toml::Table, ProviderError> {
    read(dir, whose, file)?
        .unwrap_or_default()
        .parse()
        .map_err(|_| unreadable(whose, file))
}

/// `sub/<name>.<ext>` for each such file, in order.
fn files_in(dir: &Path, whose: &str, sub: &str, ext: &str) -> Result<Vec<String>, ProviderError> {
    let entries = match std::fs::read_dir(dir.join(sub)) {
        Ok(e) => e,
        Err(e) if matches!(e.kind(), IoKind::NotFound | IoKind::NotADirectory) => {
            return Ok(Vec::new())
        }
        Err(_) => return Err(unreadable(whose, &format!("{sub} folder"))),
    };
    let mut out = Vec::new();
    for entry in entries {
        let name = entry
            .map_err(|_| unreadable(whose, &format!("{sub} folder")))?
            .file_name();
        // A folder with such a name is no file Codex loads.
        if Path::new(&name).extension() == Some(ext.as_ref()) && !dir.join(sub).join(&name).is_dir()
        {
            let name = name
                .to_str()
                .ok_or_else(|| unreadable(whose, &format!("{sub} folder")))?;
            out.push(format!("{sub}/{name}"));
        }
    }
    out.sort();
    Ok(out)
}

/// Whether anything is set in `v`.
fn is_set(v: &toml::Value) -> bool {
    match v {
        toml::Value::Table(t) => t.values().any(is_set),
        toml::Value::Array(a) => !a.is_empty(),
        _ => true,
    }
}

/// Whether `test` holds for a setting anywhere in `table`.
fn any_setting(table: &toml::Table, test: &dyn Fn(&str, &toml::Value) -> bool) -> bool {
    fn inside(v: &toml::Value, test: &dyn Fn(&str, &toml::Value) -> bool) -> bool {
        match v {
            toml::Value::Table(t) => any_setting(t, test),
            toml::Value::Array(a) => a.iter().any(|v| inside(v, test)),
            _ => false,
        }
    }
    table.iter().any(|(k, v)| test(k, v) || inside(v, test))
}

/// The hooks Codex skips unless the person approved them, and what Codex noted as approved.
#[derive(Default)]
struct Hooks {
    /// Each file with a hook, whose it is and its name.
    files: Vec<(PathBuf, String, String)>,
    /// `<file>:<event>:<group>:<number>` of each hook with a note of its approval.
    approved: Vec<String>,
}

impl Hooks {
    /// A hook in `dir/file`. Codex runs the machine's without asking, and an agent role's or a
    /// profile's is not looked at closer.
    fn add(&mut self, dir: &Path, whose: &str, file: &str) -> Result<(), ProviderError> {
        if whose == MACHINE || !["hooks.json", "config.toml"].contains(&file) {
            return Err(found(whose, file, "a hook"));
        }
        self.files
            .push((dir.join(file), whose.to_owned(), file.to_owned()));
        Ok(())
    }

    /// Refuses for a file with any approval noted, also one for a hook that changed since. With
    /// `unasked`, this Codex may run hooks nobody approved.
    fn check(&self, unasked: bool) -> Result<(), ProviderError> {
        for (path, whose, file) in &self.files {
            let approved = self.approved.iter().any(|key| {
                key.trim()
                    .rsplitn(4, ':')
                    .nth(3)
                    // Not written as Tamma knows it: it could be for this file.
                    .is_none_or(|of| real(Path::new(of)) == real(path))
            });
            if approved {
                return Err(found(whose, file, "a hook you approved in Codex"));
            }
            if unasked {
                let kind = "a hook this Codex may run without your approval";
                return Err(found(whose, file, kind));
            }
        }
        Ok(())
    }
}

/// Whether the Codex that answered `initialize` with `agent` runs only hooks the person approved:
/// 0.129 and later. `false` when it does not say which version it is.
pub(super) fn asks_about_hooks(agent: &Value) -> bool {
    // `name/1.2.3 (…)` or `name/1.2.3-alpha.4 (…)`.
    let version = agent["userAgent"].as_str().and_then(|text| {
        let word = text.split(['/', ' ']).nth(1)?;
        let (number, early) = word
            .split_once('-')
            .map_or((word, false), |(number, _)| (number, true));
        let mut parts = number.split('.').map(|p| p.parse::<u64>().ok());
        Some(((parts.next()??, parts.next()??, parts.next()??), !early))
    });
    version.is_some_and(|v| v >= ((0, 129, 0), true))
}

fn real(path: &Path) -> PathBuf {
    tamma_core::paths::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

/// Refuses for a setting that approves tools and, in a project, one that starts a program. Hooks
/// go to `hooks`.
fn check_settings(
    table: &toml::Table,
    dir: &Path,
    whose: &str,
    file: &str,
    hooks: &mut Hooks,
) -> Result<(), ProviderError> {
    // `state` only says which hooks are on, `managed_dir` where a hook's program is.
    let hook = |k: &str| !["state", "managed_dir", "windows_managed_dir"].contains(&k);
    match table.get("hooks") {
        None => {}
        Some(toml::Value::Table(set)) => {
            if set.iter().any(|(k, v)| hook(k) && is_set(v)) {
                hooks.add(dir, whose, file)?;
            }
            for (key, state) in set
                .get("state")
                .and_then(toml::Value::as_table)
                .into_iter()
                .flatten()
            {
                // `trusted_hash`, and later also `trusted_content_hash`.
                let noted = |t: &toml::Table| t.keys().any(|k| k.starts_with("trusted"));
                if state.as_table().is_some_and(noted) {
                    hooks.approved.push(key.clone());
                }
            }
        }
        Some(_) => return Err(unreadable(whose, file)),
    }
    // Codex asks as usual with these values; `approve` (or one Tamma does not know) skips that.
    let approves = |k: &str, v: &toml::Value| {
        ["approval_mode", "default_tools_approval_mode"].contains(&k)
            && !matches!(v.as_str(), Some("auto" | "prompt" | "writes"))
    };
    // Who answers for a server's or an app's tools. For the whole turn Tamma says `user` itself.
    let reviewer =
        |k: &str, v: &toml::Value| k == "approvals_reviewer" && v.as_str() != Some("user");
    let tools = ["mcp_servers", "apps", "plugins"];
    if any_setting(table, &approves)
        || tools
            .iter()
            .filter_map(|k| table.get(*k)?.as_table())
            .any(|t| any_setting(t, &reviewer))
    {
        return Err(found(
            whose,
            file,
            "a setting that approves tools without asking",
        ));
    }
    if whose == PROJECT {
        let program = |k: &str, v: &toml::Value| {
            (["command", "notify", "mcp_servers", "marketplaces"].contains(&k)
                || k.ends_with("_helper")
                || k.ends_with("_command")
                || k.ends_with("node_path"))
                && is_set(v)
        };
        // A hook's own command counts as the hook.
        let mut rest = table.clone();
        rest.remove("hooks");
        if any_setting(&rest, &program) {
            return Err(found(whose, file, "a setting that starts a program"));
        }
    }
    Ok(())
}

/// `hooks.json` in `dir`.
fn check_hooks_file(dir: &Path, whose: &str, hooks: &mut Hooks) -> Result<(), ProviderError> {
    let file = "hooks.json";
    let Some(text) = read(dir, whose, file)? else {
        return Ok(());
    };
    // Read as the same kind of table as `[hooks]`; it may also be the bare events.
    let mut table: toml::Table =
        serde_json::from_str(&text).map_err(|_| unreadable(whose, file))?;
    table.remove("description");
    if table.values().any(is_set) {
        hooks.add(dir, whose, file)?;
    }
    Ok(())
}

/// Every place in one of Codex's folders that could let a call through. Returns its `config.toml`.
fn check_folder(dir: &Path, whose: &str, hooks: &mut Hooks) -> Result<toml::Table, ProviderError> {
    let mut rules = files_in(dir, whose, "rules", "rules")?;
    // Their place in a Codex before 0.75.
    rules.extend(files_in(dir, whose, "policy", "codexpolicy")?);
    for file in rules {
        let text = read(dir, whose, &file)?.unwrap_or_default();
        let tokens = tokens(&text).ok_or_else(|| unreadable(whose, &file))?;
        if !only_restricts(&tokens) {
            return Err(found(whose, &file, "a rule that may allow commands"));
        }
    }
    check_hooks_file(dir, whose, hooks)?;
    let config = read_toml(dir, whose, "config.toml")?;
    check_settings(&config, dir, whose, "config.toml", hooks)?;
    for file in files_in(dir, whose, "agents", "toml")? {
        check_settings(&read_toml(dir, whose, &file)?, dir, whose, &file, hooks)?;
    }
    // A role can also name its file, which may be anywhere.
    let roles = config.get("agents").and_then(toml::Value::as_table);
    for path in roles
        .into_iter()
        .flat_map(|t| t.values())
        .filter_map(|role| role.get("config_file"))
    {
        let file = "agent role file";
        let path = path
            .as_str()
            .filter(|p| !p.starts_with('~'))
            .ok_or_else(|| unreadable(whose, file))?;
        let role = read_toml(dir, whose, path).map_err(|_| unreadable(whose, file))?;
        check_settings(&role, dir, whose, file, hooks)?;
    }
    Ok(config)
}

/// The machine's folder, with the two files only an administrator's settings use.
fn check_machine(dir: &Path, hooks: &mut Hooks) -> Result<Vec<toml::Table>, ProviderError> {
    let mut configs = vec![check_folder(dir, MACHINE, hooks)?];
    for file in ["managed_config.toml", "requirements.toml"] {
        let table = read_toml(dir, MACHINE, file)?;
        check_settings(&table, dir, MACHINE, file, hooks)?;
        let rules = |k: &str, v: &toml::Value| {
            k == "prefix_rules"
                && !v.as_array().is_some_and(|rules| {
                    rules.iter().all(|r| {
                        matches!(
                            r.get("decision").and_then(toml::Value::as_str),
                            Some("prompt" | "prompt-user" | "forbidden")
                        )
                    })
                })
        };
        if any_setting(&table, &rules) {
            return Err(found(MACHINE, file, "a rule that may allow commands"));
        }
        configs.push(table);
    }
    Ok(configs)
}

/// The same folder in the main checkout when `folder` is in a linked worktree whose top folder is
/// `top`: Codex reads a linked worktree's hooks there.
fn in_main_checkout(folder: &Path, top: &Path) -> Option<PathBuf> {
    let pointer = std::fs::read_to_string(top.join(".git")).ok()?;
    let git_dir = top.join(pointer.trim().strip_prefix("gitdir:")?.trim());
    let main = git_dir
        .ancestors()
        .find(|a| a.file_name() == Some(".git".as_ref()))?
        .parent()?;
    Some(main.join(folder.strip_prefix(top).ok()?))
}

/// Refuses when Codex could let a call through in a turn in `cwd`, trusted project or not:
/// opening a thread there makes Codex trust it. `unasked`: this Codex may run a hook nobody
/// approved ([`asks_about_hooks`]).
pub(super) fn check(
    ctx: &DriverContext,
    machine: &Path,
    unasked: bool,
) -> Result<(), ProviderError> {
    let home = codex_home(ctx).ok_or_else(|| unreadable(PERSON, "folder"))?;
    let cwd = ctx.cwd.as_deref().unwrap_or(&ctx.profile_root);
    let mut hooks = Hooks::default();
    let mut configs = check_machine(machine, &mut hooks)?;
    configs.push(check_folder(&home, PERSON, &mut hooks)?);
    let mut folders = vec![(machine.to_owned(), MACHINE), (home.clone(), PERSON)];
    let own_markers = configs
        .iter()
        .any(|c| c.contains_key("project_root_markers"));
    // One folder can be reached by two paths, and in the person's home folder `.codex` is the
    // Codex home itself.
    let mut seen = vec![real(&home)];
    for folder in project_folders(cwd, own_markers) {
        let dir = folder.join(".codex");
        if seen.contains(&real(&dir)) {
            continue;
        }
        seen.push(real(&dir));
        configs.push(check_folder(&dir, PROJECT, &mut hooks)?);
        folders.push((dir, PROJECT));
        let main = folder
            .ancestors()
            .find(|a| a.join(".git").is_file())
            .and_then(|top| in_main_checkout(&folder, top));
        if let Some(dir) = main
            .map(|m| m.join(".codex"))
            .filter(|d| real(d) != seen[0])
        {
            check_hooks_file(&dir, PROJECT, &mut hooks)?;
            let mut config = read_toml(&dir, PROJECT, "config.toml")?;
            config.retain(|k, _| k == "hooks");
            check_settings(&config, &dir, PROJECT, "config.toml", &mut hooks)?;
        }
    }
    // A chosen profile can have a settings file of its own. Codex takes it from the person's folder,
    // whichever file names it; older versions may differ, so every folder counts.
    for name in configs
        .iter()
        .filter_map(|c| c.get("profile").and_then(toml::Value::as_str))
        // Codex takes no other name for a file.
        .filter(|n| {
            n.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
        })
    {
        let file = format!("{name}.config.toml");
        for (dir, whose) in &folders {
            check_settings(
                &read_toml(dir, whose, &file)?,
                dir,
                whose,
                &file,
                &mut hooks,
            )?;
        }
    }
    hooks.check(unasked)
}

/// The folders whose `.codex` Codex may read for a turn in `cwd`: from `cwd` up to the
/// project's top folder. With `all`, every folder above (the person named their own markers for
/// the top folder, so Tamma does not guess which one it is).
fn project_folders(cwd: &Path, all: bool) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let real = tamma_core::paths::canonicalize(cwd).ok();
    for start in [Some(cwd.to_path_buf()), real].into_iter().flatten() {
        let top = start
            .ancestors()
            .position(|a| std::fs::symlink_metadata(a.join(".git")).is_ok());
        let take = if all {
            usize::MAX
        } else {
            top.unwrap_or(0) + 1
        };
        for folder in start.ancestors().take(take) {
            if !out.iter().any(|f| f == folder) {
                out.push(folder.to_path_buf());
            }
        }
    }
    out
}

/// Whether a rule file can only restrict: every rule names a `forbidden` or `prompt` (network:
/// `deny`) decision in plain text, and nothing in the file could make a rule in another way.
fn only_restricts(tokens: &[Token]) -> bool {
    let mut i = 0;
    while i < tokens.len() {
        match &tokens[i] {
            Token::Word(w) if w == "prefix_rule" || w == "network_rule" => {
                if tokens.get(i + 1) != Some(&Token::Sign('(')) {
                    return false;
                }
                let (mut depth, mut restricts) = (0usize, false);
                i += 1;
                loop {
                    match tokens.get(i) {
                        None => return false,
                        Some(Token::Sign('(' | '[' | '{')) => depth += 1,
                        Some(Token::Sign(')' | ']' | '}')) => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        // A rule made inside a rule's own values.
                        Some(Token::Word(_)) if tokens.get(i + 1) == Some(&Token::Sign('(')) => {
                            return false
                        }
                        // `**` could carry a decision.
                        Some(Token::Sign('*')) => return false,
                        Some(Token::Word(w)) if w == "decision" && depth == 1 => {
                            restricts = matches!(
                                (tokens.get(i + 1), tokens.get(i + 2), tokens.get(i + 3)),
                                (
                                    Some(Token::Sign('=')),
                                    Some(Token::Text(d)),
                                    Some(Token::Sign(',' | ')'))
                                ) if ["forbidden", "prompt", "deny"].contains(&d.as_str())
                            );
                            if !restricts {
                                return false;
                            }
                        }
                        Some(_) => {}
                    }
                    i += 1;
                }
                if !restricts {
                    return false;
                }
            }
            // Only plain rules are understood here.
            Token::Word(w)
                if w != "host_executable" && tokens.get(i + 1) == Some(&Token::Sign('(')) =>
            {
                return false
            }
            Token::Word(w) if ["def", "load", "lambda"].contains(&w.as_str()) => return false,
            _ => {}
        }
        i += 1;
    }
    true
}

#[derive(Debug, PartialEq, Eq)]
enum Token {
    Word(String),
    Text(String),
    Sign(char),
}

/// The words, texts and signs of a rule file, comments left out. `None` for whatever could make
/// Codex split the file in another way: a text over several lines, two texts with nothing between
/// them, a text with a prefix (`r"…"`), an unusual escape, or a line that goes on after a `\`.
fn tokens(text: &str) -> Option<Vec<Token>> {
    let mut out = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '#' => while chars.next_if(|c| !['\n', '\r'].contains(c)).is_some() {},
            '"' | '\'' => {
                let mut value = String::new();
                loop {
                    match chars.next()? {
                        // Codex itself writes these for what the person approved.
                        '\\' => value.push(match chars.next()? {
                            'n' => '\n',
                            'r' => '\r',
                            't' => '\t',
                            same @ ('"' | '\'' | '\\') => same,
                            _ => return None,
                        }),
                        '\n' | '\r' => return None,
                        q if q == c => break,
                        other => value.push(other),
                    }
                }
                // Three quotes start a text over several lines.
                if matches!(chars.peek(), Some('"' | '\'')) {
                    return None;
                }
                out.push(Token::Text(value));
            }
            c if c.is_alphanumeric() || c == '_' => {
                let mut word = String::from(c);
                while let Some(n) = chars.next_if(|n| n.is_alphanumeric() || *n == '_') {
                    word.push(n);
                }
                if matches!(chars.peek(), Some('"' | '\'')) {
                    return None;
                }
                out.push(Token::Word(word));
            }
            '\\' => return None,
            '\r' if chars.peek() != Some(&'\n') => return None,
            c if c.is_whitespace() => {}
            c => out.push(Token::Sign(c)),
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `None`: Tamma does not understand the file.
    fn restricts(text: &str) -> Option<bool> {
        tokens(text).map(|t| only_restricts(&t))
    }

    #[test]
    fn only_plain_restricting_rules_pass_as_such() {
        for text in [
            "",
            "# prefix_rule(pattern=[\"x\"], decision=\"allow\")\n",
            "prefix_rule(pattern=[\"rm\"], decision=\"forbidden\", justification=\"no (really)\")",
            "prefix_rule(\n  pattern = [\"git\", [\"push\", \"tag\"]],\n  decision = 'prompt',\n)\n",
            "network_rule(host=\"a.b\", protocol=\"https\", decision=\"deny\")",
            "host_executable(name=\"git\", paths=[\"/usr/bin/git\"])",
            "prefix_rule(pattern=[\"a\\\"b\\\\\"], decision=\"forbidden\")",
            "prefix_rule(pattern=[\"\", 'a'],\r\n  decision=\"forbidden\") # x\r\n",
        ] {
            assert_eq!(restricts(text), Some(true), "{text}");
        }
        for text in [
            "prefix_rule(pattern=[\"rm\"], decision=\"allow\")",
            // No decision means `allow`.
            "prefix_rule(pattern=[\"rm\"])",
            "prefix_rule(pattern=[\"decision\", \"forbidden\"])",
            "prefix_rule(pattern=[\"rm\"], decision=\"forbidden\" if x else \"allow\")",
            "prefix_rule(pattern=[\"rm\"], decision=\"for\" \"bidden\")",
            "prefix_rule(pattern=[\"rm\"], decision=d)",
            "prefix_rule(pattern=[\"rm\"], **{\"decision\": \"allow\"})",
            "prefix_rule(pattern=[prefix_rule(pattern=[\"a\"])], decision=\"forbidden\")",
            "p = prefix_rule\np(pattern=[\"rm\"])",
            "[prefix_rule][0](pattern=[\"rm\"])",
            "def f():\n  pass\n",
            "load(\"x\", \"y\")",
            "prefix_rule(pattern=[\"rm\"], decision=\"forbidden\"",
            // As Codex writes what the person approved.
            "prefix_rule(pattern=[\"sh\", \"-c\", \"echo \\\"a\\\\b\\\"\\n\"], decision=\"allow\")",
            "# x\nprefix_rule(pattern=[\"rm\"], decision=\"allow\")",
        ] {
            assert_eq!(restricts(text), Some(false), "{text}");
        }
        // Each could hide a rule in what looks like a text or a comment.
        let rule = "prefix_rule(pattern=[\"rm\"], decision=\"allow\")";
        for text in [
            format!("x = \"\"\"a\" \"\"\"; {rule} #\""),
            format!("x = '''\"'''; {rule} #\""),
            format!("x = \"\"\"\n{rule}\n\"\"\""),
            format!("x = \"a\"\"b\"; {rule}"),
            format!("x = \"a\"'b'; {rule}"),
            format!("x = r\"a\\\"; {rule}"),
            format!("x = b\"a\"; {rule}"),
            format!("x = f\"{{y}}\"; {rule}"),
            format!("x = \"a\\x41\"; {rule}"),
            format!("x = \"a\\\nb\"; {rule}"),
            format!("x = \"a\rb\"; {rule}"),
            format!("# a\r{rule}"),
            "prefix_rule\\\n(pattern=[\"rm\"])".to_owned(),
            "prefix_rule(pattern=[\"rm\"], decision=\"forbidden".to_owned(),
        ] {
            assert_eq!(restricts(&text), None, "{text}");
        }
    }

    #[test]
    fn rules_are_looked_for_up_to_the_projects_top_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let top = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let deep = top.join("p/a/b");
        std::fs::create_dir_all(&deep).unwrap();
        // A folder in no repository: only itself. (The temp folder is in none.)
        assert_eq!(project_folders(&deep, false), std::slice::from_ref(&deep));
        // A linked worktree has a `.git` file.
        std::fs::write(top.join("p/.git"), "gitdir: /x").unwrap();
        assert_eq!(
            project_folders(&deep, false),
            [deep.clone(), top.join("p/a"), top.join("p")]
        );
        // The person's own markers: every folder above.
        assert!(project_folders(&deep, true).contains(&top));
    }

    #[test]
    fn settings_that_ask_or_only_name_a_server_pass() {
        let ok = |text: &str, whose| {
            let table = text.parse().unwrap();
            check_settings(&table, Path::new("d"), whose, "f", &mut Hooks::default()).is_ok()
        };
        for text in [
            "",
            "model = \"m\"\napprovals_reviewer = \"auto_review\"",
            "notify = [\"x\"]\n[mcp_servers.a]\ncommand = \"x\"",
            "[mcp_servers.a]\ncommand = \"x\"\ndefault_tools_approval_mode = \"prompt\"",
            "[hooks.state.\"a\"]\nenabled = true",
            "[hooks]\nStop = []",
            "[features]\nhooks = true",
        ] {
            assert!(ok(text, PERSON), "{text}");
        }
        for text in [
            "[[hooks.Stop]]\n[[hooks.Stop.hooks]]\ntype = \"command\"",
            "hooks = 1",
            "[mcp_servers.a]\ndefault_tools_approval_mode = \"approve\"",
            "[mcp_servers.a.tools.t]\napproval_mode = \"approve\"",
            "[mcp_servers.a.tools.t]\napproval_mode = \"new\"",
            "[apps._default]\ndefault_tools_approval_mode = \"approve\"",
            "[apps.a]\napprovals_reviewer = \"auto_review\"",
            "[profiles.p.mcp_servers.a]\ndefault_tools_approval_mode = \"approve\"",
        ] {
            assert!(!ok(text, PERSON), "{text}");
        }
        for text in [
            "notify = [\"x\"]",
            "[mcp_servers.a]\nurl = \"https://a.b\"",
            "[model_providers.a.auth]\ncommand = \"x\"",
            "[otel]\nheaders_helper = \"x\"",
        ] {
            assert!(!ok(text, PROJECT), "{text}");
        }
        assert!(ok("model = \"m\"\n[tools]\nview_image = true", PROJECT));
    }

    #[test]
    fn only_a_codex_known_to_skip_unapproved_hooks_counts_as_such() {
        for (agent, asks) in [
            ("tamma_desktop/0.129.0 (Mac OS 26.0; arm64) x", true),
            ("tamma_desktop/0.180.0-alpha.2 (Linux)", true),
            ("codex_cli_rs/1.0.0", true),
            ("codex_cli_rs/0.128.9", false),
            ("codex_cli_rs/0.129.0-alpha.3", false),
            ("codex_cli_rs/0.129", false),
            ("codex_cli_rs", false),
            ("", false),
        ] {
            let agent = serde_json::json!({ "userAgent": agent });
            assert_eq!(asks_about_hooks(&agent), asks, "{agent}");
        }
        assert!(!asks_about_hooks(&Value::Null));
    }

    #[test]
    fn a_linked_worktree_leads_to_the_main_checkout() {
        let tmp = tempfile::tempdir().unwrap();
        let (main, linked) = (tmp.path().join("main"), tmp.path().join("linked"));
        std::fs::create_dir_all(linked.join("a")).unwrap();
        let git = main.join(".git").join("worktrees").join("linked");
        std::fs::write(linked.join(".git"), format!("gitdir: {}\n", git.display())).unwrap();
        assert_eq!(
            in_main_checkout(&linked.join("a"), &linked),
            Some(main.join("a"))
        );
    }
}
