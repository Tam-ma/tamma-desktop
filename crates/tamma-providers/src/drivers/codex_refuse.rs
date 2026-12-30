//! Entries that keep Codex from starting in Tamma.
//!
//! Codex reads rules, hooks and settings from its home folder, the project and the machine. Tamma
//! can't leave them out of its turns yet, so [`check`] looks before Codex starts and again once
//! the thread is loaded, and the turn goes to the next model instead
//! ([`ReasonCode::OwnToolSettings`]).
//!
//! A hook of the person or the project counts once Codex noted it as approved in the person's own
//! settings. Tamma never writes there.
//!
//! Only a Codex whose places for these files were read is started ([`check_version`]).
//!
//! Only reads; the message names the file and the kind of entry, for a setting its key, never other
//! contents or a full path.

use std::io::ErrorKind as IoKind;
use std::path::{Path, PathBuf};

use crate::driver::{DriverContext, ErrorKind, ProviderError, ReasonCode};

/// Whose files these are, as the message says it.
const PERSON: &str = "your Codex";
const PROJECT: &str = "this project's Codex";
const MACHINE: &str = "this computer's Codex";

pub(super) fn refuse(message: String) -> ProviderError {
    ProviderError::new(ErrorKind::Unsupported, message).with_code(ReasonCode::OwnToolSettings)
}

/// The oldest and the newest Codex (major, minor) Tamma starts. Before one of them moves, read in
/// that Codex, and in each release up to it, where it takes rules, hooks and settings from and
/// which settings it has: `core/config.schema.json`, `config/src/loader`, `config/src/hook_config.rs`,
/// `core/src/exec_policy.rs`, `execpolicy/src/parser.rs`, `hooks/src/engine/discovery.rs`,
/// `agent-roles/src`, and how `web_search` is resolved and which layers outrank session settings.
/// What is new there belongs in [`check`] first. The install commands in `cli_install.rs` name
/// the newest one too.
///
/// Before 0.161 Codex ran an approved command with the same rights as any other once a path is
/// closed ([`super::codex_reads`]).
const OLDEST: (u64, u64) = (0, 161);
const NEWEST: (u64, u64) = (0, 180);

/// The first release of the newest version Tamma starts, for an install.
pub(crate) fn newest_release() -> String {
    format!("{}.{}.0", NEWEST.0, NEWEST.1)
}

/// Whether a release `major.minor` is newer than Tamma starts.
pub(crate) fn is_newer(major: u64, minor: u64) -> bool {
    (major, minor) > NEWEST
}

/// Where a message goes on to what the person can do.
const WHAT_TO_DO: &str = " A full fix is coming.";
const WAIT_FOR_UPDATE: &str = " A Tamma update will follow.";
const UPDATE_CODEX: &str = " Update Codex to ";
const LOOK_AT_VERSION: &str = " Check what `codex --version` shows";
/// The rest of what [`super::codex_reads`] and [`super::codex_git`] say.
const OTHER_STEPS: [&str; 3] = [
    " Use another tool for this",
    " Check `.gitconfig`",
    " Remove `transport`",
];

/// `message` without what the person can do: why the tool was not started, for a turn another
/// model took.
pub(crate) fn reason_only(message: &str) -> &str {
    [WHAT_TO_DO, WAIT_FOR_UPDATE, UPDATE_CODEX, LOOK_AT_VERSION]
        .iter()
        .chain(&OTHER_STEPS)
        .find_map(|next| message.split_once(next))
        .map_or(message, |(why, _)| why)
}

/// `1.2.3` or `1.2.3-alpha.4` as major, minor, patch and whether it came before that release.
fn version_parts(word: &str) -> Option<(u64, u64, u64, bool)> {
    let (number, early) = match word.split_once('-') {
        Some((number, tag)) => {
            let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'.';
            if tag.is_empty() || tag.len() > 32 || !tag.bytes().all(plain) {
                return None;
            }
            (number, true)
        }
        None => (word, false),
    };
    let mut parts = number.split('.').map(|p| p.parse::<u64>().ok());
    let version = (parts.next()??, parts.next()??, parts.next()??, early);
    parts.next().is_none().then_some(version)
}

