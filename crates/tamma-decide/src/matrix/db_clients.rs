//! What a local database client's command reaches and does, read from its words: the facts
//! `db.read.local` (20) and `db.write.local` (50) need (`db.env`, `sql.class`).
//!
//! `db.env` is `local` only for a database file in the run folder (`sqlite3`, whose path the
//! form checks) or an explicit loopback host (`psql -h localhost`, `redis-cli -h 127.0.0.1`)
//! with nothing in the environment that could send the client elsewhere. `sql.class` is
//! `read` or `write` only for statements that touch no file, program or other database.
//! Anything else is left unknown, and the matrix's worst case (`production`, `drop`) asks.

use super::inherited_env::InheritedEnv;

/// The clients read here.
pub(crate) const CLIENTS: &[&str] = &["sqlite3", "psql", "redis-cli"];

/// Loopback host names a client may be pointed at.
const LOOPBACK: &[&str] = &["localhost", "127.0.0.1", "::1"];

/// Variables that point `psql` at another host, service or settings file.
const PG_STEERING: &[&str] = &[
    "PGHOST",
    "PGHOSTADDR",
    "PGSERVICE",
    "PGSERVICEFILE",
    "PGSYSCONFDIR",
    "PGOPTIONS",
    "PGDATABASE",
];

/// Variables that point `redis-cli` elsewhere.
const REDIS_STEERING: &[&str] = &["REDISCLI_RCFILE", "REDISCLI_AUTH"];

/// The facts for one client command: `(db.env, sql.class)`, each `None` when not settled.
pub(crate) fn facts(
    cmd0: &str,
    argv: &[String],
    env: &InheritedEnv,
    cmd_env: &[(String, String)],
) -> (Option<&'static str>, Option<&'static str>) {
    let set = |names: &[&str]| {
        names
            .iter()
            .any(|n| env.may_be_set(n) || cmd_env.iter().any(|(k, _)| k == n))
    };
    match cmd0 {
        "sqlite3" => {
            let positionals: Vec<&String> = argv
                .iter()
                .skip(1)
                .filter(|a| !a.starts_with('-'))
                .collect();
            let class = positionals.get(1).and_then(|sql| sqlite_class(sql));
            (Some("local"), class)
        }
        "psql" => {
            let host = value_of(argv, &["-h", "--host"]);
            let dbname = value_of(argv, &["-d", "--dbname"]);
            let local = host.is_some_and(|h| LOOPBACK.contains(&h))
                && dbname.is_none_or(|d| !d.contains(['=', '/', ':', '@']))
                && !set(PG_STEERING);
            let class = value_of(argv, &["-c", "--command"]).and_then(sql_class);
            (local.then_some("local"), class)
        }
        "redis-cli" => {
            let host = value_of(argv, &["-h"]);
            let local = host.is_some_and(|h| LOOPBACK.contains(&h))
                && !argv.iter().any(|a| a == "-u" || a.starts_with("redis://"))
                && !set(REDIS_STEERING);
            let class = redis_command(argv).and_then(redis_class);
            (local.then_some("local"), class)
        }
        _ => (None, None),
    }
}

/// The value of the first of `names` in `argv`: separate (`-h x`), `=`-joined (`--host=x`) or,
/// for a one-letter name, attached (`-hx`).
fn value_of<'a>(argv: &'a [String], names: &[&str]) -> Option<&'a str> {
    let mut words = argv.iter().skip(1);
    while let Some(word) = words.next() {
        for name in names {
            if word == name {
                return words.next().map(String::as_str);
            }
            if let Some(v) = word.strip_prefix(name) {
                if let Some(v) = v.strip_prefix('=') {
                    return Some(v);
                }
                if name.len() == 2 && !name.starts_with("--") && !v.is_empty() {
                    return Some(v);
                }
            }
        }
    }
    None
}

/// `redis-cli`'s command word: the first word that is not an option or an option's value.
fn redis_command(argv: &[String]) -> Option<&str> {
    let mut words = argv.iter().skip(1);
    while let Some(word) = words.next() {
        // The options that take a value: the server's URL, address, port, database, password,
        // user and socket.
        if matches!(
            word.as_str(),
            "-h" | "-p" | "-n" | "-u" | "-a" | "-s" | "--user" | "--pass"
        ) {
            words.next();
        } else if !word.starts_with('-') {
            return Some(word);
        }
    }
    None
}

