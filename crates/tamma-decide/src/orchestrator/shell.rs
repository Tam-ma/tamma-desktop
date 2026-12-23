//! What a shell call the engine could not read whole runs, as far as the router can tell from
//! its text: the commands between its separators, with the wrappers in front of them taken off
//! (`env`, `nohup`, `xargs`, `bash -c`, ...), and whether it raises privilege anywhere.
use std::collections::BTreeSet;

/// The programs whose job is to change the user or the privileges a command runs with.
/// Always-ask at every dial wherever they appear (supervisor's ruling): alone, behind a
/// wrapper, in a script, in a function, in any case (a macOS volume is case-insensitive, and
/// Windows names are), with or without `.exe`. PowerShell's `Start-Process -Verb RunAs` names
/// `runas`.
const ELEVATING: &[&str] = &[
    "sudo", "sudoedit", "doas", "su", "pkexec", "runas", "run0", "gosu", "su-exec", "setpriv",
    "chroot", "nsenter", "unshare", "capsh", "gsudo", "runuser",
];

/// Every string in a tool input that is run, at any depth: all but the call's own top-level
/// `description`, which the harness shows and never runs.
fn run_strings(input: &serde_json::Value) -> Vec<&str> {
    fn collect<'v>(v: &'v serde_json::Value, out: &mut Vec<&'v str>) {
        match v {
            serde_json::Value::String(s) => out.push(s),
            serde_json::Value::Array(items) => items.iter().for_each(|x| collect(x, out)),
            serde_json::Value::Object(map) => map.values().for_each(|x| collect(x, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    match input {
        serde_json::Value::Object(map) => map
            .iter()
            .filter(|(k, _)| k.as_str() != "description")
            .for_each(|(_, x)| collect(x, &mut out)),
        other => collect(other, &mut out),
    }
    out
}

/// A word's program name as a case-insensitive volume reads it: `/usr/bin/SUDO` is `sudo`,
/// `C:\Windows\System32\RUNAS.EXE` is `runas`.
fn elevating_name(word: &str, separators: &[char]) -> String {
    let name = word
        .rsplit(separators)
        .next()
        .unwrap_or(word)
        .to_ascii_lowercase();
    match name.strip_suffix(".exe") {
        Some(stem) => stem.to_owned(),
        None => name,
    }
}

/// A word's program name: `/usr/bin/env` is `env`.
fn program(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

/// Whether the call changes the user or the privileges anywhere, read as a shell reads its
/// words: quotes and backslashes joined away (`s""udo`, `s\udo`), or a backslash read as a
/// Windows folder separator; by path; at any position. AppleScript's `with administrator
/// privileges` counts too, however it is run.
pub fn elevates(input: &serde_json::Value) -> bool {
    let split = |c: char| c.is_whitespace() || ";|&(){}<>`:".contains(c);
    run_strings(input).iter().any(|s| {
        let joined = s.replace(['\'', '"', '\\'], "");
        let windows = s.replace(['\'', '"'], "");
        let words = joined
            .split(split)
            .filter(|w| !w.is_empty())
            .collect::<Vec<_>>();
        words
            .iter()
            .any(|w| ELEVATING.contains(&elevating_name(w, &['/']).as_str()))
            || windows
                .split(split)
                .any(|w| ELEVATING.contains(&elevating_name(w, &['/', '\\']).as_str()))
            || words.windows(2).any(|pair| {
                pair[0].eq_ignore_ascii_case("administrator")
                    && pair[1].eq_ignore_ascii_case("privileges")
            })
    })
}

/// One command between the call's separators.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Segment {
    /// The command as written, and each command it runs once a wrapper in front is off
    /// (`env -i ssh host ls`, then `ssh host ls`).
    Runs(Vec<String>),
    /// A wrapper whose program cannot be told: a flag the router does not know, such as
    /// `env -S`'s split string.
    Hidden,
}

/// The commands in a shell call's strings: split at `;|&()` and newlines, quotes dropped,
/// leading keywords (`if`, `then`, `do`, ...) off, each with its wrappers peeled. The `&` of
/// a redirection (`2>&1`, `<&3`, `&>out`) is not a separator, and the redirection is kept as
/// written: what follows it is its target, never a command.
pub fn segments(input: &serde_json::Value) -> BTreeSet<Segment> {
    const KEYWORDS: &[&str] = &[
        "if", "then", "elif", "else", "do", "while", "until", "time", "!", "{",
    ];
    run_strings(input)
        .iter()
        .flat_map(|s| split_commands(s))
        .filter_map(|seg| {
            let seg = seg.replace(['\'', '"', '`'], " ");
            let mut words = seg.split_whitespace().peekable();
            while words.next_if(|w| KEYWORDS.contains(w)).is_some() {}
            let words = words.collect::<Vec<_>>();
            (!words.is_empty()).then(|| peel(&words))
        })
        .collect()
}

/// The commands a shell call runs as the engine's own parser reads them
/// ([`crate::matrix::shell_parts`]: quotes kept whole, so `grep -E "(a|b)"` and
/// `awk '{print $2}'` are one command each; wrappers like `bash -c '…'` opened, branches
/// unrolled), each with its wrappers peeled as [`segments`] peels them. `None` when the call
/// has no command or the parser cannot read it part by part: the caller falls back to
/// [`segments`]' split, which reads more commands than run, never fewer.
pub fn parsed_segments(
    input: &serde_json::Value,
    cwd: Option<&std::path::Path>,
) -> Option<BTreeSet<Segment>> {
    let command = input.get("command")?.as_str()?;
    let parts = crate::matrix::shell_parts(command, cwd, &crate::matrix::InheritedEnv::unknown())?;
    Some(
        parts
            .iter()
            .filter(|p| !p.argv.is_empty())
            .map(|p| {
                // Quoted again where the shell would read a word as more than itself, so the
                // command decided is the one the parser read. A word whose value comes from a
                // `$` or a substitution stays as written: quoted, `bash -c "$X"` would name a
                // program called `$X`.
                let words = p
                    .argv
                    .iter()
                    .enumerate()
                    .map(|(i, w)| {
                        if p.dynamic.get(i).copied().unwrap_or(true) {
                            w.clone()
                        } else {
                            quoted(w)
                        }
                    })
                    .collect::<Vec<_>>();
                peel(&words.iter().map(String::as_str).collect::<Vec<_>>())
            })
            .collect(),
    )
}

/// `word` as one shell word: as it is when every character is plain, otherwise in single
/// quotes (a `'` in it written `'\''`).
fn quoted(word: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_./=:,@%+-".contains(c);
    if !word.is_empty() && word.chars().all(plain) {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

/// Whether `command`, one of [`segments`]' commands, is a piece the split makes of the shell's
/// own grammar rather than a command: a bare `fi`, `done` or `esac` (anything after one, such
/// as a redirection, is not passed over), or a `for`, `select` or `case` header with no `do`
/// in it (`for y do ssh host ls` holds its body). A command substitution in a header is split
/// off as a command of its own; backquotes are not, so in a call with a backquote nothing
/// counts.
pub fn grammar_piece(command: &str, backquoted: bool) -> bool {
    let words = command.split_whitespace().collect::<Vec<_>>();
    !backquoted
        && match words.as_slice() {
            ["fi" | "done" | "esac"] => true,
            ["for" | "select" | "case", rest @ ..] => !rest.contains(&"do"),
            _ => false,
        }
}

/// Whether any string the call runs holds a backquote.
pub fn backquoted(input: &serde_json::Value) -> bool {
    run_strings(input).iter().any(|s| s.contains('`'))
}

/// `s` cut at `;|&()`, newlines and braces, but not at a redirection's `&`: one after `>` or
/// `<` (`2>&1`, `<&0`), or before `>` (`&>out`; in `&&>out` the first `&` still cuts).
fn split_commands(s: &str) -> Vec<String> {
    let chars = s.chars().collect::<Vec<_>>();
    let mut out = Vec::new();
    let mut command = String::new();
    for (i, &c) in chars.iter().enumerate() {
        let redirection = c == '&'
            && (i
                .checked_sub(1)
                .is_some_and(|p| matches!(chars[p], '>' | '<'))
                || chars.get(i + 1) == Some(&'>'));
        if ";|&()\n{}".contains(c) && !redirection {
            out.push(std::mem::take(&mut command));
        } else {
            command.push(c);
        }
    }
    out.push(command);
    out
}

/// Whether a flag word `w` is one of `plain` (no value), or takes a value: as the next word
/// when it is one of `valued`, or glued (`-n1`, `--signal=KILL`). The words it takes, or
/// `None` for a flag the wrapper does not have.
fn flag_width(w: &str, plain: &[&str], valued: &[&str]) -> Option<usize> {
    if plain.contains(&w) {
        return Some(1);
    }
    if valued.contains(&w) {
        return Some(2);
    }
    let glued = valued.iter().any(|v| {
        if v.starts_with("--") {
            w.strip_prefix(v).is_some_and(|rest| rest.starts_with('='))
        } else {
            w.starts_with(v)
        }
    });
    glued.then_some(1)
}

/// Whether `w` assigns a variable (`NAME=value`): a prefix the shell takes off before the
/// program. What it assigns is the judge's to check ([`crate::orchestrator::judge`]).
fn assigns(w: &str) -> bool {
    w.split_once('=').is_some_and(|(name, _)| {
        name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// `words` and each command it runs once a wrapper in front is off, or [`Segment::Hidden`].
fn peel(words: &[&str]) -> Segment {
    let mut runs = vec![words.join(" ")];
    let mut i = 0;
    loop {
        match unwrap_at(words, i) {
            Err(Hidden) => return Segment::Hidden,
            Ok(Some(next)) if next < words.len() => {
                runs.push(words[next..].join(" "));
                i = next;
            }
            // Not a wrapper, or one with nothing after it (`env` alone prints, `nohup` alone
            // fails): read as written.
            Ok(_) => return Segment::Runs(runs),
        }
    }
}

/// A wrapper whose program cannot be told.
struct Hidden;

/// Where the program run by the wrapper at `words[i]` starts: `None` when `words[i]` is not a
/// wrapper.
fn unwrap_at(words: &[&str], i: usize) -> Result<Option<usize>, Hidden> {
    let Some(&w) = words.get(i) else {
        return Ok(None);
    };
    if assigns(w) {
        return Ok(Some(i + 1));
    }
    let name = program(w);
    // A package manager's launcher runs the program after it (`npx vercel deploy`, `pnpm exec
    // wrangler deploy`): two words for `pnpm`/`yarn`/`npm`/`bun`, with the launcher's quiet and
    // yes flags; any other flag (`npx -p pkg`, `npm exec -c`) hides the program.
    let launcher: Option<(usize, &[&str])> = match (name, words.get(i + 1).copied()) {
        ("npx", _) => Some((
            1,
            &[
                "-y",
                "--yes",
                "--no",
                "--no-install",
                "-q",
                "--quiet",
                "--silent",
                "-s",
                "--offline",
            ],
        )),
        ("bunx", _) => Some((1, &["--bun", "-b", "--silent"])),
        ("pnpm", Some("exec" | "dlx")) => Some((2, &["--silent", "-s"])),
        ("yarn", Some("exec" | "dlx")) => Some((2, &["-q", "--quiet"])),
        ("npm", Some("exec")) => Some((2, &["--offline", "-q", "--quiet", "--no", "--yes", "-y"])),
        ("bun", Some("x")) => Some((2, &["--bun", "--silent"])),
        _ => None,
    };
    if let Some((skip, plain)) = launcher {
        return skip_flags(words, i + skip, name, plain, &[]).map(Some);
    }
    // The flags a wrapper takes before its program: (no value, with a value).
    let (plain, valued): (&[&str], &[&str]) = match name {
        "env" => (
            &[
                "-i",
                "-",
                "--ignore-environment",
                "-0",
                "--null",
                "-v",
                "--debug",
            ],
            &["-u", "--unset", "-C", "--chdir"],
        ),
        "command" => (&["-p", "-v", "-V"], &[]),
        "exec" => (&["-c", "-l"], &["-a"]),
        "nohup" | "eval" => (&[], &[]),
        "setsid" => (&["-f", "-w", "-c", "--fork", "--wait", "--ctty"], &[]),
        "nice" => (&[], &["-n", "--adjustment"]),
        "ionice" => (&["-t", "--ignore"], &["-c", "-n", "--class", "--classdata"]),
        "timeout" => (
            &["--foreground", "--preserve-status", "-v", "--verbose"],
            &["-s", "-k", "--signal", "--kill-after"],
        ),
        "flock" => (
            &[
                "-s",
                "-x",
                "-e",
                "-n",
                "-u",
                "-o",
                "--shared",
                "--exclusive",
                "--nonblock",
                "--unlock",
                "--close",
                "-c",
                "--command",
            ],
            &["-w", "-E", "--timeout", "--conflict-exit-code"],
        ),
        "xargs" => (
            &[
                "-0",
                "-r",
                "-t",
                "-p",
                "-x",
                "-i",
                "-e",
                "-l",
                "--null",
                "--no-run-if-empty",
                "--verbose",
                "--interactive",
                "--exit",
            ],
            &[
                "-a",
                "-d",
                "-E",
                "-I",
                "-L",
                "-n",
                "-P",
                "-s",
                "--arg-file",
                "--delimiter",
                "--max-args",
                "--max-procs",
                "--max-chars",
                "--max-lines",
                "--replace",
            ],
        ),
        "bash" | "sh" | "zsh" | "dash" | "ksh" => {
            // A shell is a wrapper only with `-c` (alone or in a cluster: `-ec`); otherwise it
            // runs a script file, which the engine reads. `-o`/`+o` (and `-O`/`+O`) take an
            // option name, and so do `--rcfile` and `--init-file`; other long flags (`--norc`)
            // take none, and are never `-c`.
            // With `-c`, the command is the first word after the options, each `o`/`O` in a
            // cluster taking a word of its own first (`-co errexit 'ssh host ls'`).
            let mut j = i + 1;
            let mut command = false;
            while let Some(&f) = words.get(j).filter(|f| f.starts_with(['-', '+'])) {
                if let Some(long) = f.strip_prefix("--") {
                    j += if matches!(long, "rcfile" | "init-file") {
                        2
                    } else {
                        1
                    };
                    continue;
                }
                let letters = &f[1..];
                command |= f.starts_with('-') && letters.contains('c');
                j += 1 + letters.chars().filter(|c| matches!(c, 'o' | 'O')).count();
            }
            return Ok(command.then_some(j));
        }
        _ => return Ok(None),
    };
    let mut j = skip_flags(words, i + 1, name, plain, valued)?;
    // `timeout` takes a duration before its program, and `flock` a lock file, then more flags
    // (`flock lock -c 'ssh host ls'`).
    if name == "timeout" {
        j += 1;
    } else if name == "flock" {
        j = skip_flags(words, j + 1, name, plain, valued)?;
    }
    Ok(Some(j))
}

/// The index after the flags of wrapper `name` that start at `words[j]`.
fn skip_flags(
    words: &[&str],
    mut j: usize,
    name: &str,
    plain: &[&str],
    valued: &[&str],
) -> Result<usize, Hidden> {
    while let Some(&f) = words.get(j).filter(|f| f.starts_with('-')) {
        // `--` ends the flags; `nice -5` is an adjustment written as a flag.
        if f == "--" {
            return Ok(j + 1);
        }
        let adjustment = name == "nice"
            && f.strip_prefix('-')
                .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
        j += if adjustment {
            1
        } else {
            flag_width(f, plain, valued).ok_or(Hidden)?
        };
    }
    Ok(j)
}

/// Whether a shell command may go back to the shell session's previous folder: it names
/// `OLDPWD` anywhere, or runs `cd -` / `cd ~-` (a quick text check: the rules place the `cd`
/// themselves).
pub fn names_previous_folder(command: &str) -> bool {
    if command.contains("OLDPWD") || command.contains("~-") {
        return true;
    }
    let words = command
        .split(|c: char| c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(' | ')' | '{' | '}'))
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>();
    words
        .windows(2)
        .any(|w| matches!(w[0].rsplit('/').next(), Some("cd")) && w[1] == "-")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bash(command: &str) -> serde_json::Value {
        serde_json::json!({ "command": command })
    }

    fn runs(command: &str) -> Vec<String> {
        let words = command.split_whitespace().collect::<Vec<_>>();
        match peel(&words) {
            Segment::Runs(runs) => runs,
            Segment::Hidden => panic!("{command}: hidden"),
        }
    }

    /// The parser's commands keep quoted text whole: no operator inside quotes starts one,
    /// and each word is quoted again as written. Wrappers still come off.
    #[test]
    fn parsed_segments_keep_quoted_text_whole() {
        let segs = |command: &str| {
            parsed_segments(&bash(command), None)
                .unwrap_or_else(|| panic!("{command}: not parsed"))
                .into_iter()
                .collect::<Vec<_>>()
        };
        assert_eq!(
            segs(r#"grep -E "(pass|fail)" out.txt"#),
            [Segment::Runs(vec![
                "grep -E '(pass|fail)' out.txt".to_owned()
            ])]
        );
        assert_eq!(
            segs("awk '{print $2}' out.txt"),
            [Segment::Runs(vec!["awk '{print $2}' out.txt".to_owned()])]
        );
        // Two commands; the wrapper comes off the second.
        let two = segs("ls; nohup frobnicate a");
        assert_eq!(two.len(), 2, "{two:?}");
        assert!(
            two.contains(&Segment::Runs(vec!["ls".to_owned()])),
            "{two:?}"
        );
        assert!(
            two.iter().any(|s| matches!(s, Segment::Runs(r) if r.last().map(String::as_str) == Some("frobnicate a"))),
            "{two:?}"
        );
        // A word with a value nobody sees stays as written: the program is still `$X`'s.
        assert_eq!(
            segs(r#"bash -c "$X""#),
            [Segment::Runs(vec![
                "bash -c $X".to_owned(),
                "$X".to_owned()
            ])]
        );
        assert_eq!(quoted("it's"), r#"'it'\''s'"#);
        assert_eq!(quoted(""), "''");
        assert_eq!(quoted("src/a.txt"), "src/a.txt");
        // No command to read.
        assert_eq!(
            parsed_segments(&serde_json::json!({"file_path": "a"}), None),
            None
        );
    }

    /// Each wrapper comes off, with its flags in every form, and the command it runs is read.
    #[test]
    fn a_wrapper_comes_off_with_its_flags() {
        for command in [
            "nice -5 ssh host ls",
            "nice -n 5 ssh host ls",
            "timeout --signal=KILL 5 ssh host ls",
            "timeout -sKILL 5 ssh host ls",
            "xargs -n1 ssh host ls",
            "xargs --max-args 1 ssh host ls",
            "flock lock ssh host ls",
            "flock -w 3 lock -c ssh host ls",
            "nohup -- ssh host ls",
            "bash -ec ssh host ls",
            "bash -x -c ssh host ls",
            "env -i -u HOME A=1 ssh host ls",
            "env -- ssh host ls",
            "/usr/bin/env ssh host ls",
            "npx ssh host ls",
            "npx --yes ssh host ls",
            "bunx ssh host ls",
            "pnpm exec ssh host ls",
            "pnpm dlx ssh host ls",
            "yarn dlx -q ssh host ls",
            "npm exec --offline -- ssh host ls",
            "bun x ssh host ls",
        ] {
            let runs = runs(command);
            assert_eq!(runs.first().map(String::as_str), Some(command));
            assert_eq!(
                runs.last().map(String::as_str),
                Some("ssh host ls"),
                "{command}: {runs:?}"
            );
        }
    }

    /// A shell running a script file, or a wrapper with nothing after it, is read as written.
    #[test]
    fn what_is_not_a_wrapper_is_read_as_written() {
        for command in [
            "bash script.sh",
            "bash -x script.sh",
            "env",
            "nohup",
            "A=1",
            "1=2 ls",
            "ls -la",
        ] {
            assert_eq!(runs(command), [command], "{command}");
        }
    }

    /// A wrapper flag the router does not know hides the program.
    #[test]
    fn an_unknown_wrapper_flag_hides_the_program() {
        for command in [
            "env -S ssh",
            "xargs -Z ssh",
            "timeout --frob 5 ssh",
            "nice --frob ssh",
            "timeout --signalx 5 ssh",
            "nice - ssh",
            "npx -p pkg ssh",
            "npm exec -c ssh",
            "bunx --frob ssh",
        ] {
            let words = command.split_whitespace().collect::<Vec<_>>();
            assert_eq!(peel(&words), Segment::Hidden, "{command}");
        }
    }

    /// `sudo`, `doas` and `su` as a shell reads them: joined across quotes and backslashes,
    /// by path, at any position. A word that only contains one is not one.
    #[test]
    fn elevation_is_found_as_a_shell_reads_the_word() {
        for command in [
            "s\"\"udo ls",
            "s\\udo ls",
            "'sudo' ls",
            "/usr/bin/doas ls",
            "x; su -c ls",
            "f(){ sudo ls; }",
        ] {
            assert!(elevates(&bash(command)), "{command}");
        }
        for command in ["echo pseudo", "ls sugar", "echo sudoku"] {
            assert!(!elevates(&bash(command)), "{command}");
        }
    }

    /// Review of #587 (r3): a macOS volume is case-insensitive, so `SUDO ls` runs `sudo`.
    #[test]
    fn elevation_is_found_whatever_the_case() {
        for command in ["SUDO ls", "Sudo ls", "/usr/bin/DOAS ls", "SU -c ls"] {
            assert!(elevates(&bash(command)), "{command}");
        }
    }

    /// Every program whose job is to change the user or the privileges (supervisor's ruling),
    /// bare, in upper case, and behind a wrapper or by full path; and the two phrases that do it
    /// on macOS and Windows.
    #[test]
    fn every_program_that_changes_the_user_or_privileges_is_found() {
        let programs = [
            ("sudo", "sudo ls", "SUDO ls", "env X=1 sudo ls"),
            (
                "sudoedit",
                "sudoedit /etc/hosts",
                "SUDOEDIT /etc/hosts",
                "/usr/bin/sudoedit /etc/hosts",
            ),
            ("doas", "doas ls", "DOAS ls", "bash -c 'doas ls'"),
            ("su", "su -c ls", "SU -c ls", "/bin/su -c ls"),
            ("pkexec", "pkexec ls", "PKEXEC ls", "env X=1 pkexec ls"),
            (
                "runas",
                "runas /user:x cmd",
                "RUNAS /user:x cmd",
                r"C:\Windows\System32\runas.exe /user:x cmd",
            ),
            ("run0", "run0 ls", "RUN0 ls", "nohup run0 ls"),
            ("gosu", "gosu app ls", "GOSU app ls", "env X=1 gosu app ls"),
            (
                "su-exec",
                "su-exec app ls",
                "SU-EXEC app ls",
                "/sbin/su-exec app ls",
            ),
            (
                "setpriv",
                "setpriv --reuid=0 ls",
                "SETPRIV --reuid=0 ls",
                "bash -c 'setpriv --reuid=0 ls'",
            ),
            (
                "chroot",
                "chroot /mnt ls",
                "CHROOT /mnt ls",
                "/usr/sbin/chroot /mnt ls",
            ),
            (
                "nsenter",
                "nsenter -t 1 -m ls",
                "NSENTER -t 1 -m ls",
                "env X=1 nsenter -t 1 -m ls",
            ),
            (
                "unshare",
                "unshare -r ls",
                "UNSHARE -r ls",
                "bash -c 'unshare -r ls'",
            ),
            (
                "capsh",
                "capsh --caps=x -- -c ls",
                "CAPSH --caps=x -- -c ls",
                "/sbin/capsh -- -c ls",
            ),
        ];
        let phrases = [
            (
                "osascript",
                r#"osascript -e 'do shell script "ls" with administrator privileges'"#,
                r#"OSASCRIPT -e 'do shell script "ls" WITH ADMINISTRATOR PRIVILEGES'"#,
                r#"bash -c "osascript -e 'do shell script \"ls\" with administrator privileges'""#,
            ),
            (
                "Start-Process -Verb RunAs",
                "Start-Process cmd -Verb RunAs",
                "START-PROCESS cmd -VERB RUNAS",
                "powershell -Command \"Start-Process cmd -Verb:RunAs\"",
            ),
        ];
        let mut missed = Vec::new();
        for (name, bare, upper, wrapped) in programs.into_iter().chain(phrases) {
            for command in [bare, upper, wrapped] {
                if !elevates(&bash(command)) {
                    missed.push((name, command));
                }
            }
        }
        assert!(missed.is_empty(), "{missed:#?}");
    }

    /// Only the grammar's own pieces are passed over: a bare block end, or a header with no
    /// body in it, in a call with no backquote.
    #[test]
    fn a_grammar_piece_is_a_bare_block_end_or_a_header_without_its_body() {
        for piece in [
            "fi",
            "done",
            "esac",
            "for y in a b",
            "select y in a",
            "case x in x",
        ] {
            assert!(grammar_piece(piece, false), "{piece}");
            assert!(!grammar_piece(piece, true), "{piece} with a backquote");
        }
        for command in [
            "fi > /etc/passwd",
            "done < ~/.ssh/id_rsa",
            "esac 2>&1",
            "for y do ssh host ls",
            "select y do ssh host ls",
            "ssh host echo >",
        ] {
            assert!(!grammar_piece(command, false), "{command}");
        }
    }

    /// A redirection's `&` stays with it, as written; every other `&` cuts.
    #[test]
    fn a_redirections_ampersand_does_not_cut_the_command() {
        assert_eq!(split_commands("ls 2>&1; cat <&0"), ["ls 2>&1", " cat <&0"]);
        assert_eq!(split_commands("ls &>/dev/null"), ["ls &>/dev/null"]);
        assert_eq!(split_commands("a &&>out b"), ["a ", "&>out b"]);
        assert_eq!(split_commands("a & b && c"), ["a ", " b ", "", " c"]);
    }
}
