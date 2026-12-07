#![allow(clippy::disallowed_types)]
use std::path::Path;
use tamma_sensitive_paths::{classify, collapse_root, gitignore_rules, Category, Match, ENTRIES};

#[test]
fn every_entry_classifies_and_proposes_a_rule_for_nested_findings() {
    for entry in ENTRIES {
        let (path, root) = match entry.matches {
            Match::Dir(dir) => (
                format!("site/{dir}/nested/file"),
                Some(format!("site/{dir}/")),
            ),
            Match::Name(name) => (format!("site/{name}"), None),
            Match::Suffix(suffix) => (format!("site/file{suffix}"), None),
        };
        assert_eq!(classify(Path::new(&path)), Some(entry.category), "{path}");
        assert_eq!(collapse_root(&path), root, "{path}");
        assert_eq!(gitignore_rules(&path), [entry.gitignore], "{path}");
    }
}

#[test]
fn category_codes_match_the_names_used_in_reports() {
    for category in Category::ALL {
        let expected = match category {
            Category::Generated => "generated",
            Category::Secret => "secret",
            Category::Local => "local",
        };
        assert_eq!(category.as_str(), expected);
    }
    for empty in ["", "/", "//"] {
        assert!(gitignore_rules(empty).is_empty());
    }
}

#[test]
fn ignore_proposals_keep_template_exceptions_and_escape_literal_paths() {
    for (path, rules) in [
        ("site/.env", vec![".env"]),
        (
            "site/.env.local",
            vec![".env.*", "!.env.example", "!.env.sample", "!.env.template"],
        ),
        (
            "etc/service-account-one.json",
            vec!["service-account*.json"],
        ),
        ("home/id_ed25519_work", vec!["id_ed25519*", "!*.pub"]),
        ("deep/.azure/cache", vec![".azure/"]),
        ("key.pem/", vec!["/key.pem/"]),
        ("folder/a?b* ", vec![r"/folder/a\?b\*\ "]),
        ("dir[1]/", vec![r"/dir\[1\]/"]),
    ] {
        assert_eq!(gitignore_rules(path), rules, "{path}");
    }
    assert_eq!(classify(Path::new("")), None);
    assert_eq!(
        classify(Path::new("home/.config/gcloud/cache")),
        Some(Category::Secret)
    );
}
