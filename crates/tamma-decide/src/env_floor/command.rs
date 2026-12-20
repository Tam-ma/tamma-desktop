//! Maps a shell command to the environment actions it takes and the targets it reaches.
//!
//! **Fail-closed, positive matching.** Parsing shell to find what a command reaches always
//! leaks, so this module does not try:
//!
//! 1. **Detection.** If the command text names a v1 tool (`ssh`, `kubectl`, `psql`, `mysql`,
//!    `mariadb`, `mongosh`, `redis-cli`, `sqlite3`) as a word *anywhere* (inside quotes,
//!    `$(…)`, backticks, `-c` strings, after `xargs`…), the command is in scope. Quotes and
//!    backslashes are also removed before a second scan, so `s''sh` and `s\sh` count.
//! 2. **Not identified.** An in-scope command that is not an allowlisted form (or names no
//!    target) is the riskiest action of each tool it names against an unknown target, and the
//!    floor makes it **always a person** (never automatic, never refused outright): a person can
//!    still allow `grep kubectl README`, and a disguised `ssh prod` cannot run without one.
//! 3. **Identified** only when the whole command is one simple command (no wrappers, env
//!    assignments, substitutions, compound syntax, redirects, pipes, globs or escapes) of an
//!    exact allowlisted form naming one target, and that is the only tool it names. The target
//!    then takes its label (prod when unlabeled) and the floor table applies as is.
//! 4. **Reads.** A database command is a read only when its statement is a trivially
//!    verifiable single read. Anything else is a write.
//!
//! Commands that name none of the tools return no hits and keep today's shell rules.

use std::path::{Component, Path, PathBuf};

use super::{EnvAction, TargetKind};

/// A target a command reaches. `name: None` means it was not positively identified (always a
/// person). `local`
/// marks a target known to be on this computer inside the project (a project `sqlite3` file).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvTargetRef {
    pub kind: TargetKind,
    pub name: Option<String>,
    pub local: bool,
}

/// One environment action a command takes against one target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvHit {
    pub action: EnvAction,
    pub target: EnvTargetRef,
}

/// Facts from this process the exact forms depend on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ambient {
    /// The kube config's current context, only when `KUBECONFIG` is unset and the default
    /// file names one.
    pub current_context: Option<String>,
    /// `KUBECONFIG` is set: even a named context may come from another file.
    pub kube_env: bool,
    /// Any `PG*` / `MYSQL*` variable is set (it can redirect a database CLI).
    pub db_env: bool,
}

impl Ambient {
    /// Reads the process environment (and the default kube config when `kube` is set), through
    /// [`crate::matrix::host_disk`]: a reader gone offline sees none.
    pub fn from_process(kube: bool) -> Self {
        let db_env = crate::matrix::host_disk::vars_os()
            .into_iter()
            .any(|(k, _)| {
                let k = k.to_string_lossy().to_ascii_uppercase();
                k.starts_with("PG") || k.starts_with("MYSQL")
            });
        let kube_override = crate::matrix::host_disk::var_os("KUBECONFIG").is_some();
        let current_context = if kube && !kube_override {
            super::kube_current_context()
        } else {
            None
        };
        Ambient {
            current_context,
            kube_env: kube_override,
            db_env,
        }
    }
}

/// Where the command runs.
#[derive(Debug, Clone, Copy, Default)]
pub struct Place<'a> {
    /// The project folder (canonical), if known.
    pub project: Option<&'a Path>,
    /// The folder relative paths resolve against (the request's own `cwd`, else the project).
    pub cwd: Option<&'a Path>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Tool {
    Ssh,
    Kubectl,
    Psql,
    Mysql,
    Mongosh,
    Redis,
    Sqlite,
}

const TOOLS: &[(&str, Tool)] = &[
    ("ssh", Tool::Ssh),
    ("kubectl", Tool::Kubectl),
    ("psql", Tool::Psql),
    ("mysql", Tool::Mysql),
    ("mariadb", Tool::Mysql),
    ("mongosh", Tool::Mongosh),
    ("redis-cli", Tool::Redis),
    ("sqlite3", Tool::Sqlite),
];

