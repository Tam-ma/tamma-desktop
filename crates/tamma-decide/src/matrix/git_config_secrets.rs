//! Whether git's settings hold a credential, for `git config --list` (gridcalc v0.1.54 ask 57).
//!
//! `git config --list` prints every setting git sees: the system, global, local and worktree
//! files and every file they include. Most are harmless (`core.autocrlf`, `user.name`), but a
//! few can carry a secret: a credential helper's settings, an `http.extraHeader` with a bearer
//! token, a remote, proxy or `insteadOf` URL with a user and password in it, a `*.password` or
//! `*.token` key, a key or passphrase. The read is level 0 only when none of them is there.

/// Whether the output of `git config --list -z` (each entry `key\nvalue\0`, or `key\0` with no
/// value) holds a setting that may be a credential. Output that does not parse counts as one.
pub fn git_config_holds_secret(list_z: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(list_z) else {
        return true;
    };
    text.split('\0').filter(|e| !e.is_empty()).any(|entry| {
        let (key, value) = entry.split_once('\n').unwrap_or((entry, ""));
        entry_holds_secret(key, value)
    })
}

/// Whether one setting (its key as `git config --list` prints it, and its value, empty when it
/// has none) may be a credential. A key or value that is not UTF-8 counts as one.
pub fn git_config_entry_holds_secret(key: &[u8], value: &[u8]) -> bool {
    match (std::str::from_utf8(key), std::str::from_utf8(value)) {
        (Ok(key), Ok(value)) => entry_holds_secret(key, value),
        _ => true,
    }
}

fn entry_holds_secret(key: &str, value: &str) -> bool {
    // A credential spelled in the key (`credential.https://u:p@host.helper`,
    // `url.https://u:p@host/.insteadof`) or in the value is one whatever the key names.
    if value_holds_secret(key) || value_holds_secret(value) {
        return true;
    }
    key_holds_secret(key) && !known_helper(key, value)
}

/// `credential.helper` (or `credential.<url>.helper`) set to a helper from a fixed list of
/// well-known ones that keep secrets in the system's own store: what Apple's git, Git for
/// Windows, Git Credential Manager and `gh auth setup-git` write. Its name is no secret. Any
/// other value (inline shell, a helper with arguments, `store --file=…`) is not on the list.
fn known_helper(key: &str, value: &str) -> bool {
    let k = key.to_ascii_lowercase();
    let helper_key =
        k == "credential.helper" || (k.starts_with("credential.") && k.ends_with(".helper"));
    if !helper_key {
        return false;
    }
    let v = value.trim();
    const NAMES: [&str; 7] = [
        "",
        "osxkeychain",
        "manager",
        "manager-core",
        "wincred",
        "libsecret",
        "cache",
    ];
    if NAMES.contains(&v) {
        return true;
    }
    if let Some(t) = v.strip_prefix("cache --timeout=") {
        return !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
    }
    // `!/opt/homebrew/bin/gh auth git-credential`, `!gh auth git-credential`.
    let plain_path = |p: &str| {
        !p.is_empty()
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/'))
    };
    if let Some(gh) = v
        .strip_prefix('!')
        .and_then(|s| s.strip_suffix(" auth git-credential"))
    {
        return plain_path(gh) && (gh == "gh" || gh.ends_with("/gh"));
    }
    // Git Credential Manager and the system helpers by their full path, with no arguments.
    plain_path(v)
        && v.starts_with('/')
        && matches!(
            v.rsplit('/').next(),
            Some(
                "git-credential-manager"
                    | "git-credential-manager-core"
                    | "git-credential-osxkeychain"
                    | "git-credential-libsecret"
            )
        )
}

