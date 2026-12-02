//! Maps a shell command to the environment actions it takes and the targets it reaches.
//!
//! v1 matches `ssh <host>`, `kubectl exec|logs|debug` (with `--context`, or the current
//! context) and the database CLIs `psql`, `mysql`, `mongosh`, `redis-cli` and `sqlite3` (on a
//! file outside the working folder). Everything else returns no hits and stays on today's
//! shell rules. A simple argv split is used; a command that names one of these tools but does
//! not parse counts as the tool's riskiest action against an unknown (so `prod`) target.

use std::path::{Component, Path};

use super::{EnvAction, TargetKind};

/// A target a command reaches. `name: None` means it could not be determined (so `prod`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvTargetRef {
    pub kind: TargetKind,
    pub name: Option<String>,
}

/// One environment action a command takes against one target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvHit {
    pub action: EnvAction,
    pub target: EnvTargetRef,
}

const MAX_DEPTH: u8 = 3;

/// Every environment action `command` takes. Reads the kube config's current context only
/// when a `kubectl` command names no context.
pub fn classify_command(command: &str, cwd: Option<&Path>) -> Vec<EnvHit> {
    classify_with(command, cwd, &super::kube_current_context)
}

pub(crate) fn classify_with(
    command: &str,
    cwd: Option<&Path>,
    current_context: &dyn Fn() -> Option<String>,
) -> Vec<EnvHit> {
    let mut hits = Vec::new();
    walk(command, cwd, current_context, 0, &mut hits);
    hits
}