fn tool_named(word: &str) -> Option<Tool> {
    let w = word.to_ascii_lowercase();
    TOOLS.iter().find(|(n, _)| *n == w).map(|(_, t)| *t)
}

/// Every tool word in `text`, repeats kept.
fn scan(text: &str) -> Vec<Tool> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .filter_map(tool_named)
        .collect()
}

/// The command as written, and with quotes and backslashes removed (so `s'sh'` reads `ssh`).
fn spellings(command: &str) -> [String; 2] {
    let spliced: String = command
        .chars()
        .filter(|c| !matches!(c, '\\' | '\'' | '"'))
        .collect();
    [command.to_owned(), spliced]
}

/// Every v1 tool the command text names as a word, anywhere.
pub(crate) fn mentioned_tools(command: &str) -> Vec<Tool> {
    let mut out: Vec<Tool> = spellings(command).iter().flat_map(|t| scan(t)).collect();
    out.sort();
    out.dedup();
    out
}

/// True when one tool is named more than once (`ssh dev-box ssh prod …`).
fn repeats_a_tool(command: &str) -> bool {
    spellings(command).iter().any(|text| {
        let mut tools = scan(text);
        let n = tools.len();
        tools.sort();
        tools.dedup();
        tools.len() < n
    })
}

/// True when the command text names any v1 tool.
pub fn mentions_tool(command: &str) -> bool {
    !mentioned_tools(command).is_empty()
}

/// The riskiest action a tool can take, against an unknown (so prod) target.
fn worst(tool: Tool) -> EnvHit {
    let (action, kind) = match tool {
        Tool::Ssh => (EnvAction::Shell, TargetKind::Ssh),
        Tool::Kubectl => (EnvAction::Shell, TargetKind::Kube),
        _ => (EnvAction::DbWrite, TargetKind::Db),
    };
    EnvHit {
        action,
        target: EnvTargetRef {
            kind,
            name: None,
            local: false,
        },
    }
}

/// Every environment action `command` takes, reading this process's environment.
pub fn classify_command(command: &str, place: Place<'_>) -> Vec<EnvHit> {
    let tools = mentioned_tools(command);
    if tools.is_empty() {
        return Vec::new();
    }
    let ambient = Ambient::from_process(tools.contains(&Tool::Kubectl));
    classify_with(command, place, &ambient)
}

pub(crate) fn classify_with(command: &str, place: Place<'_>, ambient: &Ambient) -> Vec<EnvHit> {
    let tools = mentioned_tools(command);
    if tools.is_empty() {
        return Vec::new();
    }
    if let ([tool], false) = (tools.as_slice(), repeats_a_tool(command)) {
        if let Some(hit) = simple_argv(command)
            .filter(|argv| argv.first().and_then(|w| tool_exact(w)) == Some(*tool))
            .and_then(|argv| exact_form(*tool, &argv[1..], place, ambient))
        {
            return vec![hit];
        }
    }
    tools.into_iter().map(worst).collect()
}

/// The first word must be the bare tool name: no path, no wrapper.
fn tool_exact(word: &str) -> Option<Tool> {
    TOOLS.iter().find(|(n, _)| *n == word).map(|(_, t)| *t)
}

/// The argv of a single simple command, or `None` for anything else: substitutions,
/// variables, escapes, compound syntax, redirects, pipes, globs, comments or newlines.
pub(crate) fn simple_argv(command: &str) -> Option<Vec<String>> {
    if command
        .chars()
        .any(|c| matches!(c, '\n' | '\r' | '`' | '$' | '\\') || c.is_control())
    {
        return None;
    }
    let (mut single, mut double) = (false, false);
    for c in command.chars() {
        match c {
            '\'' if !double => single = !single,
            '"' if !single => double = !double,
            ';' | '&' | '|' | '<' | '>' | '(' | ')' | '{' | '}' | '!' | '#' | '*' | '?' | '['
            | ']' | '~'
                if !single && !double =>
            {
                return None
            }
            _ => {}
        }
    }
    if single || double {
        return None;
    }
    let argv = shlex::split(command)?;
    (!argv.is_empty()).then_some(argv)
}

