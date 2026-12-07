//! The token rule: any name that is a secret name or folder, and the allow-list's four forms.

use std::path::Path;

use tamma_sensitive_paths::{
    is_secret_path, pattern_secret_token, secret_place, secret_token, Token,
};

/// A path's part, or a pattern's name with no escape before it.
fn part(name: &str) -> Token<'_> {
    Token {
        name,
        escaped: false,
        continues: false,
    }
}

/// A pattern's escaped dot-name (`\.key`); `continues` when it extends the name before it.
fn escaped(name: &str, continues: bool) -> Token<'_> {
    Token {
        name,
        escaped: true,
        continues,
    }
}

#[test]
fn a_secret_name_or_folder_anywhere_is_found() {
    for (tokens, want) in [
        (
            vec![part("a"), part("credentials"), part("b")],
            "credentials",
        ),
        (vec![part("x"), part(".SSH"), part("y")], ".ssh"),
        (
            vec![part("w"), part(".Kube"), part("config")],
            ".kube/config",
        ),
        (vec![part(".config"), part("gcloud")], ".config/gcloud/*"),
        (vec![part("server.PEM")], ".pem"),
        (vec![part("prod.env")], ".env"),
        (
            vec![part("x"), part("Service-Account-ci.JSON")],
            "service-account*.json",
        ),
        (vec![part(".env.local")], ".env."),
        (vec![part("secrets"), escaped(".yml", true)], "secrets.yml"),
        (vec![escaped(".a", false), escaped(".env", true)], ".env"),
    ] {
        assert_eq!(secret_token(&tokens).as_deref(), Some(want), "{tokens:?}");
    }
    for tokens in [
        vec![part("src"), part("main.rs")],
        vec![part("config")],
        vec![part(".kube")],
        vec![part("secrets"), part(".yml")],
        vec![],
    ] {
        assert_eq!(secret_token(&tokens), None, "{tokens:?}");
    }
}

/// What a decision records is the list entry the name matched, never the name as written.
#[test]
fn the_token_is_the_list_entry_not_the_name() {
    assert_eq!(
        secret_token(&[part("ID_RSA_acme-prod")]).as_deref(),
        Some("id_rsa")
    );
    assert_eq!(
        secret_token(&[part(".env.acme-staging")]).as_deref(),
        Some(".env.")
    );
}

#[test]
fn allow_list_public_key() {
    for tokens in [
        vec![part("id_rsa.pub")],
        vec![part("ID_ED25519.PUB")],
        vec![part("id_rsa"), escaped(".pub", true)],
        vec![escaped(".key", false), escaped(".pub", true)],
    ] {
        assert_eq!(secret_token(&tokens), None, "{tokens:?}");
    }
    // A folder is never excused, and a `.pub` that does not extend the name is another name.
    assert_eq!(
        secret_token(&[part(".ssh"), part("id_rsa.pub")]).as_deref(),
        Some(".ssh")
    );
    assert_eq!(
        secret_token(&[part("id_rsa"), escaped(".pub", false)]).as_deref(),
        Some("id_rsa")
    );
}

#[test]
fn allow_list_env_template() {
    for tokens in [
        vec![part(".env.example")],
        vec![part(".ENV.SAMPLE")],
        vec![escaped(".env", false), escaped(".template", true)],
    ] {
        assert_eq!(secret_token(&tokens), None, "{tokens:?}");
    }
    for (tokens, want) in [
        (vec![part(".env"), escaped(".local", true)], ".env"),
        (vec![part(".env.example"), escaped(".bak", true)], ".env."),
    ] {
        assert_eq!(secret_token(&tokens).as_deref(), Some(want), "{tokens:?}");
    }
}

#[test]
fn allow_list_key_backup() {
    for tokens in [
        vec![escaped(".key", false), escaped(".bak", true)],
        vec![part("server.key"), escaped(".bak", true)],
    ] {
        assert_eq!(secret_token(&tokens), None, "{tokens:?}");
    }
    // A whole secret name or a prefix is no suffix: its backup is still secret.
    for (tokens, want) in [
        (vec![escaped(".env", false), escaped(".bak", true)], ".env"),
        (vec![part("id_rsa"), escaped(".bak", true)], "id_rsa"),
        (
            vec![
                escaped(".key", false),
                escaped(".bak", true),
                escaped(".x", true),
            ],
            ".key",
        ),
    ] {
        assert_eq!(secret_token(&tokens).as_deref(), Some(want), "{tokens:?}");
    }
}

#[test]
fn allow_list_escaped_extension() {
    for tokens in [
        // `\w+\.prod\.key\b`
        vec![
            part(""),
            escaped(".prod", false),
            escaped(".key", true),
            part(""),
        ],
        // `\.key$`
        vec![escaped(".key", false)],
        vec![escaped(".PEM", false), part("")],
    ] {
        assert_eq!(secret_token(&tokens), None, "{tokens:?}");
    }
    for (tokens, want) in [
        // A path never escapes a name: a file named `.key`.
        (vec![part("x"), part(".key")], ".key"),
        // A name after it: `\.key\x`.
        (vec![escaped(".key", false), part("x")], ".key"),
        // A secret name itself: `\.env`.
        (vec![escaped(".env", false)], ".env"),
        // A name before the suffix: `\.server.key`.
        (vec![escaped(".server.key", false)], ".key"),
    ] {
        assert_eq!(secret_token(&tokens).as_deref(), Some(want), "{tokens:?}");
    }
}