fn walk(
    command: &str,
    cwd: Option<&Path>,
    current_context: &dyn Fn() -> Option<String>,
    depth: u8,
    hits: &mut Vec<EnvHit>,
) {
    for segment in segments(command) {
        let Some(argv) = shlex::split(&segment) else {
            // Unparseable: if it names one of our tools, assume the worst against prod.
            if let Some(tool) = segment.split_whitespace().next().and_then(tool_of) {
                hits.push(worst(tool));
            }
            continue;
        };
        let (argv, kube_env_override) = peel(&argv);
        let Some(first) = argv.first() else { continue };
        let base = basename(first);
        if matches!(base.as_str(), "sh" | "bash" | "zsh" | "dash" | "ksh") {
            if let Some(pos) = argv.iter().position(|a| a == "-c" || a == "-lc") {
                if let Some(script) = argv.get(pos + 1) {
                    if depth < MAX_DEPTH {
                        walk(script, cwd, current_context, depth + 1, hits);
                    } else if contains_tool(script) {
                        hits.push(worst(Tool::Ssh));
                    }
                }
            }
            continue;
        }
        let Some(tool) = tool_of(first) else { continue };
        let args = &argv[1..];
        let hit = match tool {
            Tool::Ssh => ssh(args),
            Tool::Kubectl => kubectl(args, kube_env_override, current_context),
            Tool::Psql => Some(psql(args)),
            Tool::Mysql => Some(mysql(args)),
            Tool::Mongosh => Some(mongosh(args)),
            Tool::Redis => Some(redis(args)),
            Tool::Sqlite => sqlite(args, cwd),
        };
        hits.extend(hit);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tool {
    Ssh,
    Kubectl,
    Psql,
    Mysql,
    Mongosh,
    Redis,
    Sqlite,
}

fn basename(word: &str) -> String {
    let trimmed = word.trim_matches(|c| c == '\'' || c == '"');
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    let lower = base.to_ascii_lowercase();
    lower.strip_suffix(".exe").unwrap_or(&lower).to_owned()
}

fn tool_of(word: &str) -> Option<Tool> {
    Some(match basename(word).as_str() {
        "ssh" => Tool::Ssh,
        "kubectl" => Tool::Kubectl,
        "psql" => Tool::Psql,
        "mysql" | "mariadb" => Tool::Mysql,
        "mongosh" | "mongo" => Tool::Mongosh,
        "redis-cli" => Tool::Redis,
        "sqlite3" => Tool::Sqlite,
        _ => return None,
    })
}

fn contains_tool(script: &str) -> bool {
    script
        .split(|c: char| c.is_whitespace() || ";&|()`$\"'".contains(c))
        .any(|w| tool_of(w).is_some())
}

/// The riskiest action a tool can take, against an unknown target.
fn worst(tool: Tool) -> EnvHit {
    let (action, kind) = match tool {
        Tool::Ssh => (EnvAction::Shell, TargetKind::Ssh),
        Tool::Kubectl => (EnvAction::Shell, TargetKind::Kube),
        _ => (EnvAction::DbWrite, TargetKind::Db),
    };
    EnvHit {
        action,
        target: EnvTargetRef { kind, name: None },
    }
}

/// Splits on unquoted `;`, `&`, `|`, newlines, parentheses and backticks.
fn segments(command: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let (mut single, mut double, mut escaped) = (false, false, false);
    for c in command.chars() {
        if escaped {
            cur.push(c);
            escaped = false;
            continue;
        }
        match c {
            '\\' if !single => {
                escaped = true;
                cur.push(c);
            }
            '\'' if !double => {
                single = !single;
                cur.push(c);
            }
            '"' if !single => {
                double = !double;
                cur.push(c);
            }
            ';' | '&' | '|' | '\n' | '(' | ')' | '`' if !single && !double => {
                out.push(std::mem::take(&mut cur));
            }
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out.into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

fn is_env_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
}

/// Drops leading env assignments and command wrappers. Returns whether `KUBECONFIG` was set.
fn peel(argv: &[String]) -> (&[String], bool) {
    let mut i = 0;
    let mut kube = false;
    while i < argv.len() {
        let w = argv[i].as_str();
        if is_env_assignment(w) {
            kube |= w.starts_with("KUBECONFIG=");
            i += 1;
            continue;
        }
        match basename(w).as_str() {
            "env" | "sudo" | "doas" | "nohup" | "nice" | "time" | "exec" | "command" => {
                i += 1;
                while i < argv.len() && (argv[i].starts_with('-') || is_env_assignment(&argv[i])) {
                    kube |= argv[i].starts_with("KUBECONFIG=");
                    let flag = argv[i].as_str();
                    i += 1;
                    if matches!(flag, "-u" | "-g" | "-n" | "-C") && i < argv.len() {
                        i += 1;
                    }
                }
            }
            "timeout" => {
                i += 1;
                while i < argv.len() && argv[i].starts_with('-') {
                    i += 1;
                }
                i += 1;
            }
            _ => break,
        }
    }
    (argv.get(i..).unwrap_or(&[]), kube)
}

/// `[user@]host[:port]`, `ssh://[user@]host[:port]` or a URL → the lowercase host.
fn host_of(dest: &str) -> Option<String> {
    let rest = dest.split_once("://").map_or(dest, |(_, r)| r);
    let authority = rest.split(['/', '?']).next().unwrap_or(rest);
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host_port = host_port.split(',').next().unwrap_or(host_port);
    let host = if let Some(v6) = host_port.strip_prefix('[') {
        v6.split(']').next().unwrap_or(v6)
    } else {
        host_port.split(':').next().unwrap_or(host_port)
    };
    let host = host.trim();
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// Splits `args` into positionals and `(flag, value)` pairs. `value_flags` take a value
/// (attached as `--flag=v` / `-fv`, or the next word); other flags take none.
fn parse_args<'a>(
    args: &'a [String],
    value_flags: &[&str],
) -> (Vec<&'a str>, Vec<(String, Option<&'a str>)>) {
    let mut positionals = Vec::new();
    let mut flags = Vec::new();
    let mut i = 0;
    let mut only_positionals = false;
    while i < args.len() {
        let a = args[i].as_str();
        i += 1;
        if only_positionals || !a.starts_with('-') || a == "-" {
            positionals.push(a);
            continue;
        }
        if a == "--" {
            only_positionals = true;
            continue;
        }
        if let Some((name, value)) = a.split_once('=').filter(|_| a.starts_with("--")) {
            flags.push((name.to_owned(), Some(value)));
            continue;
        }
        if value_flags.contains(&a) {
            flags.push((a.to_owned(), args.get(i).map(String::as_str)));
            i += 1;
            continue;
        }
        // Short flag with an attached value (`-hdb.example`).
        if !a.starts_with("--") && a.len() > 2 {
            let short = &a[..2];
            if value_flags.contains(&short) {
                flags.push((short.to_owned(), Some(&a[2..])));
                continue;
            }
        }
        flags.push((a.to_owned(), None));
    }
    (positionals, flags)
}

fn flag<'a>(flags: &[(String, Option<&'a str>)], names: &[&str]) -> Option<&'a str> {
    flags
        .iter()
        .rev()
        .find(|(n, _)| names.contains(&n.as_str()))
        .and_then(|(_, v)| *v)
}

fn has_flag(flags: &[(String, Option<&str>)], names: &[&str]) -> bool {
    flags.iter().any(|(n, _)| names.contains(&n.as_str()))
}

fn values<'a>(flags: &[(String, Option<&'a str>)], names: &[&str]) -> Vec<&'a str> {
    flags
        .iter()
        .filter(|(n, _)| names.contains(&n.as_str()))
        .filter_map(|(_, v)| *v)
        .collect()
}