fn plain(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 253
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        && !v.starts_with('-')
}

fn digits(v: &str) -> bool {
    !v.is_empty() && v.len() <= 6 && v.chars().all(|c| c.is_ascii_digit())
}

fn named(kind: TargetKind, action: EnvAction, name: String) -> EnvHit {
    EnvHit {
        action,
        target: EnvTargetRef {
            kind,
            name: Some(name.to_ascii_lowercase()),
            local: false,
        },
    }
}

fn exact_form(tool: Tool, args: &[String], place: Place<'_>, ambient: &Ambient) -> Option<EnvHit> {
    match tool {
        Tool::Ssh => ssh(args),
        Tool::Kubectl => kubectl(args, ambient),
        Tool::Psql if !ambient.db_env => psql(args),
        Tool::Mysql if !ambient.db_env => mysql(args),
        Tool::Mongosh => mongosh(args),
        Tool::Redis => redis(args),
        Tool::Sqlite => sqlite(args, place),
        Tool::Psql | Tool::Mysql => None,
    }
}

/// Pulls the value of `--name=v` or `name v` forms. Returns `(value, consumed)`.
fn value<'a>(args: &'a [String], i: usize, names: &[&str]) -> Option<(&'a str, usize)> {
    let a = args[i].as_str();
    for n in names {
        if a == *n {
            return args.get(i + 1).map(|v| (v.as_str(), 2));
        }
        if n.starts_with("--") {
            if let Some(v) = a.strip_prefix(n).and_then(|r| r.strip_prefix('=')) {
                return Some((v, 1));
            }
        }
    }
    None
}

/// `ssh [-p N] [-l user] [user@]host [cmd…]`.
fn ssh(args: &[String]) -> Option<EnvHit> {
    let mut i = 0;
    while i < args.len() && args[i].starts_with('-') {
        match args[i].as_str() {
            "-p" if args.get(i + 1).is_some_and(|v| digits(v)) => i += 2,
            "-l" if args.get(i + 1).is_some_and(|v| plain(v)) => i += 2,
            _ => return None,
        }
    }
    let dest = args.get(i)?;
    // Options after the destination are still read by ssh (`ssh box -o HostName=prod`).
    if args
        .get(i + 1)
        .is_some_and(|a| a.starts_with('-') && a != "--")
    {
        return None;
    }
    let host = match dest.rsplit_once('@') {
        Some((user, host)) if plain(user) => host,
        Some(_) => return None,
        None => dest.as_str(),
    };
    plain(host).then(|| named(TargetKind::Ssh, EnvAction::Shell, host.to_owned()))
}

/// Flags that point `kubectl` somewhere other than the named context.
const KUBE_REDIRECT: &[&str] = &[
    "--server",
    "--cluster",
    "--kubeconfig",
    "--user",
    "--token",
    "--context",
    "--as",
    "--as-group",
    "--as-uid",
    "--username",
    "--password",
    "--certificate-authority",
    "--client-certificate",
    "--client-key",
    "--tls-server-name",
    "--insecure-skip-tls-verify",
];

