//! Which container commands Tamma reads in full, from their words alone. A list of known
//! subcommands and options: anything not on it (another subcommand, an option it does not
//! know, options joined in one word, a value it cannot see, a compose command, a command on a
//! container that exists already) is not read ([`super::CONTAINER_UNREAD`]). It counts as the
//! riskiest container action, `container.run.host`: above the dial the person answers, never the
//! model.
//!
//! Being read in full is no permission: the matrix rules, the Orchestrator's model and the
//! dial decide a read command as before. Where a mounted folder is, is the matcher's to say
//! (`mounts.outside_project`).

/// The programs that start or manage containers.
const PROGRAMS: &[&str] = &[
    "apptainer",
    "buildah",
    "com.docker.cli",
    "container",
    "crictl",
    "crun",
    "ctr",
    "docker",
    "docker-buildx",
    "docker-compose",
    "finch",
    "nerdctl",
    "podman",
    "podman-compose",
    "podman-remote",
    "runc",
    "singularity",
];

/// The start of the variables these programs read their engine and settings from.
const SETTINGS: &[&str] = &["DOCKER_", "CONTAINER_", "CONTAINERS_", "PODMAN_"];

/// Subcommands that start nothing and take no option that reaches a file of the computer's.
const MANAGES: &[&str] = &[
    "diff", "events", "history", "images", "info", "inspect", "kill", "logs", "pause", "port",
    "ps", "pull", "rm", "rmi", "search", "stats", "stop", "tag", "top", "unpause", "version",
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

/// A word's program name, by path or not, in any case, without `.exe`, `.cmd` or `.lima`.
fn program_name(word: &str) -> String {
    let name = word
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(word)
        .to_ascii_lowercase();
    [".exe", ".cmd", ".bat", ".lima"]
        .iter()
        .find_map(|end| name.strip_suffix(end))
        .unwrap_or(&name)
        .to_owned()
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

/// Whether `text` sets where programs are looked for: a plain name may then be any program.
fn changes_path(text: &str) -> bool {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || "_=+".contains(c)))
        .filter_map(|w| w.split_once('='))
        .any(|(name, _)| name.trim_end_matches('+').eq_ignore_ascii_case("PATH"))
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
            // `container` is a common word: it counts only as a command's own program.
            .filter(|w| is_container_program(w) && !w.eq_ignore_ascii_case("container"))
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
        "run" => {
            reads_options(&RUN, args).is_some_and(|rest| rest.first().is_some_and(|i| image(i)))
        }
        // One folder, with options on both sides of it.
        "build" => reads_options(&BUILD, args).is_some_and(|rest| {
            rest.split_first().is_some_and(|(folder, rest)| {
                in_checkout(folder) && reads_options(&BUILD, rest).is_some_and(<[_]>::is_empty)
            })
        }),
        "container" | "image" | "volume" | "network" => {
            matches!(args.first().map(String::as_str), Some("ls" | "inspect"))
        }
        "system" => args.first().is_some_and(|a| a == "df"),
        // With more words these only stand in front of another command.
        "--help" | "--version" | "-v" => args.is_empty(),
        _ => MANAGES.contains(&sub),
    }
}

/// The words of `args` after the options in front, when `known` lists each of them.
fn reads_options<'a>(known: &Options, args: &'a [String]) -> Option<&'a [String]> {
    let mut i = 0;
    while let Some(word) = args.get(i).filter(|w| w.starts_with('-')) {
        if word == "--" {
            i += 1;
            break;
        }
        let letters = word.strip_prefix('-').unwrap_or_default();
        if known.flags.contains(&word.as_str())
            || (!letters.is_empty() && letters.chars().all(|c| known.letters.contains(c)))
        {
            i += 1;
            continue;
        }
        let (name, value, width) = match word.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value), 1),
            _ => {
                // `-dp 80:80`: a port after letters without a value.
                let port = letters.len() > 1
                    && letters
                        .strip_suffix('p')
                        .is_some_and(|l| l.chars().all(|c| known.letters.contains(c)));
                let name = if port { "-p" } else { word.as_str() };
                (name, args.get(i + 1).map(String::as_str), 2)
            }
        };
        if !known.valued.contains(&name) || !value.is_some_and(|v| reads_value(name, v)) {
            return None;
        }
        i += width;
    }
    args.get(i..)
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
        // A name alone copies the variable from this computer.
        "-e" | "--env" | "--build-arg" => value.contains('=') && !varies(value),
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

/// Whether `part`, whose words are `argv`, runs a program Tamma knows with words it does not
/// (`map.<rejection>`): one of them may be a command of its own (`find -exec`).
fn listed_otherwise(part: &super::PartDecision, argv: &[String]) -> bool {
    part.reason.starts_with("map.")
        && argv
            .first()
            .is_some_and(|p| super::CommandMap::builtin_ref().forms_for(p).is_some())
}

/// Whether `program` is given by where it is: a file there may be any program, whatever its name.
fn by_path(program: &str) -> bool {
    program.contains(['/', '\\'])
}

