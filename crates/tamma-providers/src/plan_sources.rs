//! Live plan limits and renewal dates read from each tool's own stored sign-in.
//!
//! * **Kimi Code** — the OAuth access token Kimi keeps in `<KIMI_CODE_HOME>/credentials/` is
//!   sent to Kimi's `GET <base_url>/usages`. The token lives about 15 minutes and Kimi renews
//!   it only when Kimi itself runs, so an expired token is reported as
//!   [`ProviderError::token_lapsed`]: the hub keeps the last-good readings, marked stale.
//! * **Z.ai / GLM** — the API key the GLM agent saved (or `Z_AI_API_KEY` in the account
//!   environment) is sent to the Coding Plan quota endpoint.
//! * **Renewal dates** — Kimi's monthly window reset, the paid-through date in the Codex sign-in
//!   token, and an estimated monthly cycle from Claude's subscription start.
//!
//! Every credential is read only, used for one request to the vendor's own endpoint and never
//! logged, stored or returned. (Idea credit: the community t3code-usage-dashboard project.)

use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use crate::driver::{ErrorKind, ProviderError};
use crate::probers::instant_ms;
use crate::usage::{PlanRenewal, Provenance, UsageSnapshot, UsageWindow, WindowKind};

const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
/// A token this close to expiry is treated as lapsed.
const EXPIRY_MARGIN_MS: i64 = 30_000;
const MAX_CREDENTIAL_BYTES: u64 = 256 * 1024;

const KIMI_DEFAULT_OAUTH: &str = "https://auth.kimi.com";
const KIMI_DEFAULT_BASE: &str = "https://api.kimi.com/coding/v1";
const ZAI_DEFAULT_BASE: &str = "https://api.z.ai/api/coding/paas/v4";
const ZAI_HOSTS: &[&str] = &["api.z.ai", "open.bigmodel.cn", "dev.bigmodel.cn"];

/// One authenticated GET: `(url, authorization header value)` → `(status, JSON body)`.
pub type HttpGet<'a> = &'a dyn Fn(&str, &str) -> Result<(u16, Value), ProviderError>;

/// The real transport: HTTPS only, no redirects, bounded time.
pub fn https_get(url: &str, authorization: &str) -> Result<(u16, Value), ProviderError> {
    let parsed = reqwest::Url::parse(url)
        .map_err(|_| ProviderError::new(ErrorKind::Unknown, "invalid limits endpoint"))?;
    if parsed.scheme() != "https" {
        return Err(ProviderError::unsupported(
            "limits endpoints must use HTTPS",
        ));
    }
    let client = reqwest::blocking::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| ProviderError::new(ErrorKind::Unavailable, "could not start a request"))?;
    let resp = client
        .get(parsed)
        .header(reqwest::header::AUTHORIZATION, authorization)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .map_err(|_| {
            ProviderError::new(ErrorKind::Unavailable, "the limits service did not answer")
        })?;
    let status = resp.status().as_u16();
    let body = resp.json::<Value>().unwrap_or(Value::Null);
    Ok((status, body))
}

fn read_json(path: &Path) -> Option<Value> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_CREDENTIAL_BYTES {
        return None;
    }
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn read_toml(path: &Path) -> Option<toml::Value> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_CREDENTIAL_BYTES {
        return None;
    }
    let doc: toml::Table = toml::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    Some(toml::Value::Table(doc))
}

fn window(
    id: &str,
    kind: WindowKind,
    label: &str,
    used: f64,
    resets: Option<i64>,
    mins: Option<u32>,
) -> UsageWindow {
    UsageWindow {
        id: id.into(),
        kind,
        label: label.into(),
        used_percent: used.clamp(0.0, 100.0),
        resets_at_ms: resets,
        window_duration_mins: mins,
        model_scope: None,
        group: None,
        provenance: Provenance::UpstreamProbe,
    }
}

