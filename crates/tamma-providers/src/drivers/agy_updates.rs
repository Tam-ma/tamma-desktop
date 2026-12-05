//! Keeping `agy` up to date, only when the person asks.
//!
//! Tamma starts `agy` with automatic updates off ([`super::antigravity_layout::DISABLE_AUTO_UPDATE_ENV`]).
//! Settings shows the installed version, a hint when a newer one is listed, and an **Update agy**
//! button that runs `agy update` ([`run_update`]).
//!
//! The hint comes from one place, [`latest_listed`]:
//!
//! 1. **The updater service `agy` itself reads** ([`UPDATER_BASE`]): one plain `GET
//!    {UPDATER_BASE}/manifests/{os}_{arch}.json` (Go's names: `darwin_arm64`, `linux_amd64`,
//!    `windows_amd64`, …), the same file `agy`'s own check fetches. Its answer is public release
//!    metadata: `{"version": "1.5.22", "url": "<public download>", "sha512": "…"}`; only
//!    `version` is read, and only as `X.Y.Z`. The request carries nothing of the person's:
//!    no credential, cookie, account or environment value (not even a proxy setting), only a
//!    generic `User-Agent`. https to that one host, no redirects, 10 seconds at most.
//! 2. **The public changelog** ([`CHANGELOG_URL`], the first `### [vX.Y.Z]` under
//!    `## Antigravity CLI`), when the service can't be reached, answers anything unexpected, or
//!    this platform has no file there. It can lag behind releases.
//!
//! Either way it is only a hint: nothing is downloaded or installed. Installing happens only
//! through **Update agy** (`agy update`).

use std::io::Read;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::driver::{ErrorKind, ProviderError};

/// The public changelog the hint reads.
pub const CHANGELOG_URL: &str = "https://antigravity.google/docs/changelog.md";

/// How long one reading of the hint is kept.
const HINT_TTL: Duration = Duration::from_secs(6 * 60 * 60);

/// How long a failed reading is kept, so the next try isn't hours away.
const FAILED_HINT_TTL: Duration = Duration::from_secs(5 * 60);

/// How long one reading may take.
pub const HINT_TIMEOUT: Duration = Duration::from_secs(10);

/// The most redirects one reading follows.
const MAX_REDIRECTS: usize = 3;

/// The only other host a redirect may lead to.
const CHANGELOG_HOST: &str = "antigravity.google";

/// The most of the changelog Tamma reads.
const MAX_CHANGELOG_BYTES: u64 = 2 * 1024 * 1024;

/// How long `agy update` may run.
pub const UPDATE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// The base address of the updater service `agy` reads (its `release_base_url` default).
pub const UPDATER_BASE: &str =
    "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app";

/// The `User-Agent` of the updater request: generic, nothing about the person or machine.
const UPDATER_USER_AGENT: &str = "Tamma";

/// The most of the updater's answer Tamma reads.
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;

/// Where a hint came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HintSource {
    /// The updater service `agy` itself reads.
    Updater,
    /// The public changelog (the fallback).
    Changelog,
}

/// A newer version listed, and where it was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub version: String,
    pub source: HintSource,
}

/// The newest `agy` version listed, as `X.Y.Z`. See [`latest_hint`].
pub fn latest_listed() -> Option<String> {
    latest_hint().map(|l| l.version)
}

/// The newest `agy` version listed, and where it came from: the updater service, else the
/// changelog. The one place the hint comes from. It may fetch, so it never runs while the
/// person waits for the installed version ([`cached_hint`] does).
pub fn latest_hint() -> Option<Listed> {
    cached(|| {
        hint_from(
            || {
                platform_file(std::env::consts::OS, std::env::consts::ARCH)
                    .and_then(|file| read_updater(UPDATER_BASE, &file, HINT_TIMEOUT))
            },
            || fetch_text(CHANGELOG_URL).and_then(|text| parse_changelog(&text)),
        )
    })
}

/// The updater's answer when there is one, else the changelog's (asked only then).
fn hint_from(
    updater: impl FnOnce() -> Option<String>,
    changelog: impl FnOnce() -> Option<String>,
) -> Option<Listed> {
    if let Some(version) = updater() {
        return Some(Listed {
            version,
            source: HintSource::Updater,
        });
    }
    changelog().map(|version| Listed {
        version,
        source: HintSource::Changelog,
    })
}

/// The newest version listed from the last reading, when it is still fresh. Never fetches.
pub fn cached_listed() -> Option<Option<String>> {
    cached_hint().map(|l| l.map(|l| l.version))
}

