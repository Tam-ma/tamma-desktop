//! Which container commands Tamma reads in full, from their words alone. A list of known
//! subcommands and options: anything not on it (another subcommand, an option it does not
//! know, options joined in one word, a value it cannot see, a compose command, a command on a
//! container that exists already) is not read, and the person answers ([`super::CONTAINER_UNREAD`]).
//!
//! Being read in full is no permission: the matrix rules, the Orchestrator's model and the
//! dial decide a read command as before. Where a mounted folder is, is the matcher's to say
//! (`mounts.outside_project`).

/// The programs that start or manage containers.
const PROGRAMS: &[&str] = &[
    "docker",
    "docker-buildx",
    "docker-compose",
    "nerdctl",
    "podman",
    "podman-compose",
    "podman-remote",
];

/// The start of the variables these programs read their engine and settings from.
const SETTINGS: &[&str] = &["DOCKER_", "CONTAINER_", "CONTAINERS_", "PODMAN_"];

/// Subcommands that start nothing and take no option that reaches a file of the computer's.
const MANAGES: &[&str] = &[
    "--help",
    "--version",
    "-v",
    "diff",
    "events",
    "history",
    "images",
    "info",
    "inspect",
    "kill",
    "logs",
    "pause",
    "port",
    "ps",
    "pull",
    "rm",
    "rmi",
    "search",
    "stats",
    "stop",
    "tag",
    "top",
    "unpause",
    "version",
    "wait",
];

/// The options of one subcommand that Tamma knows: without a value, and with one.
struct Options {
    /// One-letter options without a value: the only ones that may share a word (`-it`).
    letters: &'static str,
    flags: &'static [&'static str],
    valued: &'static [&'static str],
}

const RUN: Options = Options {
    letters: "dit",
    flags: &[
        "--detach",
        "--init",
        "--interactive",
        "--no-healthcheck",
        "--quiet",
        "--read-only",
        "--rm",
        "--tty",
    ],
    valued: &[
        "--add-host",
        "--cpus",
        "--entrypoint",
        "--env",
        "--expose",
        "--hostname",
        "--label",
        "--memory",
        "--mount",
        "--name",
        "--net",
        "--network",
        "--platform",
        "--publish",
        "--pull",
        "--restart",
        "--shm-size",
        "--stop-signal",
        "--stop-timeout",
        "--tmpfs",
        "--user",
        "--volume",
        "--workdir",
        "-e",
        "-h",
        "-l",
        "-m",
        "-p",
        "-u",
        "-v",
        "-w",
    ],
};

const BUILD: Options = Options {
    letters: "q",
    flags: &["--no-cache", "--pull", "--quiet", "--rm"],
    valued: &[
        "--build-arg",
        "--file",
        "--label",
        "--platform",
        "--progress",
        "--tag",
        "--target",
        "-f",
        "-t",
    ],
};

/// A word's program name, by path or not, in any case, with or without `.exe`.
fn program_name(word: &str) -> String {
    let name = word
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(word)
        .to_ascii_lowercase();
    name.strip_suffix(".exe").unwrap_or(&name).to_owned()
}

/// Whether `word` names a container program.
fn is_container_program(word: &str) -> bool {
    PROGRAMS.contains(&program_name(word).as_str())
}

/// Whether `text` sets or names a variable the container programs take their settings from.
fn names_settings(text: &str) -> bool {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .any(|w| SETTINGS.iter().any(|s| w.starts_with(s)))
}

/// Whether the shell or the engine may read `word` as something else than it says.
fn varies(word: &str) -> bool {
    word.contains(['$', '`', '{', '*', '?', '['])
}

/// How many times `text` names a container program as a word, quotes and backslashes off.
fn mentions(text: &str) -> usize {
    let joined = text.replace(['\'', '"'], "");
    let names = |s: &str| {
        s.split(|c: char| c.is_whitespace() || ";|&(){}<>`,=$".contains(c))
            .filter(|w| is_container_program(w))
            .count()
    };
    // A backslash hides a letter in a POSIX shell and separates folders on Windows.
    names(&joined).max(names(&joined.replace('\\', "")))
}

/// What one command's words are to this reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reading {
    /// Not a container program.
    Other,
    /// A container command read in full.
    Read,
    /// A container command Tamma cannot fully read.
    Unread,
}