fn non_negative(v: Option<&Value>) -> Option<f64> {
    let v = v?;
    let n = v
        .as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))?;
    (n.is_finite() && n >= 0.0).then_some(n)
}

fn sha256_hex(s: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(s.as_bytes()))
}

// -------------------------------------------------------------------------------------------
// Kimi Code.
// -------------------------------------------------------------------------------------------

const KIMI_WINDOWS: &[(&str, &str, WindowKind, u32)] = &[
    ("limit_5h", "5-hour", WindowKind::Session, 300),
    ("limit_7d", "Weekly", WindowKind::Weekly, 10_080),
    ("limit_month_total", "Monthly", WindowKind::Monthly, 43_200),
];

fn unit_minutes(unit: &str) -> Option<u32> {
    match unit {
        "TIME_UNIT_MINUTE" => Some(1),
        "TIME_UNIT_HOUR" => Some(60),
        "TIME_UNIT_DAY" => Some(1_440),
        "TIME_UNIT_WEEK" => Some(10_080),
        _ => None,
    }
}

/// Kimi `GET /usages` body → a full snapshot (windows plus the monthly renewal).
pub fn parse_kimi_usages(body: &Value, now_ms: i64) -> Result<UsageSnapshot, ProviderError> {
    let mut windows: Vec<UsageWindow> = Vec::new();
    for (key, label, kind, mins) in KIMI_WINDOWS {
        let entry = body.pointer(&format!("/usages/{key}"));
        let Some(ratio) = non_negative(entry.and_then(|e| e.get("used_ratio"))) else {
            continue;
        };
        let resets = entry.and_then(|e| e.get("reset_time")).and_then(instant_ms);
        windows.push(window(
            key,
            *kind,
            label,
            ratio * 100.0,
            resets,
            Some(*mins),
        ));
    }
    for row in body
        .get("limits")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .take(64)
    {
        let used = non_negative(row.pointer("/detail/used"));
        let limit = non_negative(row.pointer("/detail/limit")).filter(|l| *l > 0.0);
        let duration = non_negative(row.pointer("/window/duration"));
        let unit = row
            .pointer("/window/timeUnit")
            .and_then(Value::as_str)
            .and_then(unit_minutes);
        let (Some(used), Some(limit), Some(duration), Some(unit)) = (used, limit, duration, unit)
        else {
            continue;
        };
        let mins = (duration as u32).saturating_mul(unit);
        if mins == 0 {
            continue;
        }
        let known = KIMI_WINDOWS.iter().find(|w| w.3 == mins);
        let id = known.map_or_else(|| format!("kimi-window-{mins}"), |w| w.0.to_owned());
        if windows.iter().any(|w| w.id == id) {
            continue;
        }
        let (label, kind) = known.map_or_else(
            || (format!("{mins}-minute"), WindowKind::Custom),
            |w| (w.1.to_owned(), w.2),
        );
        let resets = row.pointer("/detail/resetTime").and_then(instant_ms);
        windows.push(window(
            &id,
            kind,
            &label,
            used / limit * 100.0,
            resets,
            Some(mins),
        ));
    }
    if windows.is_empty() {
        return Err(ProviderError::new(
            ErrorKind::Unknown,
            "Kimi returned no usable plan limits",
        ));
    }
    let renewal = windows
        .iter()
        .find(|w| w.kind == WindowKind::Monthly)
        .and_then(|w| w.resets_at_ms)
        .map(|at_ms| PlanRenewal {
            at_ms,
            kind: "renews".into(),
            source: "reported".into(),
        });
    Ok(UsageSnapshot {
        windows,
        renewal,
        ..UsageSnapshot::new(now_ms)
    })
}