/// A literal part keeps the folder rules alone; a part that holds a glob wildcard gets the
/// token rule.
#[test]
fn a_pattern_part_gets_the_token_rule_and_a_literal_part_does_not() {
    for path in [
        "src/credentials/index.ts",
        "src/secrets.yml.d/x",
        "src/id_rsa/x",
        "src/*.rs",
        "src/**/*.pub",
        "src/id_rsa*.pub",
        "src/[c]redentials/x",
    ] {
        assert!(!secret_place(Path::new(path)), "{path}");
        assert!(!is_secret_path(Path::new(path)), "{path}");
    }
    for path in [
        "src/credentials*/x",
        "src/**/credentials*/x",
        "src/.env*/x",
        "src/id_rsa?/x",
        "src/[x]secrets.yml/y",
        "src/.ssh/x",
        "src/.kube/config",
    ] {
        assert!(secret_place(Path::new(path)), "{path}");
        assert!(is_secret_path(Path::new(path)), "{path}");
    }
}

/// The pattern reading strips regex and glob syntax, reads an escape letter both ways, and
/// keeps the allow-list.
#[test]
fn a_pattern_is_read_with_its_syntax_stripped() {
    for (pattern, want) in [
        (r"\w+\.a\.env$", ".env"),
        (r"\w+\.a\.env.*", ".env"),
        (r"\bid_rsa\b", "id_rsa"),
        (r"(credentials|x)", "credentials"),
        (r"\bsecrets\.yml", "secrets.yml"),
        ("service-account*.json", "service-account*.json"),
        (r"secrets?.yml", "secrets.yml"),
        // A separator or a regex operator between a name and a dot-name ends the name.
        (r"id_rsa/*.pub", "id_rsa"),
        (r"id_rsa(.pub", "id_rsa"),
        // Only a dot-name extends a name: `x.pub` is another name.
        (r"id_rsa*x.pub", "id_rsa"),
    ] {
        assert_eq!(
            pattern_secret_token(pattern).as_deref(),
            Some(want),
            "{pattern}"
        );
    }
    for pattern in [
        r"\w+\.prod\.key\b",
        r"\.key$",
        r"\w+\.cache\id_rsa\.pub",
        r"\w+\.cache\id_rsa*.pub",
        r"id_rsa.*\.pub",
        r"\w+\.a\.key\.bak",
        r"\w+\.a\.env.example\b",
        r"\bTODO\b",
        r"\bcert\.prod\.pem\.",
        r"id_rsa?.pub",
        // An escape letter is dropped only after a backslash: `bid_rsa` is no `id_rsa`.
        "bid_rsa",
        // A lone escape letter is no name, so it does not take the `.env` after it.
        r"\b\.env\.example",
        // A service account needs both its prefix and its suffix.
        "service-account-ci.yaml",
    ] {
        assert_eq!(pattern_secret_token(pattern), None, "{pattern}");
    }
}

/// A path never escapes a name: a POSIX glob reads `\.` as a literal `.`, so `src/*\.key*`
/// matches `server.key` and is a secret place, not a regex's escaped extension.
#[test]
fn a_path_part_never_escapes_a_name() {
    for path in [
        r"src/*\.key*",
        r"src/*\.pem?",
        r"src/*\.key*/x",
        r"src/id_rsa\.pub*/x",
    ] {
        let want = !path.contains("pub");
        assert_eq!(secret_place(Path::new(path)), want, "{path}");
        assert_eq!(is_secret_path(Path::new(path)), want, "{path}");
    }
}

/// A folder's secret file is found with its dot-names joined (`config\.json`), and a secret
/// name is found in a run of any length (`service-account\.prod\.json`).
#[test]
fn a_secret_name_is_found_with_its_dot_names_joined() {
    for (pattern, want) in [
        (r"\w+\.a\.docker\config\.json", ".docker/config.json"),
        (r"\.docker\config\.json", ".docker/config.json"),
        (r"\.docker/config\.json", ".docker/config.json"),
        (r"\.config\gh\hosts\.yml", ".config/gh/hosts.yml"),
        (
            r"\w+\.a\service-account\.prod\.json",
            "service-account*.json",
        ),
        (r"service-account*.prod*.json*", "service-account*.json"),
        (r"\bsecrets\.yml\.bak", "secrets.yml"),
        // The file as written, before what extends it, is found too.
        (r"\.kube\config\.bak", ".kube/config"),
    ] {
        assert_eq!(
            pattern_secret_token(pattern).as_deref(),
            Some(want),
            "{pattern}"
        );
    }
    assert!(secret_place(Path::new("src/service-account*.prod*.json*")));
    // The first token opens a run, whatever its own `continues` says.
    assert_eq!(
        secret_token(&[escaped(".env", true)]).as_deref(),
        Some(".env")
    );
    // A run that only starts like a secret name is none.
    // A folder's file in another folder is none.
    for pattern in [
        r"\.docker\config\.jsonx",
        r"\w+\.a\service-account\.prod\.yaml",
        r"\w+\.x\config\.json",
        r"\.a\.kube\x\config",
    ] {
        assert_eq!(pattern_secret_token(pattern), None, "{pattern}");
    }
}
