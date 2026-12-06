#![cfg_attr(test, allow(clippy::disallowed_types))]
#![deny(unsafe_code)]
//! The bundled `uniffi-bindgen` CLI (identical to upstream), plus a strict post-pass for the
//! Kotlin output.
//!
//! UniFFI 0.29's Kotlin templates collide with two names this component uses, and the
//! generated file would not compile:
//!
//! 1. `SaqrFfiError::Refused { code, message }` — a constructor property named `message`
//!    redeclares `Throwable.message`, which the template also overrides. The fixup keeps the
//!    constructor parameter and makes `message` a plain override carrying the Rust message.
//! 2. `SaqrNoiseSession::close()` — collides with the `AutoCloseable.close()` UniFFI adds to
//!    every object (which frees the Rust handle). The Rust method is exposed to Kotlin as
//!    `closeSession()`; the FFI symbol it calls is unchanged.
//!
//! Renaming on the Rust side would also rename the Swift API pinned in `apps/ios/Bindings/`,
//! so the fix is Kotlin-only. Every rewrite must match exactly as often as expected or the
//! generator fails — an upstream template change can never slip through half-applied.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// `(what, generated text, replacement, expected occurrences)`.
const KOTLIN_FIXUPS: [(&str, &str, &str, usize); 2] = [
    (
        "SaqrFfiException.Refused.message vs Throwable.message",
        "        val `message`: kotlin.String\n        ) : SaqrFfiException() {\n        override val message\n            get() = \"code=${ `code` }, message=${ `message` }\"\n",
        "        `message`: kotlin.String\n        ) : SaqrFfiException() {\n        override val message: kotlin.String = `message`\n",
        1,
    ),
    (
        "SaqrNoiseSession.close() vs AutoCloseable.close()",
        "fun `close`()",
        "fun `closeSession`()",
        2,
    ),
];

fn fix_kotlin(source: &str) -> Result<String, String> {
    let mut out = source.to_owned();
    for (what, from, to, expected) in KOTLIN_FIXUPS {
        let found = out.matches(from).count();
        if found != expected {
            return Err(format!(
                "Kotlin fixup `{what}`: expected {expected} match(es), found {found} — \
                 the UniFFI Kotlin templates changed; revisit src/bin/uniffi-bindgen.rs"
            ));
        }
        out = out.replace(from, to);
    }
    Ok(out)
}

/// The value following `long`/`short` (`--flag value` or `--flag=value`).
fn arg_value(args: &[String], long: &str, short: &str) -> Option<String> {
    args.iter().enumerate().find_map(|(i, a)| {
        if a == long || a == short {
            args.get(i + 1).cloned()
        } else {
            a.strip_prefix(&format!("{long}=")).map(str::to_owned)
        }
    })
}

/// Only the generated component file is touched, even when `--out-dir` is a source root.
const KOTLIN_FILE: &str = "tamma_saqr_ffi.kt";

fn kotlin_files(dir: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            kotlin_files(&path, found);
        } else if path.file_name().is_some_and(|n| n == KOTLIN_FILE) {
            found.push(path);
        }
    }
}

fn rewrite_kotlin_file(path: &Path) -> Result<(), String> {
    let source = fs::read_to_string(path).map_err(|error| error.to_string())?;
    let fixed = fix_kotlin(&source)?;
    fs::write(path, fixed).map_err(|error| error.to_string())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    uniffi::uniffi_bindgen_main();

    let is_generate = args.get(1).is_some_and(|a| a == "generate");
    let kotlin = arg_value(&args, "--language", "-l").is_some_and(|l| l == "kotlin");
    let Some(out_dir) = arg_value(&args, "--out-dir", "-o").filter(|_| is_generate && kotlin)
    else {
        return ExitCode::SUCCESS;
    };
    let mut files = Vec::new();
    kotlin_files(Path::new(&out_dir), &mut files);
    for file in files {
        if let Err(e) = rewrite_kotlin_file(&file) {
            eprintln!("{}: {e}", file.display());
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    pub(super) fn sample() -> String {
        format!(
            "interface I {{\n    {close}\n}}\n{err}class C {{ override {close} }}\n",
            close = KOTLIN_FIXUPS[1].1,
            err = KOTLIN_FIXUPS[0].1
        )
    }

    #[test]
    fn rewrites_every_known_collision() {
        let fixed = fix_kotlin(&sample()).unwrap();
        assert!(!fixed.contains("fun `close`()"));
        assert_eq!(fixed.matches("fun `closeSession`()").count(), 2);
        assert!(fixed.contains("override val message: kotlin.String = `message`"));
        assert!(!fixed.contains("val `message`"));
    }

    #[test]
    fn refuses_to_half_apply_when_templates_drift() {
        let drifted = sample().replacen(KOTLIN_FIXUPS[1].1, "fun `shutdown`()", 1);
        assert!(fix_kotlin(&drifted).unwrap_err().contains("expected 2"));
        assert!(fix_kotlin("no generated code here").is_err());
    }

    #[test]
    fn parses_flag_values() {
        let args: Vec<String> = ["bin", "generate", "-l", "kotlin", "--out-dir=/x"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        assert_eq!(
            arg_value(&args, "--language", "-l").as_deref(),
            Some("kotlin")
        );
        assert_eq!(arg_value(&args, "--out-dir", "-o").as_deref(), Some("/x"));
    }
}

#[cfg(test)]
mod file_tests {
    use super::*;
    #[test]
    fn unreadable_and_unwritable_kotlin_outputs_report_the_io_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(KOTLIN_FILE);
        let error = fs::read_to_string(&path).unwrap_err();
        assert_eq!(rewrite_kotlin_file(&path).unwrap_err(), error.to_string());
        let src = tests::sample();
        fs::write(&path, &src).unwrap();
        let writable = fs::metadata(&path).unwrap().permissions();
        let mut readonly = writable.clone();
        readonly.set_readonly(true);
        fs::set_permissions(&path, readonly).unwrap();
        // Privileged Unix processes can write a read-only file.
        if let Err(error) = fs::OpenOptions::new().write(true).open(&path) {
            assert_eq!(rewrite_kotlin_file(&path).unwrap_err(), error.to_string());
            assert_eq!(fs::read_to_string(&path).unwrap(), src);
        }
        fs::set_permissions(&path, writable).unwrap();
        rewrite_kotlin_file(&path).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            fix_kotlin(&src).unwrap()
        );
    }
}