/// Kimi's endpoint and stored access token for this Kimi home (read only).
fn kimi_sign_in(home: &Path, now_ms: i64) -> Result<(String, String), ProviderError> {
    let config = read_toml(&home.join("config.toml"));
    let provider = config
        .as_ref()
        .and_then(|c| c.get("providers"))
        .and_then(|p| p.get("managed:kimi-code"));
    let get = |path: &[&str]| {
        let mut v = provider?;
        for k in path {
            v = v.get(*k)?;
        }
        v.as_str().map(|s| s.trim_end_matches('/').to_owned())
    };
    if get(&["oauth", "storage"]).is_some_and(|s| s != "file") {
        return Err(ProviderError::unsupported(
            "Kimi keeps its sign-in outside a file; plan limits are not readable",
        ));
    }
    let base = get(&["base_url"]).unwrap_or_else(|| KIMI_DEFAULT_BASE.into());
    let oauth = get(&["oauth", "oauth_host"]).unwrap_or_else(|| KIMI_DEFAULT_OAUTH.into());
    let slot = if base == KIMI_DEFAULT_BASE && oauth == KIMI_DEFAULT_OAUTH {
        "kimi-code".to_owned()
    } else {
        // Kimi names the slot after `{"oauthHost":…,"baseUrl":…}` in that key order.
        let key = format!(
            r#"{{"oauthHost":{},"baseUrl":{}}}"#,
            Value::String(oauth.clone()),
            Value::String(base.clone())
        );
        format!("kimi-code-env-{}", &sha256_hex(&key)[..16])
    };
    let Some(token) = read_json(&home.join("credentials").join(format!("{slot}.json"))) else {
        return Err(ProviderError::unsupported(
            "sign in to Kimi Code to see its plan limits",
        ));
    };
    let access = token
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| ProviderError::unsupported("sign in to Kimi Code to see its plan limits"))?;
    let expires_ms = token.get("expires_at").and_then(instant_ms);
    if expires_ms.is_none_or(|e| e - now_ms <= EXPIRY_MARGIN_MS) {
        return Err(ProviderError::token_lapsed("Kimi"));
    }
    Ok((base, access.to_owned()))
}

/// Kimi plan limits from its stored sign-in.
pub fn kimi_plan(
    home: &Path,
    now_ms: i64,
    get: HttpGet<'_>,
) -> Result<UsageSnapshot, ProviderError> {
    let (base, token) = kimi_sign_in(home, now_ms)?;
    let url = reqwest::Url::parse(&format!("{base}/usages"))
        .ok()
        .filter(|u| u.scheme() == "https" && u.username().is_empty() && u.password().is_none())
        .ok_or_else(|| ProviderError::unsupported("Kimi limits need an HTTPS endpoint"))?;
    let (status, body) = get(url.as_str(), &format!("Bearer {token}"))?;
    match status {
        200..=299 => parse_kimi_usages(&body, now_ms),
        // The token was valid by its expiry but refused: it was renewed or revoked meanwhile.
        401 | 403 => Err(ProviderError::token_lapsed("Kimi")),
        404 => Err(ProviderError::unsupported(
            "this Kimi endpoint does not report plan limits",
        )),
        s => Err(ProviderError::new(
            ErrorKind::Unavailable,
            format!("Kimi's limits service answered {s}"),
        )),
    }
}

// -------------------------------------------------------------------------------------------
// Z.ai / GLM Coding Plan.
// -------------------------------------------------------------------------------------------