/// `kubectl [--context <ctx>] (exec|logs|debug) …`, with no other global flag.
fn kubectl(args: &[String], ambient: &Ambient) -> Option<EnvHit> {
    if ambient.kube_env {
        return None;
    }
    let (ctx, rest) = match args.first().map(String::as_str) {
        Some("--context") => (Some(args.get(1)?.as_str()), args.get(2..)?),
        Some(a) if a.starts_with("--context=") => (Some(&a["--context=".len()..]), &args[1..]),
        _ => (None, args),
    };
    let action = match rest.first().map(String::as_str)? {
        "exec" => EnvAction::Shell,
        "logs" => EnvAction::ObserveRead,
        "debug" => EnvAction::DebugAttach,
        _ => return None,
    };
    for a in rest[1..].iter().take_while(|a| a.as_str() != "--") {
        let name = a.split('=').next().unwrap_or(a);
        if KUBE_REDIRECT.contains(&name) || (a.starts_with("-s") && !a.starts_with("--")) {
            return None;
        }
    }
    let ctx = match ctx {
        Some(c) => c.to_owned(),
        None => ambient.current_context.clone()?,
    };
    plain(&ctx).then(|| named(TargetKind::Kube, action, ctx))
}

/// Host from `scheme://[user@]host[:port][/db]`: no query, no host list, no IPv6 brackets.
fn url_host(url: &str, schemes: &[&str]) -> Option<String> {
    let rest = schemes.iter().find_map(|s| url.strip_prefix(s))?;
    if rest.contains(['?', ',', '[', ']', '%']) {
        return None;
    }
    let authority = rest.split('/').next()?;
    let host_port = match authority.rsplit_once('@') {
        Some((_, h)) => h,
        None => authority,
    };
    let (host, port) = match host_port.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (host_port, None),
    };
    if port.is_some_and(|p| !digits(p)) || !plain(host) {
        return None;
    }
    Some(host.to_owned())
}

fn db_hit(host: Option<String>, read: bool) -> Option<EnvHit> {
    let action = if read {
        EnvAction::DbRead
    } else {
        EnvAction::DbWrite
    };
    Some(named(TargetKind::Db, action, host?))
}

/// One host from `-h`/`--host` and/or a URL; both, or neither, is unknown.
fn one_host(flag: Option<&str>, url: Option<String>) -> Option<String> {
    match (flag, url) {
        (Some(h), None) if plain(h) => Some(h.to_owned()),
        (None, Some(h)) => Some(h),
        _ => None,
    }
}

/// `psql` with only `-h/-p/-U/-d/-c` and output flags, plus at most a `postgres://` URL or a
/// database name.
fn psql(args: &[String]) -> Option<EnvHit> {
    let (mut host, mut url, mut commands) = (None, None, Vec::new());
    let mut positionals = 0;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if let Some((v, n)) = value(args, i, &["-h", "--host"]) {
            if host.replace(v).is_some() {
                return None;
            }
            i += n;
        } else if let Some((v, n)) = value(args, i, &["-p", "--port"]) {
            digits(v).then_some(())?;
            i += n;
        } else if let Some((v, n)) = value(args, i, &["-U", "--username", "-d", "--dbname"]) {
            plain(v).then_some(())?;
            i += n;
        } else if let Some((v, n)) = value(args, i, &["-c", "--command"]) {
            commands.push(v);
            i += n;
        } else if matches!(
            a,
            "-t" | "-A" | "-X" | "-q" | "--tuples-only" | "--no-align" | "--no-psqlrc" | "--quiet"
        ) {
            i += 1;
        } else if a.starts_with('-') {
            return None;
        } else {
            positionals += 1;
            if positionals > 2 {
                return None;
            }
            if a.contains("://") {
                if url.is_some() {
                    return None;
                }
                url = Some(url_host(a, &["postgres://", "postgresql://"])?);
            } else {
                plain(a).then_some(())?;
            }
            i += 1;
        }
    }
    let read = matches!(commands.as_slice(), [sql] if strict_read_sql(sql));
    db_hit(one_host(host, url), read)
}