/// A key whose value is a credential, a key or a passphrase, or names a program that may ask
/// for one.
fn key_holds_secret(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    if k.starts_with("credential.") || k.starts_with("credential ") {
        return true;
    }
    if matches!(
        k.as_str(),
        "core.askpass" | "core.sshcommand" | "user.signingkey" | "gpg.program"
    ) {
        return true;
    }
    let last = k.rsplit('.').next().unwrap_or(&k);
    last == "extraheader"
        || [
            "pass",
            "token",
            "secret",
            "apikey",
            "api_key",
            "api-key",
            "accesskey",
            "access_key",
            "access-key",
            "privatekey",
            "private_key",
            "private-key",
            "auth",
            "credential",
            "bearer",
            "cookie",
            "sslkey",
            "sslcert",
        ]
        .iter()
        .any(|w| last.contains(w))
}

/// A value with a user and password in it (`https://tok@host`, `https://u:p@host`, a proxy
/// `alice:hunter2@proxy:8080`), an authorization header, a PEM block, or a well-known token.
fn value_holds_secret(value: &str) -> bool {
    let v = value.trim();
    if v.is_empty() {
        return false;
    }
    let lower = v.to_ascii_lowercase();
    if lower.contains("authorization") || lower.contains("-----begin") {
        return true;
    }
    for word in ["bearer", "basic", "token"] {
        let mut rest = lower.as_str();
        while let Some(at) = rest.find(word) {
            let after = &rest[at + word.len()..];
            if after.starts_with(|c: char| c.is_whitespace() || c == '=' || c == ':') {
                return true;
            }
            rest = after;
        }
    }
    // Any `scheme://userinfo@host`: `git@github.com:x` (scp form, no `://`) names a user
    // whose key sits in `~/.ssh`, not here.
    let mut rest = lower.as_str();
    while let Some(at) = rest.find("://") {
        let after = &rest[at + 3..];
        let authority = after
            .split(|c: char| matches!(c, '/' | '?' | '#') || c.is_whitespace())
            .next()
            .unwrap_or("");
        if authority.contains('@') {
            return true;
        }
        rest = after;
    }
    // A schemeless `user:password@host` (an `http.proxy`): a `:` before the `@`, no `/`.
    if lower.split_whitespace().any(|w| {
        w.split_once('@').is_some_and(|(user, host)| {
            !user.contains('/') && user.contains(':') && !host.is_empty()
        })
    }) {
        return true;
    }
    const PREFIXES: [&str; 20] = [
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "glpat-",
        "xoxa-",
        "xoxb-",
        "xoxp-",
        "akia",
        "asia",
        "sk-",
        "sk_live_",
        "sk_test_",
        "rk_live_",
        "aiza",
        "npm_",
        "pypi-",
        "hf_",
    ];
    lower
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .any(|w| {
            PREFIXES
                .iter()
                .any(|p| w.starts_with(p) && w.len() >= p.len() + 8)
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
            ("core.editor", "vim"),
            ("init.defaultbranch", "main"),
            ("remote.origin.url", "https://github.com/acme/app.git"),
            ("remote.origin.url", "git@github.com:acme/app.git"),
            ("remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*"),
            ("filter.lfs.clean", "git-lfs clean -- %f"),
            ("http.proxy", "http://proxy.corp:8080"),
            ("core.bare", ""),
            ("credential.helper", ""),
            ("credential.helper", "osxkeychain"),
            ("credential.helper", "manager-core"),
            ("credential.helper", "cache --timeout=3600"),
            (
                "credential.https://github.com.helper",
                "!/opt/homebrew/bin/gh auth git-credential",
            ),
            (
                "credential.https://gist.github.com.helper",
                "!gh auth git-credential",
            ),
            (
                "credential.helper",
                "/usr/local/share/gcm-core/git-credential-manager",
            ),
        ]);
        assert!(!git_config_holds_secret(&out));
        assert!(!git_config_holds_secret(b""));
    }

    #[test]
    fn a_credential_anywhere_is_found() {
        for (k, v) in [
            // A helper not on the list, or a known name with more after it.
            ("credential.helper", "store"),
            ("credential.helper", "store --file=/tmp/x"),
            ("credential.helper", "!f() { echo password=hunter2; }; f"),
            ("credential.helper", "!/bin/echo my_raw_secret_token"),
            ("credential.helper", "!sh -c 'echo x'"),
            ("credential.helper", "osxkeychain extra"),
            ("credential.https://h.helper", "!echo password=hunter2"),
            // A secret in the key, however well-known the helper.
            (
                "credential.https://user:SUPERSECRET@github.com.helper",
                "osxkeychain",
            ),
            ("credential.https://tok@github.com.helper", "osxkeychain"),
            ("credential.https://github.com.username", "me"),
            (
                "http.https://github.com/.extraheader",
                "AUTHORIZATION: basic eDp5",
            ),
            ("http.extraheader", "X-Token: 1"),
            ("http.extraheader", "Bearer\tabc"),
            ("alias.h", "!curl -H 'Basic\tabc'"),
            (
                "remote.origin.url",
                "https://x-access-token:abc@github.com/a.git",
            ),
            (
                "remote.origin.url",
                "https://ghp_abcdefghijklmnop@github.com/a.git",
            ),
            ("url.https://u:p@host/.insteadof", "https://host/"),
            ("http.proxy", "alice:hunter2@proxy.corp:8080"),
            ("https.proxy", "http://alice:hunter2@proxy.corp:8080"),
            ("sendemail.smtppass", "hunter2"),
            ("github.token", "x"),
            ("hub.oauthtoken", "x"),
            ("x.api_key", "x"),
            ("x.apikey", "x"),
            ("aws.access_key", "x"),
            ("aws.accesskey", "x"),
            ("x.private_key", "x"),
            ("x.privatekey", "x"),
            ("x.passphrase", "x"),
            ("http.sslkeypass", "x"),
            ("http.sslkey", "/k.pem"),
            ("core.askpass", "/usr/bin/ask"),
            ("core.sshcommand", "ssh -i ~/.ssh/k"),
            ("user.signingkey", "ABCDEF"),
            ("x.y", "AIzaSyabcdefghijkl"),
            ("x.y", "ghr_abcdefghijkl"),
            ("x.y", "npm_abcdefghijkl"),
            ("x.y", "pypi-abcdefghijkl"),
            ("x.y", "ASIAABCDEFGHIJKL"),
            ("x.y", "-----BEGIN OPENSSH PRIVATE KEY-----"),
        ] {
            assert!(git_config_holds_secret(&list(&[(k, v)])), "{k}={v}");
        }
        // Spelled at run time so a secret scanner does not take the fake keys for real ones.
        let stripe = format!("sk_{}_abcdefghijkl", "live");
        let helper = format!("!helper {}proj-1234567890", "sk-");
        let alias = format!("!echo {}_abcdefghijklmnopqrstu", "ghp");
        let openai = format!("{}proj-abcdefghijkl", "sk-");
        for (k, v) in [
            ("x.y", &stripe),
            ("credential.helper", &helper),
            ("alias.t", &alias),
            ("x.y", &openai),
        ] {
            assert!(git_config_holds_secret(&list(&[(k, v)])), "{k}={v}");
        }
        assert!(git_config_holds_secret(&[0xff, 0xfe, 0]));
    }

    /// One setting at a time answers as the whole listing does.
    #[test]
    fn one_entry_answers_as_the_listing() {
        use super::git_config_entry_holds_secret as one;
        assert!(!one(b"user.name", b"A Person"));
        assert!(!one(b"credential.helper", b"osxkeychain"));
        assert!(!one(b"core.bare", b""));
        assert!(one(b"credential.helper", b"store"));
        assert!(one(b"http.extraheader", b"X-Token: 1"));
        assert!(one(
            b"remote.origin.url",
            b"https://x-access-token:abc@github.com/a.git"
        ));
        assert!(one(b"x.y", &[0xff]));
        assert!(one(&[0xff], b"v"));
    }
}