/// Refuses a Codex older or newer than Tamma knows, or one that doesn't say its version. `said`:
/// its user agent (`name/1.2.3 (…)`) or what `--version` printed (`codex-cli 1.2.3`).
pub(super) fn check_version(said: &str) -> Result<(), ProviderError> {
    let range = format!(
        "versions {}.{} to {}.{} work.",
        OLDEST.0, OLDEST.1, NEWEST.0, NEWEST.1
    );
    let word = said
        .split(['/', ' ', '\n', '\r'])
        .nth(1)
        .unwrap_or_default();
    let Some((major, minor, patch, early)) = version_parts(word) else {
        return Err(refuse(format!(
            "Tamma did not start Codex: it can't tell its version; {range}{LOOK_AT_VERSION}, or use another tool."
        )));
    };
    if is_newer(major, minor) {
        return Err(refuse(format!(
            "Tamma did not start Codex: this Codex ({word}) is newer than Tamma knows; {range}{WAIT_FOR_UPDATE} Until then, use another tool."
        )));
    }
    if (major, minor) < OLDEST || ((major, minor) == OLDEST && patch == 0 && early) {
        return Err(refuse(format!(
            "Tamma did not start Codex: this Codex ({word}) is too old; {range}{UPDATE_CODEX}{}.{}, or use another tool.",
            NEWEST.0, NEWEST.1
        )));
    }
    Ok(())
}

fn found(whose: &str, file: &str, kind: &str) -> ProviderError {
    refuse(format!(
        "Tamma did not start Codex: {whose} {file} has {kind}, and Tamma can't leave that out of its turns yet.{WHAT_TO_DO} Until then, remove the entry or use another tool."
    ))
}