/// Reads one command: its words with wrappers off, and whether anything in front of it changes
/// its environment or folder (`changed`).
pub(super) fn read(argv: &[String], changed: bool) -> Reading {
    let Some((program, args)) = argv.split_first() else {
        return Reading::Other;
    };
    if !is_container_program(program) {
        return Reading::Other;
    }
    // By its plain name only: a path may be any program.
    let read = !changed
        && matches!(program.as_str(), "docker" | "podman")
        && match args.split_first() {
            None => true,
            Some((sub, rest)) => reads_subcommand(sub, rest),
        };
    if read {
        Reading::Read
    } else {
        Reading::Unread
    }
}

fn reads_subcommand(sub: &str, args: &[String]) -> bool {
    match sub {
        "run" => reads_words(&RUN, args, |rest| rest.first().is_some_and(|i| image(i))),
        "build" => reads_words(
            &BUILD,
            args,
            |rest| matches!(rest, [folder] if in_checkout(folder)),
        ),
        "container" | "image" | "volume" | "network" => {
            matches!(args.first().map(String::as_str), Some("ls" | "inspect"))
        }
        _ => MANAGES.contains(&sub),
    }
}

/// Reads `args` as options `known` lists, then hands the operands to `operands`.
fn reads_words(known: &Options, args: &[String], operands: fn(&[String]) -> bool) -> bool {
    let mut i = 0;
    while let Some(word) = args.get(i).filter(|w| w.starts_with('-')) {
        let letters = word.strip_prefix('-').unwrap_or_default();
        if known.flags.contains(&word.as_str())
            || (!letters.is_empty() && letters.chars().all(|c| known.letters.contains(c)))
        {
            i += 1;
            continue;
        }
        let (name, value, width) = match word.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value), 1),
            _ => (word.as_str(), args.get(i + 1).map(String::as_str), 2),
        };
        if !known.valued.contains(&name) || !value.is_some_and(|v| reads_value(name, v)) {
            return false;
        }
        i += width;
    }
    args.get(i..).is_some_and(operands)
}

/// Whether the value of a known option is one Tamma can read, and gives the container nothing
/// but what the option's name says.
fn reads_value(name: &str, value: &str) -> bool {
    match name {
        "-v" | "--volume" => volume(value),
        "--mount" => mount(value),
        // Its own network or one named by the project; never another namespace.
        "--net" | "--network" => {
            !value.eq_ignore_ascii_case("host")
                && !value.is_empty()
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        }
        "-f" | "--file" => in_checkout(value),
        _ => !varies(value),
    }
}

/// `SOURCE:TARGET[:MODE]`, or a container path alone.
fn volume(spec: &str) -> bool {
    let (source, rest) = spec.split_once(':').unwrap_or((spec, ""));
    let source = without_run_folder(source);
    !varies(source) && !varies(rest)
}

/// A bind of a checkout folder, a named volume or a tmpfs, with no driver of its own.
fn mount(spec: &str) -> bool {
    spec.split(',').all(|field| {
        let (key, value) = field.split_once('=').unwrap_or((field, ""));
        match key {
            "type" => matches!(value, "bind" | "volume" | "tmpfs"),
            "source" | "src" => !varies(without_run_folder(value)),
            "target" | "destination" | "dst" => !varies(value),
            "readonly" | "ro" => true,
            _ => false,
        }
    })
}

/// `path` without a leading `$PWD`: the folder the command runs in, which the matcher places.
fn without_run_folder(path: &str) -> &str {
    ["$PWD", "${PWD}"]
        .iter()
        .find_map(|p| path.strip_prefix(p))
        .filter(|rest| rest.is_empty() || rest.starts_with('/'))
        .unwrap_or(path)
}

/// A relative path that stays under the folder the command runs in: no address, no way up.
fn in_checkout(path: &str) -> bool {
    !path.is_empty()
        && !varies(path)
        && !path.starts_with(['/', '~', '-'])
        && !path.starts_with("github.com")
        && !path.contains([':', '#', '\\', '@'])
        && !path.split('/').any(|part| part == "..")
}

/// An image by name: no transport and no folder of the computer's.
fn image(name: &str) -> bool {
    !name.starts_with(|c: char| !c.is_ascii_alphanumeric())
        && !name.contains(":/")
        && !name.contains(":.")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-/:@".contains(&b))
}

/// Whether the rules could not take `part` apart.
fn not_taken_apart(part: &super::PartDecision) -> bool {
    matches!(
        part.action_id.as_str(),
        super::UNKNOWN_ACTION | super::SHELL_OPAQUE
    )
}

/// Whether `part` runs a program Tamma knows with words it does not (`map.<rejection>`): one of
/// them may be a command of its own (`find -exec`).
fn listed_otherwise(part: &super::PartDecision) -> bool {
    part.reason.starts_with("map.")
}