fn ssh(args: &[String]) -> Option<EnvHit> {
    const SSH_VALUE: &str = "BbcDEeFIiJLlmOoPpQRSWw";
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        i += 1;
        if a == "--" {
            break;
        }
        if let Some(opts) = a.strip_prefix('-').filter(|o| !o.is_empty()) {
            for (pos, c) in opts.char_indices() {
                if SSH_VALUE.contains(c) {
                    if pos + c.len_utf8() == opts.len() {
                        i += 1;
                    }
                    break;
                }
            }
            continue;
        }
        return Some(EnvHit {
            action: EnvAction::Shell,
            target: EnvTargetRef {
                kind: TargetKind::Ssh,
                name: host_of(a),
            },
        });
    }
    args.get(i).map(|dest| EnvHit {
        action: EnvAction::Shell,
        target: EnvTargetRef {
            kind: TargetKind::Ssh,
            name: host_of(dest),
        },
    })
}

fn kubectl(
    args: &[String],
    kube_env_override: bool,
    current_context: &dyn Fn() -> Option<String>,
) -> Option<EnvHit> {
    const KUBE_VALUE: &[&str] = &[
        "--context",
        "-n",
        "--namespace",
        "--kubeconfig",
        "--cluster",
        "--user",
        "-s",
        "--server",
        "--token",
        "--as",
        "--as-group",
        "--request-timeout",
        "-v",
        "-c",
        "--container",
        "-l",
        "--selector",
        "-f",
        "--filename",
        "-o",
        "--output",
        "--since",
        "--since-time",
        "--tail",
        "--image",
        "--target",
    ];
    let (positionals, flags) = parse_args(args, KUBE_VALUE);
    let action = match positionals.first().copied() {
        Some("exec") => EnvAction::Shell,
        Some("logs") => EnvAction::ObserveRead,
        Some("debug") => EnvAction::DebugAttach,
        _ => return None,
    };
    let name = match flag(&flags, &["--context"]) {
        Some(ctx) => Some(ctx.to_owned()),
        None if kube_env_override
            || has_flag(&flags, &["--kubeconfig", "--server", "-s", "--cluster"]) =>
        {
            None
        }
        None => current_context(),
    };
    Some(EnvHit {
        action,
        target: EnvTargetRef {
            kind: TargetKind::Kube,
            name,
        },
    })
}

fn db_hit(read: bool, host: Option<String>) -> EnvHit {
    EnvHit {
        action: if read {
            EnvAction::DbRead
        } else {
            EnvAction::DbWrite
        },
        target: EnvTargetRef {
            kind: TargetKind::Db,
            name: Some(host.unwrap_or_else(|| "localhost".to_owned())),
        },
    }
}

/// Host from a libpq URL or `key=value` conninfo string.
fn conninfo_host(s: &str) -> Option<String> {
    if s.starts_with("postgres://") || s.starts_with("postgresql://") {
        return host_of(s);
    }
    s.split_whitespace()
        .find_map(|kv| kv.strip_prefix("host="))
        .and_then(host_of)
}

fn psql(args: &[String]) -> EnvHit {
    const PSQL_VALUE: &[&str] = &[
        "-h",
        "--host",
        "-p",
        "--port",
        "-U",
        "--username",
        "-d",
        "--dbname",
        "-c",
        "--command",
        "-f",
        "--file",
        "-v",
        "--set",
        "--variable",
        "-P",
        "--pset",
        "-o",
        "--output",
        "-L",
        "--log-file",
        "-T",
        "-F",
        "-R",
    ];
    let (positionals, flags) = parse_args(args, PSQL_VALUE);
    let host = flag(&flags, &["-h", "--host"])
        .and_then(host_of)
        .or_else(|| flag(&flags, &["-d", "--dbname"]).and_then(conninfo_host))
        .or_else(|| positionals.first().and_then(|p| conninfo_host(p)));
    let commands = values(&flags, &["-c", "--command"]);
    let read = !has_flag(&flags, &["-f", "--file"])
        && (has_flag(&flags, &["-l", "--list"])
            || (!commands.is_empty() && commands.iter().all(|c| read_only_sql(c))));
    db_hit(read, host)
}

fn mysql(args: &[String]) -> EnvHit {
    const MYSQL_VALUE: &[&str] = &[
        "-h",
        "--host",
        "-P",
        "--port",
        "-u",
        "--user",
        "-D",
        "--database",
        "-e",
        "--execute",
        "-S",
        "--socket",
    ];
    let (_, flags) = parse_args(args, MYSQL_VALUE);
    let host = flag(&flags, &["-h", "--host"]).and_then(host_of);
    let commands = values(&flags, &["-e", "--execute"]);
    let read = !commands.is_empty() && commands.iter().all(|c| read_only_sql(c));
    db_hit(read, host)
}