fn unreadable(whose: &str, file: &str) -> ProviderError {
    refuse(format!(
        "Tamma did not start Codex: it can't read or understand {whose} {file}.{WHAT_TO_DO} Until then, correct the file or use another tool."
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

/// Codex's own names of the sections a message may name.
const SECTIONS: [&str; 8] = [
    "agents",
    "apps",
    "mcp_servers",
    "model_providers",
    "otel",
    "plugins",
    "profiles",
    "tools",
];

/// The name `test` gives the first setting it holds for, anywhere in `v`. The names are Tamma's
/// own: a key in the file can be a name the person chose.
type Named<'a> = &'a dyn Fn(&str, &toml::Value) -> Option<&'static str>;

fn setting_in(v: &toml::Value, test: Named) -> Option<&'static str> {
    match v {
        toml::Value::Table(t) => t
            .iter()
            .find_map(|(k, v)| test(k, v).or_else(|| setting_in(v, test))),
        toml::Value::Array(a) => a.iter().find_map(|v| setting_in(v, test)),
        _ => None,
    }
}

/// [`setting_in`] for a whole file, as the message says it: "the setting `command` under
/// `mcp_servers`".
fn setting(table: &toml::Table, test: Named) -> Option<String> {
    table.iter().find_map(|(k, v)| {
        if let Some(name) = test(k, v) {
            return Some(format!("the setting `{name}`"));
        }
        let name = setting_in(v, test)?;
        Some(match SECTIONS.iter().find(|s| *s == k) {
            Some(section) => format!("the setting `{name}` under `{section}`"),
            None => format!("the setting `{name}`"),
        })
    })
}

/// The hooks of the person and the project, and what Codex noted as approved.
#[derive(Default)]
struct Hooks {
    /// Each file with a hook, whose it is and its name.
    files: Vec<(PathBuf, String, String)>,
    /// `<file>:<event>:<group>:<number>` of each hook with a note of its approval.
    approved: Vec<String>,
}

impl Hooks {
    /// A hook in `dir/file`. The machine's, an agent role's or a profile's is refused at once.
    fn add(&mut self, dir: &Path, whose: &str, file: &str) -> Result<(), ProviderError> {
        if whose == MACHINE || !["hooks.json", "config.toml"].contains(&file) {
            return Err(found(whose, file, "a hook"));
        }
        self.files
            .push((dir.join(file), whose.to_owned(), file.to_owned()));
        Ok(())
    }

    /// Refuses for a file with any approval noted, also for a hook that changed since. With
    /// `unasked`, every hook counts.
    fn check(&self, unasked: bool) -> Result<(), ProviderError> {
        for (path, whose, file) in &self.files {
            let approved = self.approved.iter().any(|key| {
                key.trim()
                    .rsplitn(4, ':')
                    .nth(3)
                    // A key this reader does not know counts for this file.
                    .is_none_or(|of| real(Path::new(of)) == real(path))
            });
            if approved {
                return Err(found(whose, file, "an approved hook"));
            }
            if unasked {
                return Err(found(whose, file, "a hook"));
            }
        }
        Ok(())
    }
}

fn real(path: &Path) -> PathBuf {
    tamma_core::paths::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

/// Refuses for a tool setting and, in a project, a program setting. Hooks go to `hooks`.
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
                // The names of the note, now and in later versions.
                let noted = |t: &toml::Table| t.keys().any(|k| k.starts_with("trusted"));
                if state.as_table().is_some_and(noted) {
                    hooks.approved.push(key.clone());
                }
            }
        }
        Some(_) => return Err(unreadable(whose, file)),
    }
    // These values are fine; any other is refused.
    let approves = |k: &str, v: &toml::Value| {
        ["approval_mode", "default_tools_approval_mode"]
            .into_iter()
            .find(|name| *name == k)
            .filter(|_| !matches!(v.as_str(), Some("auto" | "prompt" | "writes")))
    };
    // Only `user` is fine for a server's or an app's tools, as for the whole turn.
    let reviewer = |k: &str, v: &toml::Value| {
        (k == "approvals_reviewer" && v.as_str() != Some("user")).then_some("approvals_reviewer")
    };
    let mut tools = table.clone();
    tools.retain(|k, v| ["mcp_servers", "apps", "plugins"].contains(&k) && v.is_table());
    if let Some(key) = setting(table, &approves).or_else(|| setting(&tools, &reviewer)) {
        return Err(found(whose, file, &key));
    }
    if whose == PROJECT {
        let program = |k: &str, v: &toml::Value| {
            let whole = [
                "command",
                "notify",
                "mcp_servers",
                "marketplaces",
                "permissions",
                "default_permissions",
                "sandbox_mode",
                "sandbox_workspace_write",
                "writable_roots",
                "network_access",
                "network",
                "filesystem",
                "shell_environment_policy",
                "approval_policy",
                "web_search",
            ];
            let ends = [
                ("_helper", "*_helper"),
                ("_command", "*_command"),
                ("node_path", "*node_path"),
            ];
            whole
                .into_iter()
                .find(|name| *name == k)
                .or_else(|| Some(ends.iter().find(|(end, _)| k.ends_with(end))?.1))
                .filter(|_| is_set(v))
        };
        // Hooks were handled above.
        let mut rest = table.clone();
        rest.remove("hooks");
        if let Some(key) = setting(&rest, &program) {
            return Err(found(whose, file, &key));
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

/// The files [`check`] looks at in one of Codex's folders. Returns its `config.toml`.
fn check_folder(dir: &Path, whose: &str, hooks: &mut Hooks) -> Result<toml::Table, ProviderError> {
    let mut rules = files_in(dir, whose, "rules", "rules")?;
    // Their place in a Codex before 0.75.
    rules.extend(files_in(dir, whose, "policy", "codexpolicy")?);
    for file in rules {
        let text = read(dir, whose, &file)?.unwrap_or_default();
        let tokens = tokens(&text).ok_or_else(|| unreadable(whose, &file))?;
        if !only_restricts(&tokens) {
            return Err(found(whose, &file, "a saved rule"));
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
fn check_machine(
    dir: &Path,
    hooks: &mut Hooks,
    strict_no_web: bool,
) -> Result<Vec<toml::Table>, ProviderError> {
    let mut configs = vec![check_folder(dir, MACHINE, hooks)?];
    for file in ["managed_config.toml", "requirements.toml"] {
        let table = read_toml(dir, MACHINE, file)?;
        check_settings(&table, dir, MACHINE, file, hooks)?;
        if file == "managed_config.toml" {
            let web = |k: &str, v: &toml::Value| {
                (k == "web_search" && v.as_str() != Some("disabled")).then_some("web_search")
            };
            if let Some(key) = setting(&table, &web) {
                if strict_no_web {
                    return Err(found(MACHINE, file, &key));
                }
                tracing::warn!(file, "managed_config.toml sets web_search outside disabled");
            }
        }
        let rules = |k: &str, v: &toml::Value| {
            (k == "prefix_rules"
                && !v.as_array().is_some_and(|rules| {
                    rules.iter().all(|r| {
                        matches!(
                            r.get("decision").and_then(toml::Value::as_str),
                            Some("prompt" | "prompt-user" | "forbidden")
                        )
                    })
                }))
            .then_some("prefix_rules")
        };
        if setting(&table, &rules).is_some() {
            return Err(found(MACHINE, file, "a saved rule"));
        }
        configs.push(table);
    }
    #[cfg(target_os = "macos")]
    if strict_no_web {
        let user = std::env::var("USER")
            .ok()
            .filter(|u| {
                !u.is_empty() && u != "." && u != ".." && !u.contains('/') && !u.contains('\0')
            })
            .ok_or_else(|| unreadable(MACHINE, "managed preferences"))?;
        let plist_paths = [
            PathBuf::from("/Library/Managed Preferences/com.openai.codex.plist"),
            PathBuf::from("/Library/Managed Preferences")
                .join(user)
                .join("com.openai.codex.plist"),
        ];
        for p in &plist_paths {
            match std::fs::symlink_metadata(p) {
                Ok(_) => return Err(unreadable(MACHINE, "managed preferences")),
                Err(e) if e.kind() == IoKind::NotFound => {}
                Err(_) => return Err(unreadable(MACHINE, "managed preferences")),
            }
        }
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

/// Refuses a turn in `cwd` while one of Codex's files has such an entry. `unasked`: every hook
/// counts, approved or not.
pub(super) fn check(
    ctx: &DriverContext,
    machine: &Path,
    unasked: bool,
) -> Result<(), ProviderError> {
    check_with_web_gate(ctx, machine, unasked, false)
}

/// Same as [`check`], additionally refusing when `strict_no_web` is set and machine-managed
/// settings can override session-level `web_search = "disabled"`.
pub(super) fn check_with_web_gate(
    ctx: &DriverContext,
    machine: &Path,
    unasked: bool,
    strict_no_web: bool,
) -> Result<(), ProviderError> {
    let home = codex_home(ctx).ok_or_else(|| unreadable(PERSON, "folder"))?;
    let cwd = ctx.cwd.as_deref().unwrap_or(&ctx.profile_root);
    let mut hooks = Hooks::default();
    let mut configs = check_machine(machine, &mut hooks, strict_no_web)?;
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
    // whichever file names it; every folder is looked at.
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

/// Whether a rule file only restricts: every rule names a `forbidden` or `prompt` (network: `deny`)
/// decision in plain text. Input this reader doesn't know is refused.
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
                        // Only plain values are read.
                        Some(Token::Word(_)) if tokens.get(i + 1) == Some(&Token::Sign('(')) => {
                            return false
                        }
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
            // Only plain rules are read.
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

/// The words, texts and signs of a rule file, comments left out. `None` for input this reader
/// doesn't know: it reads single-line texts without a prefix, with a space or sign between two.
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
                        // Codex writes these itself.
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
                // Not a single-line text.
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
            // No decision.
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
            // As Codex writes it.
            "prefix_rule(pattern=[\"sh\", \"-c\", \"echo \\\"a\\\\b\\\"\\n\"], decision=\"allow\")",
            "# x\nprefix_rule(pattern=[\"rm\"], decision=\"allow\")",
        ] {
            assert_eq!(restricts(text), Some(false), "{text}");
        }
        // Input the reader doesn't know.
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
            "[permissions.p.filesystem]\n\"/a\" = \"write\"",
            "default_permissions = \"p\"",
            "sandbox_mode = \"danger-full-access\"",
            "[sandbox_workspace_write]\nwritable_roots = [\"/a\"]",
            "[sandbox_workspace_write]\nnetwork_access = true",
            "[profiles.p]\nsandbox_mode = \"workspace-write\"",
            "[profiles.p]\ndefault_permissions = \"x\"",
            "[profiles.p.permissions.x.network]\nenabled = true",
            "[profiles.p.sandbox_workspace_write]\nwritable_roots = [\"/a\"]",
            "[profiles.p]\napproval_policy = \"never\"",
            "[profiles.p]\nweb_search = \"live\"",
            "[shell_environment_policy]\ninherit = \"all\"",
            "[network]\nenabled = true",
            "[filesystem]\n\"/a\" = \"read\"",
            "writable_roots = [\"/a\"]",
            "network_access = true",
            "approval_policy = \"never\"",
            "web_search = \"live\"",
            "[tools]\nweb_search = \"live\"",
        ] {
            assert!(!ok(text, PROJECT), "{text}");
        }
        assert!(ok("model = \"m\"\n[tools]\nview_image = true", PROJECT));
        // Empty tables set nothing.
        assert!(ok("[permissions]\n[sandbox_workspace_write]", PROJECT));
    }

    /// Each setting is named by Tamma's own words for it, also when its value is not known. What
    /// the person named or wrote is in no message.
    #[test]
    fn a_refused_setting_is_named_by_its_key_only() {
        for (whose, text, key) in [
            (
                PERSON,
                "[mcp_servers.MINE]\ncommand = \"MINE\"\ndefault_tools_approval_mode = \"approve\"",
                "`default_tools_approval_mode` under `mcp_servers`",
            ),
            (
                PERSON,
                "[apps.MINE.tools.MINE]\napproval_mode = \"MINE\"",
                "`approval_mode` under `apps`",
            ),
            (
                PERSON,
                "[profiles.MINE.mcp_servers.MINE.tools.MINE]\napproval_mode = \"approve\"",
                "`approval_mode` under `profiles`",
            ),
            (PERSON, "[MINE.x]\napproval_mode = 1", "`approval_mode`"),
            (
                PERSON,
                "[plugins.MINE]\napprovals_reviewer = \"MINE\"",
                "`approvals_reviewer` under `plugins`",
            ),
            (PROJECT, "notify = [\"MINE\"]", "`notify`"),
            (
                PROJECT,
                "[mcp_servers.MINE]\nurl = \"MINE\"",
                "`mcp_servers`",
            ),
            (
                PROJECT,
                "[marketplaces.MINE]\nsource = \"MINE\"",
                "`marketplaces`",
            ),
            (
                PROJECT,
                "[model_providers.MINE.auth]\ncommand = \"MINE\"",
                "`command` under `model_providers`",
            ),
            (
                PROJECT,
                "[otel]\nMINE_helper = \"MINE\"",
                "`*_helper` under `otel`",
            ),
            (PROJECT, "MINE_command = \"MINE\"", "`*_command`"),
            (PROJECT, "MINE_node_path = \"MINE\"", "`*node_path`"),
            (
                PROJECT,
                "[permissions.MINE.filesystem]\n\"/MINE\" = \"write\"",
                "`permissions`",
            ),
            (
                PROJECT,
                "default_permissions = \"MINE\"",
                "`default_permissions`",
            ),
            (PROJECT, "sandbox_mode = \"MINE\"", "`sandbox_mode`"),
            (
                PROJECT,
                "[sandbox_workspace_write]\nwritable_roots = [\"/MINE\"]",
                "`sandbox_workspace_write`",
            ),
            (
                PROJECT,
                "[profiles.MINE]\ndefault_permissions = \"MINE\"",
                "`default_permissions` under `profiles`",
            ),
            (
                PROJECT,
                "[profiles.MINE]\nsandbox_mode = \"MINE\"",
                "`sandbox_mode` under `profiles`",
            ),
            (
                PROJECT,
                "[shell_environment_policy.set]\nMINE = \"MINE\"",
                "`shell_environment_policy`",
            ),
            (
                PROJECT,
                "[tools]\nweb_search = \"MINE\"",
                "`web_search` under `tools`",
            ),
        ] {
            let table = text.parse().unwrap();
            let file = "config.toml";
            let e = check_settings(&table, Path::new("d"), whose, file, &mut Hooks::default())
                .unwrap_err();
            let start =
                format!("Tamma did not start Codex: {whose} {file} has the setting {key}, ");
            assert!(e.message.starts_with(&start), "{text}: {}", e.message);
            assert!(!e.message.contains("MINE"), "{}", e.message);
        }
    }

    #[test]
    fn only_versions_tamma_knows_are_started() {
        let refused = |said: &str| check_version(said).map_err(|e| e.message).err();
        for version in [
            "0.161.0",
            "0.161.1",
            "0.165.0",
            "0.180.0",
            "0.180.9",
            "0.180.1-alpha.2",
        ] {
            for said in [
                format!("codex-cli {version}"),
                format!("tamma_desktop/{version} (Mac OS 26.0; arm64) x"),
            ] {
                assert_eq!(refused(&said), None, "{said}");
            }
        }
        for (version, why) in [
            ("0.181.0", "is newer than Tamma knows"),
            ("0.181.0-alpha.1", "is newer than Tamma knows"),
            ("1.0.0", "is newer than Tamma knows"),
            ("0.160.1", "is too old"),
            ("0.161.0-alpha.3", "is too old"),
            ("0.0.0", "is too old"),
        ] {
            let message = refused(&format!("codex_cli_rs/{version} (x)")).unwrap();
            let start = format!("Tamma did not start Codex: this Codex ({version}) {why}; ");
            assert!(message.starts_with(&start), "{message}");
            assert!(
                message.contains("versions 0.161 to 0.180 work."),
                "{message}"
            );
            assert!(reason_only(&message).ends_with(" work."), "{message}");
        }
        for said in [
            "",
            "codex-cli",
            "codex-cli 0.180",
            "codex-cli 0.180.x",
            "codex-cli 0.180.0.1",
            "codex-cli 0.180.0-a\u{202e}b",
            "codex_cli_rs/latest (x)",
        ] {
            let message = refused(said).unwrap();
            assert!(
                message.contains("can't tell its version"),
                "{said}: {message}"
            );
            assert!(reason_only(&message).ends_with(" work."), "{message}");
        }
        assert_eq!(newest_release(), "0.180.0");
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

    #[test]
    fn managed_config_web_search_is_refused_only_when_strict_no_web() {
        let tmp = tempfile::tempdir().unwrap();
        let machine = tmp.path().join("machine");
        let cwd = tmp.path().join("project");
        std::fs::create_dir_all(&machine).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();

        // managed_config.toml with web_search = "live": refused when strict_no_web = true,
        // allowed (with log) when strict_no_web = false.
        std::fs::write(
            machine.join("managed_config.toml"),
            "web_search = \"live\"\n",
        )
        .unwrap();
        assert!(check_machine(&machine, &mut Hooks::default(), false).is_ok());
        assert!(check_machine(&machine, &mut Hooks::default(), true).is_err());

        // managed_config.toml with web_search = "disabled": allowed even when strict_no_web = true.
        std::fs::write(
            machine.join("managed_config.toml"),
            "web_search = \"disabled\"\n",
        )
        .unwrap();
        assert!(check_machine(&machine, &mut Hooks::default(), true).is_ok());

        // Person's config.toml with web_search = "live" passes (session config outranks user config).
        let layout = crate::profiles::ProfileLayout::new(tmp.path().join("providers")).unwrap();
        let mut reg = crate::registry::Registry::default();
        let inst = reg
            .create(
                crate::registry::InstanceSpec {
                    account_home: crate::registry::AccountHome::Isolated,
                    instance_id: "codex-web-test".into(),
                    driver: "codex".into(),
                    ..crate::registry::InstanceSpec::default()
                },
                1,
            )
            .unwrap()
            .clone();
        let profile = layout.ensure(&inst.instance_id, &inst.driver).unwrap();
        let env = crate::launch_env::LaunchEnv::build(&inst, &profile, &[], None);
        let ctx = DriverContext {
            instance: inst,
            env,
            profile_root: profile.root,
            cwd: Some(cwd),
            mcp_servers: Vec::new(),
            agent_pids: tamma_core::agent_pids::AgentPidRegistry::new(),
            sandbox_write_roots: Vec::new(),
            read_roots: Vec::new(),
            dial: None,
        };
        let resolved_home = codex_home(&ctx).expect("resolved CODEX_HOME");
        std::fs::create_dir_all(&resolved_home).unwrap();
        std::fs::write(resolved_home.join("config.toml"), "web_search = \"live\"\n").unwrap();
        assert!(check_with_web_gate(&ctx, &machine, false, true).is_ok());
    }
}