/// `mysql` with only `-h/-P/-u/-D/-e`, `-p` (prompt) and output flags, plus a database name.
fn mysql(args: &[String]) -> Option<EnvHit> {
    let (mut host, mut commands, mut positionals) = (None, Vec::new(), 0);
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if let Some((v, n)) = value(args, i, &["-h", "--host"]) {
            if host.replace(v).is_some() {
                return None;
            }
            i += n;
        } else if let Some((v, n)) = value(args, i, &["-P", "--port"]) {
            digits(v).then_some(())?;
            i += n;
        } else if let Some((v, n)) = value(args, i, &["-u", "--user", "-D", "--database"]) {
            plain(v).then_some(())?;
            i += n;
        } else if let Some((v, n)) = value(args, i, &["-e", "--execute"]) {
            commands.push(v);
            i += n;
        } else if matches!(a, "-p" | "-N" | "-B" | "--batch" | "--skip-column-names") {
            i += 1;
        } else if a.starts_with('-') {
            return None;
        } else {
            positionals += 1;
            (positionals == 1 && plain(a)).then_some(())?;
            i += 1;
        }
    }
    let read = matches!(commands.as_slice(), [sql] if strict_read_sql(sql));
    db_hit(one_host(host, None), read)
}

/// `mongosh` with a `mongodb://` URL or `--host`, `--port`, `--quiet`, `--norc` and one `--eval`.
fn mongosh(args: &[String]) -> Option<EnvHit> {
    let (mut host, mut url, mut evals) = (None, None, Vec::new());
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if let Some((v, n)) = value(args, i, &["--host"]) {
            if host.replace(v).is_some() {
                return None;
            }
            i += n;
        } else if let Some((v, n)) = value(args, i, &["--port"]) {
            digits(v).then_some(())?;
            i += n;
        } else if let Some((v, n)) = value(args, i, &["--eval"]) {
            evals.push(v);
            i += n;
        } else if matches!(a, "--quiet" | "--norc") {
            i += 1;
        } else if a.starts_with('-') || url.is_some() {
            return None;
        } else {
            url = Some(url_host(a, &["mongodb://", "mongodb+srv://"])?);
            i += 1;
        }
    }
    let read = matches!(evals.as_slice(), [js] if strict_read_mongo(js));
    db_hit(one_host(host, url), read)
}

const REDIS_READ: &[&str] = &[
    "get",
    "mget",
    "exists",
    "ttl",
    "pttl",
    "type",
    "strlen",
    "hget",
    "hgetall",
    "hkeys",
    "hvals",
    "hlen",
    "hmget",
    "hexists",
    "lrange",
    "llen",
    "lindex",
    "smembers",
    "scard",
    "sismember",
    "zrange",
    "zcard",
    "zscore",
    "zrank",
    "dbsize",
    "ping",
    "xlen",
];

/// `redis-cli -h host [-p N] [-n db] [command args…]`.
fn redis(args: &[String]) -> Option<EnvHit> {
    let mut host = None;
    let mut i = 0;
    while i < args.len() && args[i].starts_with('-') {
        match args[i].as_str() {
            "-h" => {
                if host.replace(args.get(i + 1)?.as_str()).is_some() {
                    return None;
                }
            }
            "-p" | "-n" => digits(args.get(i + 1)?).then_some(())?,
            _ => return None,
        }
        i += 2;
    }
    let read = args
        .get(i)
        .is_some_and(|c| REDIS_READ.contains(&c.to_ascii_lowercase().as_str()))
        && args[i + 1..].iter().all(|a| plain(a) || a.contains(':'));
    db_hit(one_host(host, None), read)
}

/// Normalizes `p` without touching the disk (`.` dropped, `..` popped).
fn lexical(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// Resolves `file` (following symlinks where it exists) against the command's folder.
fn resolve(file: &str, place: Place<'_>) -> Option<PathBuf> {
    let p = Path::new(file);
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        place.cwd.or(place.project)?.join(p)
    };
    if let Ok(c) = tamma_core::paths::canonicalize(&joined) {
        return Some(c);
    }
    let parent = joined.parent()?;
    let name = joined.file_name()?;
    Some(match tamma_core::paths::canonicalize(parent) {
        Ok(dir) => dir.join(name),
        Err(_) => lexical(&joined),
    })
}