/// Marks each container command among `parts` that Tamma cannot fully read. `words` gives a
/// part's words and whether something in front changes its environment or folder. A part a
/// matrix rule named keeps its action: the rules settled it.
pub(super) fn mark_unread(
    command: &str,
    parts: &mut [super::PartDecision],
    words: impl Fn(&str) -> (Vec<String>, bool),
) {
    let steered = names_settings(command);
    let settled =
        |p: &super::PartDecision| p.reason == "rule" && p.level >= 90 && !not_taken_apart(p);
    for part in parts.iter_mut().filter(|p| !settled(p)) {
        let Some(text) = part.text.as_deref() else {
            continue;
        };
        let (argv, changed) = words(text);
        if read(&argv, changed || steered) == Reading::Unread {
            super::CONTAINER_UNREAD.clone_into(&mut part.reason);
        }
    }
}

/// Whether a shell call runs containers in a way Tamma cannot fully read: a part marked
/// [`super::CONTAINER_UNREAD`], or a container program named in a part the rules did not read
/// (anywhere in the call, when it holds a part they could not take apart). `texts` are the
/// strings the call runs. Only the person can say what such a call may reach.
pub fn unread_container<'a>(
    texts: impl IntoIterator<Item = &'a str>,
    parts: &[super::PartDecision],
) -> bool {
    if parts.iter().any(|p| p.reason == super::CONTAINER_UNREAD) {
        return true;
    }
    let named: usize = texts.into_iter().map(mentions).sum();
    if named == 0 {
        return false;
    }
    // A container command that is not marked was read in full, or settled by a matrix rule.
    // One without its text was not looked at.
    let (containers, others): (Vec<_>, Vec<_>) = parts
        .iter()
        .partition(|p| p.text.is_some() && matches!(p.command.as_str(), "docker" | "podman"));
    let named_in = |p: &super::PartDecision| p.text.as_deref().map_or(0, mentions);
    let taken_apart = !parts.is_empty() && !others.iter().any(|p| not_taken_apart(p));
    if taken_apart {
        others
            .iter()
            .any(|p| (crate::orchestrator::unread(p) || listed_otherwise(p)) && named_in(p) > 0)
    } else {
        named > containers.iter().map(|p| named_in(p)).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_words(command: &str) -> Reading {
        let argv = command
            .split_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        read(&argv, false)
    }

    /// The options and subcommands Tamma knows, with values it can see.
    #[test]
    fn known_words_are_read_in_full() {
        for command in [
            "docker",
            "docker ps -a --format x",
            "docker logs -f web",
            "docker volume ls",
            "docker run x",
            "docker run --rm -it x sh -c anything --privileged=true",
            "docker run -d -p 8080:80 -e A=b --name=w --network web x:1",
            "docker run -v ./src:/app:ro -v $PWD/src:/b -v ${PWD}:/c x@sha256:ab",
            "podman run --mount type=bind,src=$PWD,dst=/app,ro x.io/y/z",
            "docker build -t x --build-arg A=b -f src/Dockerfile .",
        ] {
            assert_eq!(read_words(command), Reading::Read, "{command}");
        }
    }

    /// Anything else is not, and neither is a known command under a changed environment.
    #[test]
    fn any_other_word_is_not_read() {
        for command in [
            "docker frob",
            "docker --frob ps",
            "docker run",
            "docker run --rm",
            "docker run --rm=true x",
            "docker run --frob x",
            "docker run -vx:/y z",
            "docker run -e",
            "docker run -e {A,B} x",
            "docker run --network HOST x",
            "docker run --network ns:/x y",
            "docker run -v $PWDX:/a x",
            "docker run -v $(pwd):/a x",
            "docker run -v .:/a:$M x",
            "docker run --mount type=image,source=a,target=/b x",
            "docker run dir:/x",
            "docker run ./x",
            "docker run $X",
            "docker build",
            "docker build ..",
            "docker build /x",
            "docker build https://h.example/x.git",
            "docker build github.com/x/y",
            "docker build --allow x .",
            "docker build -f ../x .",
            "docker build a b",
            "docker volume create v",
            "docker exec web ls",
            "docker start web",
            "docker compose ps",
            "Docker ps",
            "/usr/bin/docker ps",
            r"C:\x\docker.exe ps",
            "nerdctl ps",
        ] {
            assert_eq!(read_words(command), Reading::Unread, "{command}");
        }
        let argv = ["docker".to_owned(), "ps".to_owned()];
        assert_eq!(read(&argv, true), Reading::Unread);
        assert_eq!(read_words("grep docker x"), Reading::Other);
        assert_eq!(read(&[], true), Reading::Other);
    }
}
