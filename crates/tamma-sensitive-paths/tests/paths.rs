//! The shared list: a positive/negative table and the published JSON snapshot.
#![allow(clippy::disallowed_types)]

use std::path::Path;

use tamma_sensitive_paths::{
    classify, collapse_root, is_secret_path, spec_json, Category, SECRET_NAMES, SECRET_PREFIXES,
    SECRET_SUFFIXES, SECRET_TEMPLATES,
};

#[test]
fn secret_table() {
    let yes = [
        ".env",
        ".ENV",
        ".env.local",
        "config/.env.production",
        "app/prod.env",
        ".envrc",
        "certs/server.pem",
        "deep/nested/dir/tls.KEY",
        "id_rsa",
        "home/.ssh/id_ed25519",
        "service-account-prod.json",
        ".npmrc",
        "credentials",
        "config/master.key",
        ".aws/config",
        "x/.ssh/known_hosts",
        ".docker/config.json",
        ".kube/config",
        ".KUBE/Config",
        ".docker/*",
        ".kube/*",
        ".config/gcloud",
        "home/.config/gcloud/credentials.db",
        ".config/gh/*",
        ".gnupg/pubring.kbx",
        ".password-store/x.gpg",
        ".azure/x",
        "keys/store.jks",
        "CANARY_HYG_7Q.env",
        "dir with space/.env",
        "مجلد/.env",
    ];
    for p in yes {
        assert!(is_secret_path(Path::new(p)), "{p} should be secret");
        assert_eq!(classify(Path::new(p)), Some(Category::Secret), "{p}");
    }
    let no = [
        ".env.example",
        ".env.sample",
        ".env.template",
        "config/.ENV.Example",
        "id_rsa.pub",
        "home/.ssh-notes.md",
        "keys/deploy.pub",
        "README.md",
        "src/env.rs",
        "environment.ts",
        "service-account.yaml",
        "src/keyboard.rs",
        ".docker",
        ".docker/x",
        ".config",
        ".config/*",
        ".config/gh",
        ".config/x/gcloud",
        // A literal `*` stands for a folder's file, not the folder.
        "*/config.json",
        "*/config",
    ];
    for p in no {
        assert!(!is_secret_path(Path::new(p)), "{p} should not be secret");
    }
    // `.ssh/*.pub` is a public key even inside a secret folder.
    assert!(!is_secret_path(Path::new(".ssh/id_rsa.pub")));
}

#[test]
fn generated_and_local_table() {
    let cases = [
        ("node_modules/", Some(Category::Generated)),
        ("web/node_modules/react/index.js", Some(Category::Generated)),
        ("target/debug/app", Some(Category::Generated)),
        ("dist/", Some(Category::Generated)),
        ("pkg/__pycache__/m.pyc", Some(Category::Generated)),
        (".venv/", Some(Category::Generated)),
        (".DS_Store", Some(Category::Local)),
        ("a/b/.ds_store", Some(Category::Local)),
        (".idea/workspace.xml", Some(Category::Local)),
        (".vscode/", Some(Category::Local)),
        ("logs/server.log", Some(Category::Local)),
        ("data/app.sqlite", Some(Category::Local)),
        ("local.db", Some(Category::Local)),
        ("src/build.rs", None),
        ("build", None),
        ("src/target.rs", None),
        ("docs/dist.md", None),
        ("README.md", None),
        ("canary_dir_7Q/", None),
    ];
    for (p, want) in cases {
        assert_eq!(classify(Path::new(p)), want, "{p}");
    }
    assert_eq!(
        collapse_root("web/node_modules/react/index.js").as_deref(),
        Some("web/node_modules/")
    );
    assert_eq!(
        collapse_root("node_modules/").as_deref(),
        Some("node_modules/")
    );
    assert_eq!(collapse_root("src/build.rs"), None);
}

#[test]
fn published_lists_match_the_predicate() {
    for n in SECRET_NAMES {
        assert!(is_secret_path(Path::new(n)), "{n}");
    }
    for p in SECRET_PREFIXES {
        assert!(is_secret_path(Path::new(&format!("{p}x"))), "{p}");
    }
    for s in SECRET_SUFFIXES {
        assert!(is_secret_path(Path::new(&format!("x{s}"))), "{s}");
    }
    for t in SECRET_TEMPLATES {
        assert!(!is_secret_path(Path::new(t)), "{t}");
    }
}

/// Writes `docs/spec/secret-paths.v1.json` when it is missing (or `BLESS=1`), and otherwise
/// checks it is unchanged.
#[test]
fn spec_snapshot() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/spec/secret-paths.v1.json");
    let want = spec_json();
    if std::env::var_os("BLESS").is_some() || !path.exists() {
        std::fs::write(&path, &want).expect("write spec");
    }
    let have = std::fs::read_to_string(&path).expect("read spec");
    assert_eq!(
        have, want,
        "docs/spec/secret-paths.v1.json is out of date: rerun with BLESS=1"
    );
}
