//! Typed process execution. Platform tools (`xcrun`, `adb`, `ssh`, `xcodebuild`, `swift`) are
//! invoked with an explicit argv — never through a shell — and the child environment is
//! scrubbed of every runtime authority variable, so terminal / script entry points cannot
//! inherit OS input authority.

use std::collections::VecDeque;
use std::fmt::Debug;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use serde::Serialize;

use crate::audit::lock;
use crate::error::{codes, CuError, ErrorKind, Result};

/// Environment variable prefixes never passed to child tools.
pub const SCRUBBED_ENV_PREFIXES: &[&str] = &["TAMMA_CU_", "TAMMA_LEASE", "TAMMA_INPUT_"];

/// One typed invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Invocation {
    pub program: String,
    pub args: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
}

impl Invocation {
    pub fn new(program: &str, args: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Invocation {
            program: program.to_owned(),
            args: args.into_iter().map(Into::into).collect(),
            cwd: None,
        }
    }

    pub fn in_dir(mut self, cwd: &Path) -> Self {
        self.cwd = Some(cwd.to_owned());
        self
    }

    /// `program arg arg` for display (arguments are not shell-quoted; display only).
    pub fn display(&self) -> String {
        std::iter::once(self.program.as_str())
            .chain(self.args.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Captured process output.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Output {
    pub status: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl Output {
    pub fn success(&self) -> bool {
        self.status == Some(0)
    }

    pub fn stdout_text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    pub fn combined_text(&self) -> String {
        let mut s = String::from_utf8_lossy(&self.stdout).into_owned();
        s.push_str(&String::from_utf8_lossy(&self.stderr));
        s
    }
}

/// Runs invocations. Implementations must not use a shell.
pub trait CommandRunner: Send + Sync + Debug {
    /// Whether `program` can be found.
    fn available(&self, program: &str) -> bool;
    fn run(&self, inv: &Invocation) -> Result<Output>;
}

/// Runs real processes with a scrubbed environment.
#[derive(Debug, Clone, Default)]
pub struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn available(&self, program: &str) -> bool {
        which(program).is_some()
    }

    fn run(&self, inv: &Invocation) -> Result<Output> {
        let Some(path) = which(&inv.program) else {
            return Err(CuError::unavailable(format!(
                "`{}` was not found on PATH",
                inv.program
            )));
        };
        let mut cmd = Command::new(path);
        cmd.args(&inv.args);
        if let Some(cwd) = &inv.cwd {
            cmd.current_dir(cwd);
        }
        for (name, _) in std::env::vars_os() {
            let name = name.to_string_lossy().into_owned();
            if SCRUBBED_ENV_PREFIXES.iter().any(|p| name.starts_with(p)) {
                cmd.env_remove(&name);
            }
        }
        let out = cmd.output().map_err(|e| {
            CuError::new(
                ErrorKind::Unavailable,
                codes::COMMAND_FAILED,
                format!("could not start `{}`: {}", inv.program, e.kind()),
            )
        })?;
        Ok(Output {
            status: out.status.code(),
            stdout: out.stdout,
            stderr: out.stderr,
        })
    }
}

/// Finds an executable on `PATH` without spawning anything.
pub fn which(program: &str) -> Option<PathBuf> {
    if program.contains(std::path::MAIN_SEPARATOR) {
        let p = PathBuf::from(program);
        return p.is_file().then_some(p);
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        for candidate in candidates(&dir, program) {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(windows)]
fn candidates(dir: &Path, program: &str) -> Vec<PathBuf> {
    vec![dir.join(format!("{program}.exe")), dir.join(program)]
}

#[cfg(not(windows))]
fn candidates(dir: &Path, program: &str) -> Vec<PathBuf> {
    vec![dir.join(program)]
}

/// A deterministic runner for tests: records every invocation and replays scripted outputs
/// matched by program + argument prefix.
#[derive(Debug, Clone, Default)]
pub struct ScriptedRunner {
    inner: Arc<Mutex<ScriptState>>,
}

#[derive(Debug, Default)]
struct ScriptState {
    available: Vec<String>,
    rules: Vec<(Vec<String>, VecDeque<Output>)>,
    calls: Vec<Invocation>,
}

impl ScriptedRunner {
    pub fn new(available: &[&str]) -> Self {
        let runner = ScriptedRunner::default();
        lock(&runner.inner).available = available.iter().map(|s| (*s).to_owned()).collect();
        runner
    }

    /// Scripts the output for invocations whose `[program, args...]` starts with `prefix`.
    pub fn on(&self, prefix: &[&str], status: i32, stdout: &str) {
        let output = Output {
            status: Some(status),
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
        };
        let prefix: Vec<String> = prefix.iter().map(|s| (*s).to_owned()).collect();
        let mut st = lock(&self.inner);
        if let Some((_, q)) = st.rules.iter_mut().find(|(p, _)| *p == prefix) {
            q.push_back(output);
        } else {
            st.rules.push((prefix, VecDeque::from([output])));
        }
    }

    pub fn calls(&self) -> Vec<Invocation> {
        lock(&self.inner).calls.clone()
    }
}

impl CommandRunner for ScriptedRunner {
    fn available(&self, program: &str) -> bool {
        lock(&self.inner).available.iter().any(|p| p == program)
    }

    fn run(&self, inv: &Invocation) -> Result<Output> {
        let mut st = lock(&self.inner);
        st.calls.push(inv.clone());
        if !st.available.contains(&inv.program) {
            return Err(CuError::unavailable(format!(
                "`{}` was not found on PATH",
                inv.program
            )));
        }
        let argv: Vec<&str> = std::iter::once(inv.program.as_str())
            .chain(inv.args.iter().map(String::as_str))
            .collect();
        let best = st
            .rules
            .iter_mut()
            .filter(|(p, _)| p.len() <= argv.len() && p.iter().zip(&argv).all(|(a, b)| a == b))
            .max_by_key(|(p, _)| p.len());
        match best {
            Some((_, q)) => {
                let out = if q.len() > 1 {
                    q.pop_front().unwrap_or_default()
                } else {
                    q.front().cloned().unwrap_or_default()
                };
                Ok(out)
            }
            None => Ok(Output {
                status: Some(0),
                ..Output::default()
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn scripted_runner_matches_longest_prefix() {
        let r = ScriptedRunner::new(&["adb"]);
        r.on(&["adb"], 0, "generic");
        r.on(&["adb", "devices"], 0, "list");
        let out = r.run(&Invocation::new("adb", ["devices", "-l"])).unwrap();
        assert_eq!(out.stdout_text(), "list");
        assert!(r.run(&Invocation::new("xcrun", ["simctl"])).is_err());
        assert_eq!(r.calls().len(), 2);
    }

    #[test]
    fn which_never_finds_a_nonexistent_tool() {
        assert!(which("definitely-not-a-real-tool-tamma").is_none());
    }
}