/// Subcommands whose next words are the container's or a name: nothing after them says what the
/// program itself does.
const ENDS: &[&str] = &[
    "attach", "commit", "config", "cp", "create", "diff", "events", "export", "history", "images",
    "import", "info", "inspect", "kill", "load", "logs", "ls", "pause", "port", "ps", "pull",
    "rename", "restart", "run", "save", "scale", "search", "start", "stats", "stop", "tag", "top",
    "unpause", "up", "update", "version", "wait", "watch",
];

const PUBLISH: &str = "pkg.publish.public";
const SIGN_IN: &str = "account.credentials.change";
const DELETE: &str = "container.prune.global";

/// The action the matrix has for what a container program's words `args` say it does, when it is
/// a worse one than running a container: publish an image, sign in, delete volumes or what
/// belongs to other projects, or run a command in a container that exists. Global options may
/// stand anywhere in front, and Tamma does not know which of them take a value, so a word that
/// may be the subcommand counts as it.
fn worse_act(args: &[String]) -> Option<&'static str> {
    let has = |rest: &[String], short: char, long: &[&str]| {
        rest.iter().any(|w| match w.strip_prefix("--") {
            // A name cut short is still that option to some of these programs.
            Some(name) => {
                let name = name.split('=').next().unwrap_or(name);
                !name.is_empty() && long.iter().any(|l| l.starts_with(name))
            }
            None => w.starts_with('-') && w.contains(short),
        })
    };
    let mut group = "";
    for (i, word) in args.iter().enumerate() {
        if word.starts_with('-') {
            continue;
        }
        let rest = &args[i + 1..];
        let next = rest
            .iter()
            .find(|w| !w.starts_with('-'))
            .map(String::as_str);
        let act = match word.as_str() {
            "push" | "publish" | "farm" => Some(PUBLISH),
            "trust" if !matches!(next, Some("inspect" | "key" | "show")) => Some(PUBLISH),
            "imagetools" if next == Some("create") => Some(PUBLISH),
            "build" | "bake" | "b" if pushes(rest) => Some(PUBLISH),
            "login" => Some(SIGN_IN),
            "reset" => Some(DELETE),
            // A command in a container that exists: what it may reach is not in the call.
            "exec" => Some(super::SHELL_OPAQUE),
            "prune" => match group {
                "builder" | "buildx" | "network" => None,
                "image" if !has(rest, 'a', &["all"]) => None,
                _ => Some(DELETE),
            },
            "rm" | "remove" if matches!(group, "volume" | "machine") => Some(DELETE),
            "rm" | "remove" if has(rest, 'v', &["volumes"]) => Some(DELETE),
            "down" if has(rest, 'v', &["volumes", "rmi"]) => Some(DELETE),
            _ => None,
        };
        if act.is_some() {
            return act;
        }
        // The word after an option may be its value.
        let sure = i == 0 || !args[i - 1].starts_with('-');
        if sure && (ENDS.contains(&word.as_str()) || matches!(word.as_str(), "build" | "bake")) {
            return None;
        }
        group = word;
    }
    None
}

/// Whether the options of a build send what it made to a registry.
fn pushes(options: &[String]) -> bool {
    options.iter().enumerate().any(|(i, w)| {
        let reads_from = w.starts_with("--cache-from")
            || i.checked_sub(1)
                .is_some_and(|b| options[b] == "--cache-from");
        // A word that is `push` alone is a name.
        !reads_from && w != "push" && w.to_ascii_lowercase().split(',').any(sends)
    })
}

/// Whether one field of a build's option (`--push`, `push=1`, `--output=type=registry`) sends
/// the image away.
fn sends(field: &str) -> bool {
    let words = field.split('=').map(str::trim).collect::<Vec<_>>();
    words.iter().enumerate().any(|(i, key)| {
        let value = words.get(i + 1);
        match key.rsplit('.').next() {
            Some("push" | "--push") => !matches!(value, Some(&("false" | "f" | "0"))),
            Some("type" | "-otype") => value == Some(&"registry"),
            _ => false,
        }
    })
}

/// [`worse_act`] of the container commands `text` holds somewhere in its words, with backslashes
/// off and as written: one hides a letter in a POSIX shell and separates folders on Windows.
fn worse_act_within(text: &str) -> Option<&'static str> {
    let text = text.replace(['\'', '"'], "");
    let bare = worse_act_in(&text.replace('\\', ""));
    let written = worse_act_in(&text);
    // What the command does says more than that its program may be any.
    match bare {
        Some(act) if act != super::SHELL_OPAQUE => bare,
        _ => written.or(bare),
    }
}

fn worse_act_in(text: &str) -> Option<&'static str> {
    let words = text
        .split(|c: char| c.is_whitespace() || ";|&(){}<>`".contains(c))
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    (0..words.len())
        .filter(|i| is_container_program(&words[*i]))
        .find_map(|i| {
            worse_act(&words[i + 1..]).or(by_path(&words[i]).then_some(super::SHELL_OPAQUE))
        })
}