/// Z.ai quota body → a full snapshot.
pub fn parse_zai_quota(body: &Value, now_ms: i64) -> Result<UsageSnapshot, ProviderError> {
    let ok_code = body.get("code").is_none_or(|c| {
        matches!(c.as_i64(), Some(0 | 200)) || matches!(c.as_str(), Some("0" | "200"))
    });
    if body.get("success").and_then(Value::as_bool) == Some(false) || !ok_code {
        return Err(ProviderError::new(
            ErrorKind::Unavailable,
            "Z.ai could not return Coding Plan limits",
        ));
    }
    let rows = body
        .pointer("/data/limits")
        .and_then(Value::as_array)
        .ok_or_else(|| ProviderError::new(ErrorKind::Unknown, "Z.ai returned no plan limits"))?;
    let mut windows: Vec<UsageWindow> = Vec::new();
    for row in rows.iter().take(64) {
        let ty = row.get("type").and_then(Value::as_str).unwrap_or_default();
        if !matches!(ty, "TOKENS_LIMIT" | "TIME_LIMIT" | "CREDIT_LIMIT") {
            continue;
        }
        let used = non_negative(row.get("currentValue"));
        let cap = non_negative(row.get("usage")).filter(|c| *c > 0.0);
        let pct = non_negative(row.get("percentage")).or_else(|| Some(used? / cap? * 100.0));
        let Some(pct) = pct else { continue };
        let count = non_negative(row.get("number")).map(|n| n as u32);
        let unit = match row.get("unit").and_then(Value::as_i64) {
            Some(3) => Some(60_u32),
            Some(4) => Some(1_440),
            Some(5) => Some(43_200),
            Some(6) => Some(10_080),
            _ => None,
        };
        let mins = unit.zip(count).map(|(u, c)| u.saturating_mul(c));
        let kind = match mins {
            Some(m) if m <= 300 => WindowKind::Session,
            Some(1_440) => WindowKind::Daily,
            Some(10_080) => WindowKind::Weekly,
            Some(43_200) => WindowKind::Monthly,
            _ => WindowKind::Other,
        };
        let base = format!("{}-{}", ty.to_ascii_lowercase(), mins.unwrap_or(0));
        let n = windows.iter().filter(|w| w.id.starts_with(&base)).count();
        let id = if n == 0 { base } else { format!("{base}-{n}") };
        let label = match (ty, mins) {
            ("TIME_LIMIT", _) => "Tool calls".to_owned(),
            (_, Some(m)) if m % 10_080 == 0 => format!("{}-week", m / 10_080),
            (_, Some(m)) if m % 1_440 == 0 => format!("{}-day", m / 1_440),
            (_, Some(m)) if m % 60 == 0 => format!("{}-hour", m / 60),
            _ => "Plan".to_owned(),
        };
        let resets = row.get("nextResetTime").and_then(instant_ms);
        windows.push(window(&id, kind, &label, pct, resets, mins));
    }
    if windows.is_empty() {
        return Err(ProviderError::new(
            ErrorKind::Unknown,
            "Z.ai returned no usable plan limits",
        ));
    }
    Ok(UsageSnapshot {
        windows,
        ..UsageSnapshot::new(now_ms)
    })
}

/// The quota URL for a GLM base URL (supported Z.ai / BigModel hosts only).
pub fn zai_quota_url(base: Option<&str>) -> Result<String, ProviderError> {
    let url = reqwest::Url::parse(base.unwrap_or(ZAI_DEFAULT_BASE))
        .ok()
        .filter(|u| {
            u.scheme() == "https"
                && u.username().is_empty()
                && u.password().is_none()
                && u.port().is_none()
                && u.host_str().is_some_and(|h| ZAI_HOSTS.contains(&h))
        })
        .ok_or_else(|| {
            ProviderError::unsupported("plan limits need a Z.ai or BigModel HTTPS endpoint")
        })?;
    Ok(format!(
        "{}/api/monitor/usage/quota/limit",
        url.origin().ascii_serialization()
    ))
}