/// How a `redis-cli` command changes the database: a read, a write, or `drop` for one that
/// empties it. Any other command (`CONFIG`, `MODULE`, `EVAL`, `SAVE`, `REPLICAOF`, `MIGRATE`,
/// `DEBUG`, `SHUTDOWN`) can reach files, code or other servers, and is not settled.
fn redis_class(command: &str) -> Option<&'static str> {
    const READ: &[&str] = &[
        "GET",
        "MGET",
        "KEYS",
        "SCAN",
        "TTL",
        "PTTL",
        "EXISTS",
        "TYPE",
        "STRLEN",
        "HGET",
        "HMGET",
        "HGETALL",
        "HKEYS",
        "HVALS",
        "HLEN",
        "HEXISTS",
        "LRANGE",
        "LLEN",
        "LINDEX",
        "SMEMBERS",
        "SISMEMBER",
        "SCARD",
        "ZRANGE",
        "ZCARD",
        "ZSCORE",
        "ZRANK",
        "XRANGE",
        "XLEN",
        "XINFO",
        "PING",
        "INFO",
        "DBSIZE",
    ];
    const WRITE: &[&str] = &[
        "SET", "SETEX", "SETNX", "MSET", "DEL", "UNLINK", "EXPIRE", "PEXPIRE", "PERSIST", "INCR",
        "INCRBY", "DECR", "DECRBY", "APPEND", "HSET", "HDEL", "HINCRBY", "LPUSH", "RPUSH", "LPOP",
        "RPOP", "LREM", "LTRIM", "SADD", "SREM", "ZADD", "ZREM", "ZINCRBY", "XADD", "XDEL",
        "PUBLISH", "RENAME",
    ];
    let upper = command.to_ascii_uppercase();
    if READ.contains(&upper.as_str()) {
        Some("read")
    } else if WRITE.contains(&upper.as_str()) {
        Some("write")
    } else if matches!(upper.as_str(), "FLUSHDB" | "FLUSHALL") {
        Some("drop")
    } else {
        None
    }
}

/// `sqlite3`'s SQL: as [`sql_class`], with no dot-command (`.shell`, `.output`, `.read`,
/// `.load`, `.import`): one is not SQL, and several reach files or programs.
fn sqlite_class(sql: &str) -> Option<&'static str> {
    if sql.lines().any(|l| l.trim_start().starts_with('.')) {
        return None;
    }
    sql_class(sql)
}