/// Whether the rules read `part` as a container command in full.
pub fn read_in_full(part: &super::PartDecision) -> bool {
    part.text.is_some()
        && matches!(part.command.as_str(), "docker" | "podman")
        && part.reason != super::CONTAINER_UNREAD
        && !not_taken_apart(part)
}

/// Marks each container command among `parts` that Tamma cannot fully read, and each part whose
/// words hold one ([`listed_otherwise`]). Each counts as the riskiest container action
/// ([`super::CONTAINER_HOST`]), or as the worse one its words name ([`worse_act`]). A part
/// already at that level keeps its action and level, and so does shell the rules could not take
/// apart. `words` gives a part's words and whether something in front changes its environment
/// or folder, and `level_of` an action's level.
pub(super) fn mark_unread(
    command: &str,
    parts: &mut [super::PartDecision],
    words: impl Fn(&str) -> (Vec<String>, bool),
    level_of: impl Fn(&str) -> u8,
) {
    let steered = names_settings(command);
    let moved = changes_path(command);
    let host = level_of(super::CONTAINER_HOST);
    let mark = |part: &mut super::PartDecision, act: Option<&str>| {
        super::CONTAINER_UNREAD.clone_into(&mut part.reason);
        let (action, level) = act
            .map(|a| (a, level_of(a)))
            .filter(|(_, level)| *level > host)
            .unwrap_or((super::CONTAINER_HOST, host));
        if part.level < level {
            action.clone_into(&mut part.action_id);
            part.level = level;
        }
    };
    let mut marked = false;
    for part in parts.iter_mut() {
        let Some(text) = part.text.clone() else {
            continue;
        };
        let (argv, changed) = words(&text);
        let path = moved || argv.first().is_some_and(|p| by_path(p));
        if part.reason == "rule" && part.level >= host && !not_taken_apart(part) && !path {
            continue;
        }
        let act = match read(&argv, changed || steered) {
            Reading::Unread => worse_act(&argv[1..]).or(path.then_some(super::SHELL_OPAQUE)),
            Reading::Other if listed_otherwise(part, &argv) && mentions(&text) > 0 => {
                worse_act_within(&text).or(path.then_some(super::SHELL_OPAQUE))
            }
            Reading::Read | Reading::Other => continue,
        };
        mark(part, act);
        marked = true;
    }
    // The model is not asked about a call with one of these in it, so a container command it
    // would have named counts the same.
    if marked {
        for part in parts.iter_mut() {
            if part.reason == super::ACTION_MISSING && read_in_full(part) {
                mark(part, None);
            }
        }
    }
}

/// Whether a shell call runs containers in a way Tamma cannot fully read: a part marked
/// [`super::CONTAINER_UNREAD`], or a container program named in a part the rules did not read
/// (anywhere in the call, when it holds a part they could not take apart). `texts` are the
/// strings the call runs. The model is never asked about such a call.
pub fn unread_container<'a>(
    texts: impl IntoIterator<Item = &'a str>,
    parts: &[super::PartDecision],
) -> bool {
    parts.iter().any(|p| p.reason == super::CONTAINER_UNREAD) || hidden_container(texts, parts)
}

/// Whether the container is not the only thing Tamma did not read in the call: the person
/// answers at every dial. Either a part marked [`super::CONTAINER_UNREAD`] stands beside a part
/// the rules did not read, or a container program is named in such a part (anywhere in the
/// call, when it holds a part they could not take apart).
pub fn hidden_container<'a>(
    texts: impl IntoIterator<Item = &'a str>,
    parts: &[super::PartDecision],
) -> bool {
    let unread = |p: &&super::PartDecision| {
        p.reason != super::CONTAINER_UNREAD && crate::orchestrator::unread(p)
    };
    if parts.iter().any(|p| p.reason == super::CONTAINER_UNREAD) && parts.iter().any(|p| unread(&p))
    {
        return true;
    }
    let named: usize = texts.into_iter().map(mentions).sum();
    if named == 0 {
        return false;
    }
    // A container command among the parts was looked at on its own ([`mark_unread`]). One
    // without its text was not.
    let (containers, others): (Vec<_>, Vec<_>) = parts.iter().partition(|p| {
        p.text.is_some()
            && !not_taken_apart(p)
            && (p.reason == super::CONTAINER_UNREAD
                || matches!(p.command.as_str(), "docker" | "podman"))
    });
    let named_in = |p: &super::PartDecision| p.text.as_deref().map_or(0, mentions);
    let taken_apart = !parts.is_empty() && !others.iter().any(|p| not_taken_apart(p));
    if taken_apart {
        others.iter().any(|p| unread(p) && named_in(p) > 0)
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
            "docker build . -t x -q",
            "docker run -dp 80:80 x",
            "docker run --rm -- x",
            "docker --help",
            "docker system df -v",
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
            "docker run -e A x",
            "docker run -dv 80:80 x",
            "docker run -- -v",
            "docker build . -t x y",
            "docker build . --allow x",
            "docker --help ps",
            "docker -v ps",
            "docker system info",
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