/// Z.ai plan limits from the saved key: `Z_AI_API_KEY` in the account environment, else the
/// GLM agent's `<config>/glm-acp-agent/credentials.json`.
pub fn zai_plan(
    env_key: Option<&str>,
    config_home: Option<&Path>,
    base: Option<&str>,
    now_ms: i64,
    get: HttpGet<'_>,
) -> Result<UsageSnapshot, ProviderError> {
    let key = env_key
        .filter(|k| !k.trim().is_empty())
        .map(str::to_owned)
        .or_else(|| {
            let v = read_json(&config_home?.join("glm-acp-agent").join("credentials.json"))?;
            v.get("z_ai_api_key")
                .and_then(Value::as_str)
                .filter(|k| !k.trim().is_empty())
                .map(str::to_owned)
        })
        .ok_or_else(|| ProviderError::unsupported("save a Z.ai key to see Coding Plan limits"))?;
    let url = zai_quota_url(base)?;
    let (status, body) = get(&url, &key)?;
    let code = body.get("code").and_then(Value::as_i64);
    if matches!(status, 401 | 403) || matches!(code, Some(401 | 403)) {
        // A limits-check failure is not a sign-in failure: the account keeps routing and its
        // last-good readings stay, marked stale (never `AuthExpired`, which signs it out).
        return Err(ProviderError::new(
            ErrorKind::Unavailable,
            "Z.ai refused the saved key for the limits check",
        ));
    }
    if !(200..300).contains(&status) {
        return Err(ProviderError::new(
            ErrorKind::Unavailable,
            format!("Z.ai's limits service answered {status}"),
        ));
    }
    parse_zai_quota(&body, now_ms)
}

// -------------------------------------------------------------------------------------------
// Renewal dates.
// -------------------------------------------------------------------------------------------

fn base64url_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Codex: the ChatGPT plan's paid-through date in the stored sign-in token
/// (`<CODEX_HOME>/auth.json`, read only; only that one claim is read).
pub fn codex_renewal(codex_home: &Path, now_ms: i64) -> Option<PlanRenewal> {
    let auth = read_json(&codex_home.join("auth.json"))?;
    let token = auth.pointer("/tokens/id_token")?.as_str()?;
    let payload = token.split('.').nth(1)?;
    let claims: Value = serde_json::from_slice(&base64url_decode(payload)?).ok()?;
    let at_ms = claims
        .pointer("/https:~1~1api.openai.com~1auth/chatgpt_subscription_active_until")
        .and_then(instant_ms)
        .filter(|at| *at > now_ms)?;
    Some(PlanRenewal {
        at_ms,
        kind: "active_until".into(),
        source: "reported".into(),
    })
}

/// The first monthly anniversary of `start_ms` after `now_ms` (UTC, day clamped to month end).
pub fn next_monthly_cycle(start_ms: i64, now_ms: i64) -> Option<i64> {
    use time::{Date, Month, OffsetDateTime};
    let start = OffsetDateTime::from_unix_timestamp(start_ms.div_euclid(1000)).ok()?;
    let now = OffsetDateTime::from_unix_timestamp(now_ms.div_euclid(1000)).ok()?;
    let first = (now.year() - start.year()) * 12 + (now.month() as i32 - start.month() as i32);
    for months in first..first + 3 {
        let total = start.month() as i32 - 1 + months;
        let year = start.year() + total.div_euclid(12);
        let month = Month::try_from(u8::try_from(total.rem_euclid(12) + 1).ok()?).ok()?;
        let last = month.length(year);
        let date = Date::from_calendar_date(year, month, start.day().min(last)).ok()?;
        let at = date.with_time(start.time()).assume_utc();
        let ms = i64::try_from(at.unix_timestamp_nanos() / 1_000_000).ok()?;
        if ms > now_ms {
            return Some(ms);
        }
    }
    None
}

