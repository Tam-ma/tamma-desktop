//! Keeping `agy` up to date, only when the person asks.
//!
//! Tamma starts `agy` with automatic updates off ([`super::antigravity_layout::DISABLE_AUTO_UPDATE_ENV`]).
//! Settings shows the installed version, a hint when a newer one is listed, and an **Update agy**
//! button that runs `agy update` ([`run_update`]).
//!
//! The hint comes from one place, [`latest_listed`]: today the public changelog
//! ([`CHANGELOG_URL`], the first `### [vX.Y.Z]` under `## Antigravity CLI`). Tamma never asks
//! `agy`'s own update service. The changelog can lag behind releases, so the hint is only a hint.

use std::io::Read;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::driver::{ErrorKind, ProviderError};

/// The public changelog the hint reads.
pub const CHANGELOG_URL: &str = "https://antigravity.google/docs/changelog.md";

/// How long one reading of the hint is kept.
const HINT_TTL: Duration = Duration::from_secs(6 * 60 * 60);

/// The most of the changelog Tamma reads.
const MAX_CHANGELOG_BYTES: u64 = 2 * 1024 * 1024;

/// How long `agy update` may run.
pub const UPDATE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// The newest `agy` version listed, as `X.Y.Z`. The one place the hint comes from: changing
/// where it comes from changes only this function.
pub fn latest_listed() -> Option<String> {
    cached(|| fetch_text(CHANGELOG_URL).and_then(|text| parse_changelog(&text)))
}

fn cached(read: impl FnOnce() -> Option<String>) -> Option<String> {
    static CACHE: Mutex<Option<(Instant, Option<String>)>> = Mutex::new(None);
    if let Ok(g) = CACHE.lock() {
        if let Some((at, value)) = g.as_ref() {
            if at.elapsed() < HINT_TTL {
                return value.clone();
            }
        }
    }
    let value = read();
    if let Ok(mut g) = CACHE.lock() {
        *g = Some((Instant::now(), value.clone()));
    }
    value
}

fn fetch_text(url: &str) -> Option<String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .ok()?;
    let resp = client.get(url).send().ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let mut text = String::new();
    resp.take(MAX_CHANGELOG_BYTES)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

/// The first `### [vX.Y.Z]` under `## Antigravity CLI`, as `X.Y.Z`.
pub fn parse_changelog(text: &str) -> Option<String> {
    let mut in_cli = false;
    for line in text.lines() {
        let line = line.trim();
        if let Some(title) = line.strip_prefix("## ") {
            in_cli = title.trim().eq_ignore_ascii_case("Antigravity CLI");
            continue;
        }
        if !in_cli {
            continue;
        }
        if let Some(rest) = line.strip_prefix("### [") {
            let version = rest.split(']').next()?.trim();
            let version = version.strip_prefix(['v', 'V']).unwrap_or(version);
            return parse(version).map(|_| version.to_owned());
        }
    }
    None
}

fn parse(version: &str) -> Option<(u64, u64, u64)> {
    let core = version.trim().split(['-', '+']).next()?;
    let mut parts = core.split('.').map(|p| p.parse::<u64>().ok());
    let found = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(found)
}

/// Whether `listed` is newer than `installed` (both `X.Y.Z`). Unreadable versions are not.
pub fn is_newer(installed: &str, listed: &str) -> bool {
    matches!((parse(installed), parse(listed)), (Some(a), Some(b)) if b > a)
}

/// Runs `<program> update` once, on the person's request. Its output is not kept.
pub fn run_update(
    program: &str,
    env: &[(String, String)],
    timeout: Duration,
) -> Result<(), ProviderError> {
    let out = crate::detect::run_probe_command(program, &["update".to_owned()], env, None, timeout)
        .map_err(|e| {
            ProviderError::new(
                ErrorKind::Unavailable,
                format!("could not start agy: {}", e.kind()),
            )
        })?;
    if out.timed_out {
        return Err(ProviderError::new(
            ErrorKind::Unavailable,
            "agy update did not finish in time",
        ));
    }
    if !out.success {
        return Err(ProviderError::new(
            ErrorKind::Unavailable,
            "agy update didn't finish; try again, or update agy in a terminal",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hint_is_the_first_cli_release_listed() {
        let text = "# Changelog\n\n## Antigravity IDE\n\n### [v9.9.9] - 2026-11-30\n\n\
            ## Antigravity CLI\n\nIntro.\n\n### [v1.5.16] - 2026-11-01\n- fixes\n\n### [v1.5.15]\n\n\
            ## Other\n### [v8.0.0]\n";
        assert_eq!(parse_changelog(text).as_deref(), Some("1.5.16"));
        assert_eq!(parse_changelog("## Antigravity CLI\n### [soon]\n"), None);
        assert_eq!(parse_changelog("## Antigravity IDE\n### [v1.0.0]\n"), None);
        assert_eq!(parse_changelog(""), None);
    }

    #[test]
    fn only_a_higher_version_is_newer() {
        assert!(is_newer("1.5.16", "1.5.22"));
        assert!(is_newer("1.5.22", "1.6.0"));
        assert!(!is_newer("1.5.22", "1.5.16"), "the changelog can lag");
        assert!(!is_newer("1.5.22", "1.5.22"));
        assert!(!is_newer("unknown", "1.5.22"));
    }

    #[test]
    fn a_hint_is_read_once_and_kept() {
        let mut calls = 0;
        let first = cached(|| {
            calls += 1;
            Some("1.5.30".to_owned())
        });
        let second = cached(|| {
            calls += 1;
            None
        });
        assert_eq!(first, second);
        assert_eq!(calls, 1);
    }

    #[cfg(unix)]
    #[test]
    fn update_runs_only_the_update_command() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let agy = dir.path().join("agy");
        let seen = dir.path().join("seen");
        std::fs::write(
            &agy,
            format!(
                "#!/bin/sh\necho \"$@\" > '{}'\n[ \"$1\" = update ] && exit 0\nexit 3\n",
                seen.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&agy, std::fs::Permissions::from_mode(0o755)).unwrap();
        run_update(&agy.to_string_lossy(), &[], Duration::from_secs(10)).unwrap();
        assert_eq!(std::fs::read_to_string(&seen).unwrap().trim(), "update");
    }
}
