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