/// Claude: an estimated monthly cycle from the subscription start Claude Code keeps in its
/// account file (`.claude.json`; read only, only that one field is read).
pub fn claude_renewal(config_dir: &Path, now_ms: i64) -> Option<PlanRenewal> {
    let mut files = vec![
        config_dir.join(".claude.json"),
        config_dir.join(".claude").join(".claude.json"),
    ];
    // The default `~/.claude` folder keeps its account file next to it, in the home folder.
    if config_dir.file_name().is_some_and(|n| n == ".claude") {
        if let Some(home) = config_dir.parent() {
            files.push(home.join(".claude.json"));
        }
    }
    let created = files.iter().find_map(|p| {
        read_json(p)?
            .pointer("/oauthAccount/subscriptionCreatedAt")
            .and_then(instant_ms)
    })?;
    Some(PlanRenewal {
        at_ms: next_monthly_cycle(created, now_ms)?,
        kind: "renews".into(),
        source: "estimated".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;

    const NOW: i64 = 1_795_910_399_000; // 2026-11-28T23:59:59Z

    #[test]
    fn kimi_usages_map_windows_and_the_monthly_renewal() {
        let body = json!({
            "usages": {
                "limit_5h": {"used_ratio": 0.25, "reset_time": "2026-11-29T03:00:00Z"},
                "limit_month_total": {"used_ratio": "0.5", "reset_time": "2026-12-15T00:00:00Z"}
            },
            "limits": [
                {"detail": {"used": 30, "limit": 120, "resetTime": "2026-12-01T00:00:00Z"},
                 "window": {"duration": 7, "timeUnit": "TIME_UNIT_DAY"}},
                {"detail": {"used": 1, "limit": 0}, "window": {"duration": 1, "timeUnit": "TIME_UNIT_HOUR"}}
            ]
        });
        let s = parse_kimi_usages(&body, NOW).unwrap();
        let ids: Vec<&str> = s.windows.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, ["limit_5h", "limit_month_total", "limit_7d"]);
        assert_eq!(s.windows[0].used_percent, 25.0);
        assert_eq!(s.windows[2].used_percent, 25.0);
        let r = s.renewal.unwrap();
        assert_eq!(r.kind, "renews");
        assert_eq!(r.source, "reported");
        assert!(r.at_ms > NOW);
        assert!(parse_kimi_usages(&json!({}), NOW).is_err());
    }

    fn kimi_home(expires_at: i64) -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join("config.toml"),
            "[providers.\"managed:kimi-code\"]\nbase_url = \"https://api.kimi.ai/coding/v1\"\n[providers.\"managed:kimi-code\".oauth]\nstorage = \"file\"\noauth_host = \"https://auth.kimi.ai\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(home.path().join("credentials")).unwrap();
        // Same slot naming Kimi uses for a non-default host pair.
        std::fs::write(
            home.path()
                .join("credentials/kimi-code-env-0e4f99c69cc27850.json"),
            json!({"access_token": "tok-test", "expires_at": expires_at}).to_string(),
        )
        .unwrap();
        home
    }

    #[test]
    fn kimi_reads_the_stored_sign_in_and_reports_a_lapsed_token() {
        let seen = RefCell::new(Vec::new());
        let ok = |url: &str, auth: &str| {
            seen.borrow_mut().push((url.to_owned(), auth.to_owned()));
            Ok((200, json!({"usages": {"limit_7d": {"used_ratio": 0.1}}})))
        };
        let home = kimi_home(NOW / 1000 + 900);
        let s = kimi_plan(home.path(), NOW, &ok).unwrap();
        assert_eq!(s.windows[0].id, "limit_7d");
        assert_eq!(
            seen.borrow()[0],
            (
                "https://api.kimi.ai/coding/v1/usages".into(),
                "Bearer tok-test".into()
            )
        );

        let lapsed = kimi_home(NOW / 1000 - 1);
        let e = kimi_plan(lapsed.path(), NOW, &ok).unwrap_err();
        assert!(e.is_token_lapsed(), "{e}");
        assert!(
            !e.message.contains("tok-test"),
            "tokens never reach messages"
        );
        assert_eq!(seen.borrow().len(), 1, "no request with a lapsed token");

        let refused = |_: &str, _: &str| Ok((401, Value::Null));
        assert!(kimi_plan(home.path(), NOW, &refused)
            .unwrap_err()
            .is_token_lapsed());
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(
            kimi_plan(empty.path(), NOW, &ok).unwrap_err().kind,
            ErrorKind::Unsupported
        );
    }

    #[test]
    fn zai_quota_and_key_sources() {
        let body = json!({"code": 200, "success": true, "data": {"limits": [
            {"type": "TOKENS_LIMIT", "unit": 3, "number": 5, "percentage": 40, "nextResetTime": 1_795_920_000_000_i64},
            {"type": "TIME_LIMIT", "unit": 5, "number": 1, "currentValue": 10, "usage": 100},
            {"type": "OTHER", "percentage": 1}
        ]}});
        let s = parse_zai_quota(&body, NOW).unwrap();
        assert_eq!(s.windows.len(), 2);
        assert_eq!(s.windows[0].kind, WindowKind::Session);
        assert_eq!(s.windows[0].used_percent, 40.0);
        assert_eq!(s.windows[1].used_percent, 10.0);
        assert!(parse_zai_quota(&json!({"code": 500}), NOW).is_err());
        assert!(zai_quota_url(Some("https://evil.example/api")).is_err());
        assert_eq!(
            zai_quota_url(None).unwrap(),
            "https://api.z.ai/api/monitor/usage/quota/limit"
        );

        let cfg = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(cfg.path().join("glm-acp-agent")).unwrap();
        std::fs::write(
            cfg.path().join("glm-acp-agent/credentials.json"),
            json!({"z_ai_api_key": "zk-test"}).to_string(),
        )
        .unwrap();
        let auth = RefCell::new(String::new());
        let get = |_: &str, a: &str| {
            *auth.borrow_mut() = a.to_owned();
            Ok((200, body.clone()))
        };
        zai_plan(None, Some(cfg.path()), None, NOW, &get).unwrap();
        assert_eq!(*auth.borrow(), "zk-test");
        zai_plan(Some("env-key"), Some(cfg.path()), None, NOW, &get).unwrap();
        assert_eq!(*auth.borrow(), "env-key");
        assert_eq!(
            zai_plan(None, None, None, NOW, &get).unwrap_err().kind,
            ErrorKind::Unsupported
        );
        let refused = |_: &str, _: &str| Ok((401, json!({"code": 401})));
        assert_eq!(
            zai_plan(Some("k"), None, None, NOW, &refused)
                .unwrap_err()
                .kind,
            ErrorKind::Unavailable,
            "a refused limits check never signs the account out"
        );
    }

    #[test]
    fn renewal_dates_from_codex_and_claude_sign_ins() {
        let codex = tempfile::tempdir().unwrap();
        // header.payload.signature; only the payload claim is read.
        let payload = r#"{"https://api.openai.com/auth":{"chatgpt_subscription_active_until":"2026-12-20T00:00:00Z"}}"#;
        let enc = {
            const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
            let b = payload.as_bytes();
            let mut s = String::new();
            for chunk in b.chunks(3) {
                let n = chunk.iter().fold(0u32, |a, c| (a << 8) | u32::from(*c))
                    << (8 * (3 - chunk.len()));
                for i in 0..=chunk.len() {
                    s.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
                }
            }
            s
        };
        std::fs::write(
            codex.path().join("auth.json"),
            json!({"tokens": {"id_token": format!("e30.{enc}.sig")}}).to_string(),
        )
        .unwrap();
        let r = codex_renewal(codex.path(), NOW).unwrap();
        assert_eq!(r.kind, "active_until");
        assert_eq!(r.at_ms, instant_ms(&json!("2026-12-20T00:00:00Z")).unwrap());
        assert!(
            codex_renewal(codex.path(), r.at_ms + 1).is_none(),
            "past dates are dropped"
        );

        let claude = tempfile::tempdir().unwrap();
        std::fs::write(
            claude.path().join(".claude.json"),
            json!({"oauthAccount": {"subscriptionCreatedAt": "2025-01-31T10:00:00Z"}}).to_string(),
        )
        .unwrap();
        let r = claude_renewal(claude.path(), NOW).unwrap();
        assert_eq!(r.source, "estimated");
        assert_eq!(
            r.at_ms,
            instant_ms(&json!("2026-11-30T10:00:00Z")).unwrap(),
            "day clamped to month end"
        );
    }
}
