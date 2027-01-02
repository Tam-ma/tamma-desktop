//! The Seatbelt profile text for a policy without `TAMMA_SANDBOX_WRITE_ROOTS`, checked byte for
//! byte against the profile the code wrote before write roots existed
//! (`tests/golden/seatbelt_*.sb`). Only what depends on the machine is left out: the temporary
//! folder becomes `<ROOT>`, and the system read roots and the folders above them (which differ
//! with what is installed) are dropped from both sides.
//!
//! Regenerate with `TAMMA_UPDATE_GOLDEN=1 cargo test -p tamma-sandbox --test macos_profile_golden`
//! only when a change to the default profile is intended.
#![allow(clippy::disallowed_types)]
#![cfg(target_os = "macos")]
#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};

use tamma_sandbox::{Policy, PolicyBuilder, Purpose, RunPaths};

const PROBE: &str = "/usr/bin/true";

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    state: PathBuf,
    run: PathBuf,
    tmp: PathBuf,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let home = root.join("home");
    let state = home.join(".tamma");
    let run = state.join("worktrees").join("run-1");
    let tmp = state.join("worktrees").join("scratch").join("run-1");
    for d in [&home, &state, &run, &tmp, &run.join(".git")] {
        std::fs::create_dir_all(d).unwrap();
    }
    Fixture {
        _dir: dir,
        root,
        home,
        state,
        run,
        tmp,
    }
}

fn builder(f: &Fixture) -> PolicyBuilder {
    Policy::builder(
        Purpose::AgentCommand,
        RunPaths {
            run_root: f.run.clone(),
            scratch: f.tmp.clone(),
            home: f.home.clone(),
            state_root: f.state.clone(),
        },
    )
    .without_home_toolchains()
}

/// `profile` with the temporary folder written `<ROOT>` (`<ROOT_CI>` in a regex), and every path token naming a system
/// read root or a folder above one (or above the temporary folder) removed.
fn normalized(profile: &str, root: &Path, policy: &Policy) -> String {
    let machine = |p: &Path| {
        !p.starts_with(root)
            && (policy.read_roots().iter().any(|r| r.starts_with(p))
                || root.starts_with(p)
                || (Path::new(PROBE).starts_with(p) && p != Path::new(PROBE)))
    };
    // Case-insensitive prefix rules spell the temporary folder letter by letter.
    let root_ci: String = root
        .to_str()
        .unwrap()
        .chars()
        .map(|c| {
            if c.is_ascii_alphabetic() {
                format!("[{}{}]", c.to_ascii_lowercase(), c.to_ascii_uppercase())
            } else if ".^$|()[]{}*+?".contains(c) {
                format!("\\{c}")
            } else {
                c.to_string()
            }
        })
        .collect();
    let mut out = String::new();
    let profile = profile.replace(&root_ci, "<ROOT_CI>");
    for line in profile.lines() {
        let mut rest = line;
        let mut kept = String::new();
        loop {
            let next = ["(subpath \"", "(literal \""]
                .iter()
                .filter_map(|t| rest.find(t).map(|i| (i, *t)))
                .min_by_key(|(i, _)| *i);
            let Some((i, tok)) = next else {
                kept.push_str(rest);
                break;
            };
            let start = i + tok.len();
            let end = start + rest[start..].find("\")").unwrap();
            let path = Path::new(&rest[start..end]);
            // Keep the space before a dropped token out too.
            let before = &rest[..i];
            if machine(path) {
                kept.push_str(before.strip_suffix(' ').unwrap_or(before));
            } else {
                kept.push_str(before);
                kept.push_str(tok);
                kept.push_str(&rest[start..end].replace(root.to_str().unwrap(), "<ROOT>"));
                kept.push_str("\")");
            }
            rest = &rest[end + 2..];
        }
        out.push_str(&kept);
        out.push('\n');
    }
    out
}

fn check(name: &str, actual: &str) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("golden")
        .join(name);
    if std::env::var_os("TAMMA_UPDATE_GOLDEN").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, actual).unwrap();
    }
    let expected = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        actual, expected,
        "the profile without write roots changed ({name})"
    );
}

#[test]
fn profile_without_write_roots_is_unchanged() {
    let f = fixture();
    let policy = builder(&f).build().unwrap();
    let profile = tamma_sandbox::macos::render(&policy, Path::new(PROBE)).unwrap();
    check("seatbelt_plain.sb", &normalized(&profile, &f.root, &policy));
}

#[test]
fn local_server_profile_without_write_roots_is_unchanged() {
    let f = fixture();
    let policy = builder(&f)
        .local_servers()
        .tamma_ports(vec![4242])
        .loopback_ports(vec![3000])
        .build()
        .unwrap();
    let profile = tamma_sandbox::macos::render(&policy, Path::new(PROBE)).unwrap();
    check(
        "seatbelt_local_servers.sb",
        &normalized(&profile, &f.root, &policy),
    );
}

/// With write roots the profile reads the run folder but writes only the roots and the scratch
/// folder; everything else in it is as without them.
#[test]
fn write_roots_profile_writes_only_roots_and_scratch() {
    let f = fixture();
    let out = f.root.join("bench-out");
    std::fs::create_dir_all(&out).unwrap();
    let plain = builder(&f).build().unwrap();
    let policy = builder(&f).write_roots(vec![out.clone()]).build().unwrap();
    let profile = tamma_sandbox::macos::render(&policy, Path::new(PROBE)).unwrap();
    let q = |p: &Path| format!("(subpath \"{}\")", p.display());

    let rw: Vec<&str> = profile
        .lines()
        .filter(|l| l.starts_with("(allow file-read* file-write*"))
        .collect();
    assert_eq!(
        rw,
        vec![format!(
            "(allow file-read* file-write* {} {})",
            q(&out),
            q(&f.tmp)
        )]
    );
    assert!(profile.contains(&format!("(allow file-read* {})\n", q(&f.run))));
    // No other rule writes anywhere but the device files.
    for line in profile.lines().filter(|l| l.contains("file-write")) {
        assert!(
            line.starts_with("(allow file-read* file-write* ")
                || line
                    .starts_with("(allow file-read* file-write-data file-ioctl (literal \"/dev/")
                || line.starts_with("(deny file-write*"),
            "{line}"
        );
    }
    // The run's and write root's `.git`, `.claude`, `.mcp.json` and `.tamma` stay denied. Every
    // other line is in the plain profile, but for four: the lookups of the folders above the
    // writable ones, the run folder read only, the writable folders, and the deny-write line
    // covering both `run_root` and `write_roots`.
    let deny_write_line = profile
        .lines()
        .find(|l| l.starts_with("(deny file-write*"))
        .expect("deny file-write* rule");
    for protected in [".git", ".claude", ".mcp.json", ".tamma"] {
        assert!(
            deny_write_line.contains(&q(&f.run.join(protected))),
            "{protected} in run_root must stay write-denied: {deny_write_line}"
        );
        assert!(
            deny_write_line.contains(&q(&out.join(protected))),
            "{protected} in write_root must stay write-denied: {deny_write_line}"
        );
    }
    let plain = tamma_sandbox::macos::render(&plain, Path::new(PROBE)).unwrap();
    let differ: Vec<_> = profile
        .lines()
        .filter(|l| !plain.lines().any(|p| p == *l))
        .collect();
    assert_eq!(differ.len(), 4, "{differ:#?}");
}
