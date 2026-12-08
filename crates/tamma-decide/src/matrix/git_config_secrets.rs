//! Whether git's settings hold a credential, for `git config --list` (gridcalc v0.1.54 ask 57).
//!
//! `git config --list` prints every setting git sees: the system, global, local and worktree
//! files and every file they include. Most are harmless (`core.autocrlf`, `user.name`), but a
//! few can carry a secret: a credential helper's settings, an `http.extraHeader` with a bearer
//! token, a remote or `insteadOf` URL with a user and password in it, a `*.password` or
//! `*.token` key. The read is level 0 only when none of them is there.

/// Whether the output of `git config --list -z` (each entry `key\nvalue\0`, or `key\0` with no
/// value) holds a setting that may be a credential. Output that does not parse counts as one.
pub fn git_config_holds_secret(list_z: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(list_z) else {
        return true;
    };
    text.split('\0').filter(|e| !e.is_empty()).any(|entry| {
        let (key, value) = entry.split_once('\n').unwrap_or((entry, ""));
        !named_helper(key, value) && (key_holds_secret(key) || value_holds_secret(value))
    })
}

/// `credential.helper` (or `credential.<url>.helper`) naming a helper program by plain words:
/// `osxkeychain`, `manager`, `cache --timeout=3600`, `!/opt/homebrew/bin/gh auth
/// git-credential` (what `gh auth setup-git` writes). Apple's git sets one for everyone, and a
/// program's name is no secret. Anything else in it (`!f() { echo password=…; }; f`, a quoted
/// string, a `--file=` path) is not plain words.
fn named_helper(key: &str, value: &str) -> bool {
    let k = key.to_ascii_lowercase();
    let helper_key =
        k == "credential.helper" || (k.starts_with("credential.") && k.ends_with(".helper"));
    let plain = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/'))
    };
    // An empty value clears the helpers set before it.
    helper_key
        && !value_holds_secret(value)
        && (value.trim().is_empty()
            || value.trim().split(' ').enumerate().all(|(i, w)| {
                if i == 0 {
                    let w = w.strip_prefix('!').unwrap_or(w);
                    plain(w) && !w.starts_with('-')
                } else if let Some(o) = w.strip_prefix("--") {
                    let (name, val) = o.split_once('=').unwrap_or((o, "0"));
                    plain(name) && !val.is_empty() && val.bytes().all(|b| b.is_ascii_digit())
                } else {
                    plain(w) && !w.starts_with('-') && !w.contains('/')
                }
            }))
}

/// A key whose value is a credential, or which names a URL with one in it.
fn key_holds_secret(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    // A URL in the key itself: `url.https://user:token@host/.insteadof`.
    if value_holds_secret(key) {
        return true;
    }
    let last = k.rsplit('.').next().unwrap_or(&k);
    k.starts_with("credential.")
        || k.starts_with("credential ")
        || last == "extraheader"
        || [
            "password",
            "passwd",
            "pass",
            "token",
            "secret",
            "apikey",
            "api-key",
            "smtppass",
            "oauth",
            "auth",
            "authorization",
            "cookie",
            "cookiefile",
            "sslkey",
            "sslcert",
            "sslcertpasswordprotected",
        ]
        .contains(&last)
        || [
            "password",
            "token",
            "secret",
            "apikey",
            "credential",
            "bearer",
        ]
        .iter()
        .any(|w| last.contains(w))
}

/// A value with a URL that names a user or password (`https://tok@host`, `https://u:p@host`),
/// a bearer or basic authorization, or a well-known token prefix.
fn value_holds_secret(value: &str) -> bool {
    let v = value.trim();
    if v.is_empty() {
        return false;
    }
    let lower = v.to_ascii_lowercase();
    if lower.contains("authorization") || lower.contains("bearer ") || lower.contains("basic ") {
        return true;
    }
    // Any `scheme://userinfo@host`: `git@github.com:x` (scp form, no `://`) names a user
    // whose key sits in `~/.ssh`, not here.
    let mut rest = lower.as_str();
    while let Some(at) = rest.find("://") {
        let after = &rest[at + 3..];
        let authority = after.split(['/', '?', '#', ' ']).next().unwrap_or("");
        if authority.contains('@') {
            return true;
        }
        rest = after;
    }
    const PREFIXES: [&str; 9] = [
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "github_pat_",
        "glpat-",
        "xoxb-",
        "xoxp-",
        "akia",
    ];
    lower
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .any(|w| {
            PREFIXES
                .iter()
                .any(|p| w.starts_with(p) && w.len() > p.len() + 8)
        })
}

#[cfg(test)]
mod tests {
    use super::git_config_holds_secret;

    fn list(entries: &[(&str, &str)]) -> Vec<u8> {
        let mut out = Vec::new();
        for (k, v) in entries {
            out.extend_from_slice(k.as_bytes());
            out.push(b'\n');
            out.extend_from_slice(v.as_bytes());
            out.push(0);
        }
        out
    }

    #[test]
    fn ordinary_settings_hold_no_secret() {
        let out = list(&[
            ("user.name", "A Person"),
            ("user.email", "a@example.com"),
            ("core.autocrlf", "input"),
            ("init.defaultbranch", "main"),
            ("remote.origin.url", "https://github.com/acme/app.git"),
            ("remote.origin.url", "git@github.com:acme/app.git"),
            ("remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*"),
            ("filter.lfs.clean", "git-lfs clean -- %f"),
            ("credential.helper", "osxkeychain"),
            ("credential.helper", "cache --timeout=3600"),
            ("credential.https://github.com.helper", ""),
            (
                "credential.https://github.com.helper",
                "!/opt/homebrew/bin/gh auth git-credential",
            ),
            ("core.bare", ""),
        ]);
        assert!(!git_config_holds_secret(&out));
        assert!(!git_config_holds_secret(b""));
    }

    #[test]
    fn a_credential_anywhere_is_found() {
        for (k, v) in [
            ("credential.helper", "!f() { echo password=hunter2; }; f"),
            ("credential.helper", "store --file=/tmp/x"),
            ("credential.https://h.helper", "!echo password=hunter2"),
            ("credential.helper", "!sh -c 'echo x'"),
            ("credential.https://github.com.username", "me"),
            (
                "http.https://github.com/.extraheader",
                "AUTHORIZATION: basic eDp5",
            ),
            ("http.extraheader", "X-Token: 1"),
            (
                "remote.origin.url",
                "https://x-access-token:abc@github.com/acme/app.git",
            ),
            (
                "remote.origin.url",
                "https://ghp_abcdefghijklmnop@github.com/a.git",
            ),
            ("url.https://u:p@host/.insteadof", "https://host/"),
            ("sendemail.smtppass", "hunter2"),
            ("github.token", "x"),
            ("hub.oauthtoken", "x"),
            ("alias.t", "!echo ghp_abcdefghijklmnopqrstu"),
        ] {
            assert!(git_config_holds_secret(&list(&[(k, v)])), "{k}={v}");
        }
        assert!(git_config_holds_secret(&[0xff, 0xfe, 0]));
    }
}