/// How SQL changes the database, by its worst statement: `read` (`SELECT`, `EXPLAIN`,
/// `SHOW`, a `PRAGMA` that sets nothing), `write` (`INSERT`, and `UPDATE`/`DELETE` with a
/// `WHERE`), `schema` (`CREATE`, `ALTER`), or `drop` (`DROP`, `TRUNCATE`, `UPDATE`/`DELETE`
/// with no `WHERE`). `None` for anything else, a backslash (a `psql` meta-command), or a word
/// that reaches a file, a program or another database (`COPY`, `ATTACH`, `load_extension`,
/// `writefile`, `lo_export`, `pg_read_file`, `dblink`, `VACUUM INTO`).
pub(crate) fn sql_class(sql: &str) -> Option<&'static str> {
    const REACHES: &[&str] = &[
        "COPY",
        "PROGRAM",
        "ATTACH",
        "DETACH",
        "LOAD_EXTENSION",
        "WRITEFILE",
        "READFILE",
        "EDIT",
        "FTS3_TOKENIZER",
        "LO_IMPORT",
        "LO_EXPORT",
        "LO_FROM_BYTEA",
        "PG_READ_FILE",
        "PG_READ_BINARY_FILE",
        "PG_LS_DIR",
        "PG_STAT_FILE",
        "DBLINK",
        "DBLINK_EXEC",
        "VACUUM",
        "EXTENSION",
        "FUNCTION",
        "PROCEDURE",
        "TRIGGER",
        "GRANT",
        "REVOKE",
    ];
    if sql.contains('\\') || sql.trim().is_empty() {
        return None;
    }
    let upper = sql.to_ascii_uppercase();
    let words = |s: &str| {
        s.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .filter(|w| !w.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    if words(&upper).iter().any(|w| REACHES.contains(&w.as_str())) {
        return None;
    }
    let rank = |c: &str| match c {
        "read" => 0,
        "write" => 1,
        "schema" => 2,
        _ => 3,
    };
    let mut worst: Option<&'static str> = None;
    for statement in upper.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        let w = words(statement);
        let class = match w.first().map(String::as_str)? {
            "SELECT" | "EXPLAIN" | "SHOW" | "VALUES" => "read",
            "PRAGMA" if !statement.contains('=') && !statement.contains('(') => "read",
            "WITH"
                if !w
                    .iter()
                    .any(|x| matches!(x.as_str(), "INSERT" | "UPDATE" | "DELETE")) =>
            {
                "read"
            }
            "INSERT" => "write",
            "UPDATE" | "DELETE" if w.iter().any(|x| x == "WHERE") => "write",
            "UPDATE" | "DELETE" | "DROP" | "TRUNCATE" => "drop",
            "CREATE" | "ALTER" => "schema",
            _ => return None,
        };
        if worst.is_none_or(|old| rank(class) > rank(old)) {
            worst = Some(class);
        }
    }
    worst
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(command: &str) -> Vec<String> {
        shlex::split(command).unwrap_or_default()
    }

    #[test]
    fn sql_is_classed_by_its_worst_statement_and_reaching_words_are_not_settled() {
        for (sql, want) in [
            ("SELECT * FROM users", Some("read")),
            ("select 1; explain select 2", Some("read")),
            ("PRAGMA table_info(users)", None),
            ("PRAGMA foreign_keys", Some("read")),
            ("INSERT INTO t VALUES (1)", Some("write")),
            ("UPDATE t SET a = 1 WHERE id = 2", Some("write")),
            (
                "INSERT INTO t VALUES (1) ON CONFLICT DO NOTHING",
                Some("write"),
            ),
            ("SET search_path TO x", None),
            (
                "CREATE FUNCTION f() RETURNS int AS $$ SELECT 1 $$ LANGUAGE sql",
                None,
            ),
            ("DELETE FROM t WHERE id = 2", Some("write")),
            ("DELETE FROM t", Some("drop")),
            ("SELECT 1; DROP TABLE t", Some("drop")),
            ("CREATE TABLE t (id int)", Some("schema")),
            ("COPY t TO '/tmp/x'", None),
            ("COPY t FROM PROGRAM 'id'", None),
            ("ATTACH DATABASE '/etc/x' AS x", None),
            ("SELECT load_extension('x')", None),
            ("SELECT writefile('/tmp/x', 'y')", None),
            ("SELECT pg_read_file('/etc/passwd')", None),
            ("VACUUM INTO '/tmp/copy.db'", None),
            ("\\! id", None),
            ("", None),
            ("BEGIN", None),
        ] {
            assert_eq!(sql_class(sql), want, "{sql}");
        }
    }

    #[test]
    fn a_client_is_local_only_on_a_loopback_host_with_nothing_steering_it() {
        let none = InheritedEnv::empty_known();
        let env_of = |name: &str| {
            InheritedEnv::from_vars([(
                std::ffi::OsString::from(name),
                std::ffi::OsString::from("x"),
            )])
        };
        for (i, (command, env, want)) in [
            (
                "psql -h localhost -d app -c 'SELECT 1'",
                &none,
                (Some("local"), Some("read")),
            ),
            (
                "psql -h 127.0.0.1 -c 'DELETE FROM t'",
                &none,
                (Some("local"), Some("drop")),
            ),
            ("psql -c 'SELECT 1'", &none, (None, Some("read"))),
            (
                "psql -h db.example.com -c 'SELECT 1'",
                &none,
                (None, Some("read")),
            ),
            (
                "psql -h localhost -d postgresql://x@remote/db -c 'SELECT 1'",
                &none,
                (None, Some("read")),
            ),
            (
                "psql -h localhost -d 'host=remote' -c 'SELECT 1'",
                &none,
                (None, Some("read")),
            ),
            (
                "psql -h localhost -c '\\! id'",
                &none,
                (Some("local"), None),
            ),
            (
                "redis-cli -h 127.0.0.1 GET k",
                &none,
                (Some("local"), Some("read")),
            ),
            (
                "redis-cli -h localhost -p 6379 set k v",
                &none,
                (Some("local"), Some("write")),
            ),
            (
                "redis-cli -h localhost CONFIG SET dir /tmp",
                &none,
                (Some("local"), None),
            ),
            ("redis-cli GET k", &none, (None, Some("read"))),
            (
                "redis-cli -u redis://remote GET k",
                &none,
                (None, Some("read")),
            ),
            (
                "sqlite3 app.db 'SELECT 1'",
                &none,
                (Some("local"), Some("read")),
            ),
            ("sqlite3 app.db '.shell id'", &none, (Some("local"), None)),
            ("sqlite3 app.db", &none, (Some("local"), None)),
        ]
        .into_iter()
        .enumerate()
        {
            let words = argv(command);
            assert_eq!(facts(&words[0], &words, env, &[]), want, "case {i}");
        }
        let steered = env_of("PGHOSTADDR");
        let words = argv("psql -h localhost -c 'SELECT 1'");
        assert_eq!(facts("psql", &words, &steered, &[]).0, None);
        let pre = [("PGHOST".to_owned(), "remote".to_owned())];
        assert_eq!(facts("psql", &words, &none, &pre).0, None);
    }
}