/// `sqlite3 [-readonly|-json|-csv|-header|-column|-line] FILE [SQL]`. A file inside the
/// project is local; any other file is a target named by its full path.
fn sqlite(args: &[String], place: Place<'_>) -> Option<EnvHit> {
    let mut i = 0;
    while i < args.len() && args[i].starts_with('-') {
        if !matches!(
            args[i].as_str(),
            "-readonly" | "-json" | "-csv" | "-header" | "-column" | "-line"
        ) {
            return None;
        }
        i += 1;
    }
    let file = args.get(i)?;
    // `ATTACH`, `.open` and other dot commands reach files other than the one named.
    if args[i..].iter().enumerate().any(|(n, a)| {
        let a = a.to_ascii_lowercase();
        a.contains(".open")
            || (n > 0 && a.trim_start().starts_with('.'))
            || a.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .any(|w| w == "attach")
    }) {
        return None;
    }
    let sql = match &args[i + 1..] {
        [] => None,
        [sql] => Some(sql.as_str()),
        _ => return None,
    };
    if file.contains(':') {
        return None;
    }
    let path = resolve(file, place)?;
    let read = sql.is_some_and(strict_read_sql);
    let action = if read {
        EnvAction::DbRead
    } else {
        EnvAction::DbWrite
    };
    let project = place
        .project
        .and_then(|p| tamma_core::paths::canonicalize(p).ok());
    let local = project.is_some_and(|root| path.starts_with(root));
    Some(EnvHit {
        action,
        target: EnvTargetRef {
            kind: TargetKind::Db,
            name: Some(path.to_string_lossy().into_owned()),
            local,
        },
    })
}

/// A single `select …` / `show …` statement with no function call but `count(*)`, no
/// comments, no escapes and no write word. Anything else is a write.
pub(crate) fn strict_read_sql(sql: &str) -> bool {
    let s = sql.trim();
    let s = s.strip_suffix(';').unwrap_or(s).trim().to_ascii_lowercase();
    if s.is_empty()
        || s.contains([';', '\\', '`', '"', '#'])
        || s.contains("--")
        || s.contains("/*")
    {
        return false;
    }
    let s = s.replace("count(*)", "count_all");
    if s.contains(['(', ')']) {
        return false;
    }
    const WRITE: &[&str] = &[
        "into",
        "for",
        "update",
        "insert",
        "delete",
        "lock",
        "set",
        "call",
        "do",
        "merge",
        "replace",
        "drop",
        "create",
        "alter",
        "truncate",
        "grant",
        "revoke",
        "copy",
        "execute",
        "exec",
        "load",
        "outfile",
        "dumpfile",
        "attach",
        "detach",
        "pragma",
        "vacuum",
        "analyze",
        "kill",
        "flush",
        "shutdown",
        "handler",
        "begin",
        "commit",
        "rollback",
        "savepoint",
        "prepare",
        "listen",
        "notify",
        "reset",
        "discard",
        "refresh",
        "reindex",
        "cluster",
    ];
    let mut words = s
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty());
    words.next().is_some_and(|w| w == "select" || w == "show") && !words.any(|w| WRITE.contains(&w))
}

/// `db.<collection>.(find|findOne|countDocuments|estimatedDocumentCount)(<filter>)` where the
/// filter has no calls, operators, statements or escapes.
pub(crate) fn strict_read_mongo(js: &str) -> bool {
    let s = js.trim();
    let Some(rest) = s.strip_prefix("db.") else {
        return false;
    };
    let Some((collection, rest)) = rest.split_once('.') else {
        return false;
    };
    if collection.is_empty()
        || !collection
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return false;
    }
    let Some((method, rest)) = rest.split_once('(') else {
        return false;
    };
    let Some(filter) = rest.strip_suffix(')') else {
        return false;
    };
    matches!(
        method,
        "find" | "findOne" | "countDocuments" | "estimatedDocumentCount"
    ) && !filter.contains(['(', ')', '$', ';', '`', '\\', '\n'])
}