/// The hint from the last reading, when it is still fresh. Never fetches. `None` when there is
/// no fresh reading; `Some(None)` when the last reading found nothing.
pub fn cached_hint() -> Option<Option<Listed>> {
    CACHE
        .lock()
        .ok()?
        .as_ref()
        .filter(|(at, value)| at.elapsed() < ttl(value))
        .map(|(_, value)| value.clone())
}

static CACHE: Mutex<Option<(Instant, Option<Listed>)>> = Mutex::new(None);

fn ttl(value: &Option<Listed>) -> Duration {
    if value.is_some() {
        HINT_TTL
    } else {
        FAILED_HINT_TTL
    }
}

fn cached(read: impl FnOnce() -> Option<Listed>) -> Option<Listed> {
    if let Some(value) = cached_hint() {
        return value;
    }
    let value = read();
    if let Ok(mut g) = CACHE.lock() {
        *g = Some((Instant::now(), value.clone()));
    }
    value
}

/// The updater's file for this platform, by Go's names (`darwin_arm64.json`). `None` for a
/// platform the service has no file for: the changelog is read instead.
pub fn platform_file(os: &str, arch: &str) -> Option<String> {
    let os = match os {
        "macos" => "darwin",
        "linux" => "linux",
        "windows" => "windows",
        _ => return None,
    };
    let arch = match arch {
        "aarch64" => "arm64",
        "x86_64" => "amd64",
        _ => return None,
    };
    Some(format!("{os}_{arch}.json"))
}

/// Whether `text` is a plain `X.Y.Z` version: three groups of ASCII digits.
fn plain_version(text: &str) -> bool {
    let parts: Vec<&str> = text.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 9 && p.bytes().all(|b| b.is_ascii_digit()))
}

/// The `version` the updater lists for `file`, read with one plain `GET {base}/manifests/{file}`:
/// no credential, cookie, proxy or redirect, a generic `User-Agent`, at most `timeout`. `None`
/// for anything but a success whose body is a JSON object with a `version` of `X.Y.Z`.
fn read_updater(base: &str, file: &str, timeout: Duration) -> Option<String> {
    let url = format!("{base}/manifests/{file}");
    let client = reqwest::blocking::Client::builder()
        .timeout(timeout)
        .connect_timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        // https always outside tests; only the loopback test fixtures use plain http.
        .https_only(cfg!(not(test)) || base.starts_with("https://"))
        .user_agent(UPDATER_USER_AGENT)
        .build()
        .ok()?;
    let resp = client.get(url).send().ok()?;
    if resp.status() != reqwest::StatusCode::OK {
        return None;
    }
    let mut body = Vec::new();
    resp.take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut body)
        .ok()?;
    if body.len() as u64 > MAX_MANIFEST_BYTES {
        return None;
    }
    parse_manifest(&body)
}

/// The `version` of the updater's answer, when it is a JSON object whose `version` is `X.Y.Z`.
pub fn parse_manifest(body: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let version = value.as_object()?.get("version")?.as_str()?;
    plain_version(version).then(|| version.to_owned())
}

/// Whether a redirect from `from` may be followed to `to`: https only, to the same host or
/// [`CHANGELOG_HOST`].
fn redirect_allowed(from: &reqwest::Url, to: &reqwest::Url) -> bool {
    to.scheme() == "https"
        && to
            .host_str()
            .is_some_and(|h| Some(h) == from.host_str() || h.eq_ignore_ascii_case(CHANGELOG_HOST))
}