fn mongosh(args: &[String]) -> EnvHit {
    const MONGO_VALUE: &[&str] = &[
        "--host",
        "--port",
        "-u",
        "--username",
        "-p",
        "--password",
        "--eval",
        "-f",
        "--file",
        "--authenticationDatabase",
    ];
    let (positionals, flags) = parse_args(args, MONGO_VALUE);
    let host = flag(&flags, &["--host"]).and_then(host_of).or_else(|| {
        positionals
            .first()
            .filter(|p| p.starts_with("mongodb://") || p.starts_with("mongodb+srv://"))
            .and_then(|p| host_of(p))
    });
    let evals = values(&flags, &["--eval"]);
    let read = !has_flag(&flags, &["-f", "--file"])
        && positionals.len() <= 1
        && !evals.is_empty()
        && evals.iter().all(|e| read_only_mongo(e));
    db_hit(read, host)
}

fn redis(args: &[String]) -> EnvHit {
    const REDIS_VALUE: &[&str] = &[
        "-h", "-p", "-s", "-a", "-u", "-n", "-r", "-i", "-d", "--user", "--pass",
    ];
    let (positionals, flags) = parse_args(args, REDIS_VALUE);
    let host = flag(&flags, &["-h"])
        .and_then(host_of)
        .or_else(|| flag(&flags, &["-u"]).and_then(host_of));
    const READ: &[&str] = &[
        "get",
        "mget",
        "keys",
        "scan",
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
        "info",
        "ping",
        "dbsize",
        "xrange",
        "xlen",
    ];
    let read = positionals
        .first()
        .is_some_and(|c| READ.contains(&c.to_ascii_lowercase().as_str()));
    db_hit(read, host)
}

/// A file inside the working folder (or in memory) is local, so not matched.
fn local_file(path: &str, cwd: Option<&Path>) -> bool {
    if path == ":memory:" || path.is_empty() {
        return true;
    }
    let p = Path::new(path);
    if p.components().any(|c| c == Component::ParentDir) {
        return false;
    }
    if p.is_relative() {
        return !path.starts_with('~') && !path.contains(':');
    }
    cwd.is_some_and(|cwd| p.starts_with(cwd))
}

fn sqlite(args: &[String], cwd: Option<&Path>) -> Option<EnvHit> {
    const SQLITE_VALUE: &[&str] = &[
        "-cmd",
        "-init",
        "-separator",
        "-newline",
        "-nullvalue",
        "-vfs",
    ];
    let (positionals, flags) = parse_args(args, SQLITE_VALUE);
    let file = positionals.first().copied().unwrap_or("");
    if local_file(file, cwd) {
        return None;
    }
    let read = has_flag(&flags, &["-readonly", "--readonly"])
        || (!has_flag(&flags, &["-cmd", "-init"])
            && positionals.len() == 2
            && read_only_sql(positionals[1]));
    Some(EnvHit {
        action: if read {
            EnvAction::DbRead
        } else {
            EnvAction::DbWrite
        },
        target: EnvTargetRef {
            kind: TargetKind::Db,
            name: Some(file.to_owned()),
        },
    })
}

/// One clearly read-only SQL statement (or a psql `\d` / `\l` listing).
pub(crate) fn read_only_sql(sql: &str) -> bool {
    let s = sql.trim().trim_end_matches(';').trim().to_ascii_lowercase();
    if s.is_empty() || s.contains(';') {
        return false;
    }
    if s.starts_with("\\d") || s.starts_with("\\l") {
        return !s[1..].contains('\\');
    }
    const WRITE: &[&str] = &[
        "insert", "update", "delete", "drop", "alter", "create", "truncate", "grant", "revoke",
        "copy", "into", "call", "do", "vacuum", "merge", "replace", "lock", "set", "reindex",
        "cluster", "refresh", "analyze", "load", "rename", "upsert", "execute", "exec", "prepare",
        "attach", "detach", "pragma", "flush", "kill", "shutdown", "handler", "begin", "commit",
    ];
    let mut words = s
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty());
    words
        .next()
        .is_some_and(|w| matches!(w, "select" | "show" | "explain" | "describe" | "desc"))
        && !words.any(|w| WRITE.contains(&w))
}

fn read_only_mongo(js: &str) -> bool {
    let s = js.to_ascii_lowercase();
    const WRITE: &[&str] = &[
        "insert",
        "update",
        "delete",
        "remove",
        "drop",
        "replace",
        "create",
        "rename",
        "bulkwrite",
        "findandmodify",
        "findoneand",
        "$out",
        "$merge",
        "eval",
        "shutdown",
        "runcommand",
        "admincommand",
    ];
    const READ: &[&str] = &[
        ".find(",
        ".findone(",
        ".count",
        ".estimateddocumentcount(",
        ".aggregate(",
        ".distinct(",
        "getcollectionnames(",
        ".stats(",
        "show ",
    ];
    READ.iter().any(|r| s.contains(r)) && !WRITE.iter().any(|w| s.contains(w))
}