fn fetch_text(url: &str) -> Option<String> {
    let policy = reqwest::redirect::Policy::custom(|attempt| {
        let allowed = attempt.previous().len() <= MAX_REDIRECTS
            && attempt
                .previous()
                .last()
                .is_some_and(|from| redirect_allowed(from, attempt.url()));
        if allowed {
            attempt.follow()
        } else {
            attempt.stop()
        }
    });
    let client = reqwest::blocking::Client::builder()
        .timeout(HINT_TIMEOUT)
        .redirect(policy)
        .https_only(true)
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
    agent_pids: &tamma_core::agent_pids::AgentPidRegistry,
) -> Result<(), ProviderError> {
    // The one agy run without Tamma's "no automatic updates": this is the update.
    let env: Vec<(String, String)> = env
        .iter()
        .filter(|(k, _)| {
            !k.eq_ignore_ascii_case(super::antigravity_layout::DISABLE_AUTO_UPDATE_ENV)
        })
        .cloned()
        .collect();
    let out = crate::detect::run_probe_command(
        program,
        &["update".to_owned()],
        &env,
        None,
        timeout,
        agent_pids,
    )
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
    fn a_hint_is_read_once_and_kept_and_a_failure_only_briefly() {
        // One test owns the shared cache, so nothing else races it.
        *CACHE.lock().unwrap() = None;
        assert_eq!(
            cached_listed(),
            None,
            "nothing read yet: never fetched here"
        );
        let listed = |source| Listed {
            version: "1.5.30".to_owned(),
            source,
        };
        let mut calls = 0;
        let first = cached(|| {
            calls += 1;
            Some(listed(HintSource::Updater))
        });
        let second = cached(|| {
            calls += 1;
            None
        });
        assert_eq!(first, second);
        assert_eq!(calls, 1);
        assert_eq!(cached_listed(), Some(Some("1.5.30".to_owned())));
        assert_eq!(cached_hint(), Some(Some(listed(HintSource::Updater))));
        assert_eq!(latest_hint(), Some(listed(HintSource::Updater)));
        assert_eq!(latest_listed().as_deref(), Some("1.5.30"));

        // A failed reading is kept for minutes, not hours.
        let old = Instant::now()
            .checked_sub(Duration::from_secs(10 * 60))
            .unwrap();
        *CACHE.lock().unwrap() = Some((old, None));
        assert_eq!(cached_listed(), None);
        *CACHE.lock().unwrap() = Some((old, Some(listed(HintSource::Changelog))));
        assert_eq!(cached_listed(), Some(Some("1.5.30".to_owned())));
        *CACHE.lock().unwrap() = None;
    }

    /// What the updater answered for `darwin_arm64.json` (public release metadata).
    const MANIFEST: &str = r#"{
  "version": "1.5.22",
  "url": "https://storage.googleapis.com/antigravity-public/antigravity-cli/1.5.22-5241614164164608/darwin-arm/cli_mac_arm64.tar.gz",
  "sha512": "0c48778d90b3e30b90d037e5049b359f4b74c90b63bf080d68f3362808a948aaf09e5476ad114b962c0135a5a6c91a1490228266bf406d5b5d3d0aee423e2f80"
}"#;

    /// A one-request HTTP server: answers with `response` after `delay`, and returns the
    /// request it got (head only).
    fn fake_updater(
        response: String,
        delay: Duration,
    ) -> (String, std::thread::JoinHandle<String>) {
        use std::io::{BufRead, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
            let mut head = String::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                head.push_str(&line);
            }
            std::thread::sleep(delay);
            let mut stream = stream;
            let _ = stream.write_all(response.as_bytes());
            head
        });
        (base, handle)
    }

    fn reply(status: &str, headers: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{body}",
            body.len()
        )
    }

    #[test]
    fn the_updater_answer_gives_the_version() {
        let (base, server) = fake_updater(
            reply("200 OK", "Content-Type: application/json\r\n", MANIFEST),
            Duration::ZERO,
        );
        assert_eq!(
            read_updater(&base, "darwin_arm64.json", Duration::from_secs(5)).as_deref(),
            Some("1.5.22")
        );
        let head = server.join().unwrap();
        let lower = head.to_ascii_lowercase();
        assert!(
            head.starts_with("GET /manifests/darwin_arm64.json HTTP/1.1\r\n"),
            "{head}"
        );
        // Version only: nothing of the person's goes with it.
        for name in [
            "authorization",
            "cookie",
            "proxy-authorization",
            "x-goog",
            "x-api-key",
        ] {
            assert!(!lower.contains(name), "{name} in {head}");
        }
        assert!(lower.contains("user-agent: tamma\r\n"), "{head}");
        let names: Vec<&str> = lower
            .lines()
            .skip(1)
            .filter_map(|l| l.split(':').next())
            .collect();
        assert!(
            names
                .iter()
                .all(|n| ["host", "user-agent", "accept", "accept-encoding"].contains(n)),
            "{names:?}"
        );
    }

    #[test]
    fn anything_unexpected_from_the_updater_is_no_answer() {
        for body in [
            r#"{"version": "1.5"}"#,
            r#"{"version": "v1.5.30"}"#,
            r#"{"version": "1.5.30-beta"}"#,
            r#"{"version": "1.5.30 "}"#,
            r#"{"version": 1}"#,
            r#"{"latest": "1.5.30"}"#,
            r#"["1.5.30"]"#,
            "1.5.30",
            "<html>oops</html>",
            "",
        ] {
            let (base, server) = fake_updater(reply("200 OK", "", body), Duration::ZERO);
            assert_eq!(
                read_updater(&base, "darwin_arm64.json", Duration::from_secs(5)),
                None,
                "{body}"
            );
            server.join().unwrap();
        }
        let (base, server) = fake_updater(reply("404 Not Found", "", "{}"), Duration::ZERO);
        assert_eq!(
            read_updater(&base, "plan9_mips.json", Duration::from_secs(5)),
            None
        );
        server.join().unwrap();
        // Too big to be the manifest.
        let big = format!(
            r#"{{"version": "1.5.30", "pad": "{}"}}"#,
            "x".repeat(70_000)
        );
        let (base, server) = fake_updater(reply("200 OK", "", &big), Duration::ZERO);
        assert_eq!(
            read_updater(&base, "darwin_arm64.json", Duration::from_secs(5)),
            None
        );
        server.join().unwrap();
    }

    #[test]
    fn a_slow_or_redirected_updater_is_no_answer() {
        let (base, server) =
            fake_updater(reply("200 OK", "", MANIFEST), Duration::from_millis(1500));
        let started = Instant::now();
        assert_eq!(
            read_updater(&base, "darwin_arm64.json", Duration::from_millis(300)),
            None
        );
        assert!(started.elapsed() < Duration::from_secs(1));
        server.join().unwrap();

        // A redirect is never followed, to another host or anywhere else.
        let (elsewhere, other) = fake_updater(reply("200 OK", "", MANIFEST), Duration::ZERO);
        let (base, server) = fake_updater(
            reply(
                "302 Found",
                &format!("Location: {elsewhere}/manifests/darwin_arm64.json\r\n"),
                "",
            ),
            Duration::ZERO,
        );
        assert_eq!(
            read_updater(&base, "darwin_arm64.json", Duration::from_secs(5)),
            None
        );
        server.join().unwrap();
        assert!(!other.is_finished(), "the other host was never asked");
    }

    #[test]
    fn the_changelog_is_asked_only_without_an_updater_answer() {
        let mut asked = false;
        assert_eq!(
            hint_from(
                || Some("1.5.30".to_owned()),
                || {
                    asked = true;
                    Some("1.5.16".to_owned())
                }
            ),
            Some(Listed {
                version: "1.5.30".to_owned(),
                source: HintSource::Updater
            })
        );
        assert!(!asked);
        assert_eq!(
            hint_from(|| None, || Some("1.5.16".to_owned())),
            Some(Listed {
                version: "1.5.16".to_owned(),
                source: HintSource::Changelog
            })
        );
        assert_eq!(hint_from(|| None, || None), None);
    }

    #[test]
    fn each_platform_has_go_s_name_or_none() {
        assert_eq!(
            platform_file("macos", "aarch64").as_deref(),
            Some("darwin_arm64.json")
        );
        assert_eq!(
            platform_file("macos", "x86_64").as_deref(),
            Some("darwin_amd64.json")
        );
        assert_eq!(
            platform_file("linux", "x86_64").as_deref(),
            Some("linux_amd64.json")
        );
        assert_eq!(
            platform_file("linux", "aarch64").as_deref(),
            Some("linux_arm64.json")
        );
        assert_eq!(
            platform_file("windows", "x86_64").as_deref(),
            Some("windows_amd64.json")
        );
        assert_eq!(platform_file("freebsd", "x86_64"), None);
        assert_eq!(platform_file("linux", "riscv64"), None);
        assert_eq!(
            parse_manifest(MANIFEST.as_bytes()).as_deref(),
            Some("1.5.22")
        );
        // The real service is never asked in tests.
        assert!(UPDATER_BASE.starts_with("https://antigravity-cli-auto-updater-"));
    }

    #[test]
    fn redirects_stay_on_https_and_the_changelog_host() {
        let from = reqwest::Url::parse(CHANGELOG_URL).unwrap();
        let ok = |to: &str| redirect_allowed(&from, &reqwest::Url::parse(to).unwrap());
        assert!(ok("https://antigravity.google/docs/changelog"));
        assert!(ok("https://ANTIGRAVITY.google/x"));
        assert!(!ok("http://antigravity.google/docs/changelog.md"));
        assert!(!ok("https://antigravity.google.example.com/x"));
        assert!(!ok("https://example.com/changelog.md"));
        let cdn = reqwest::Url::parse("https://cdn.example.com/a").unwrap();
        assert!(redirect_allowed(
            &cdn,
            &reqwest::Url::parse("https://cdn.example.com/b").unwrap()
        ));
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
                "#!/bin/sh\necho \"$@ auto-update-off=${{AGY_CLI_DISABLE_AUTO_UPDATE:-unset}}\" > '{}'\n\
                 [ \"$1\" = update ] && exit 0\nexit 3\n",
                seen.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&agy, std::fs::Permissions::from_mode(0o755)).unwrap();
        run_update(
            &agy.to_string_lossy(),
            &[(
                super::super::antigravity_layout::DISABLE_AUTO_UPDATE_ENV.to_owned(),
                "true".to_owned(),
            )],
            Duration::from_secs(10),
            &tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(&seen).unwrap().trim(),
            "update auto-update-off=unset"
        );
    }
}
