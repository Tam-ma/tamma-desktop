//! The app's tests and demo mode read the tutorial's levels from a generated file. This keeps
//! it equal to what the background service answers (`governance.tutorial.levels`), so switching
//! to the shipped matrix never needs the app's fixture touched by hand.
//!
//! Regenerate with `UPDATE_TUTORIAL_LEVELS=1 cargo test -p tamma-workflows --test tutorial_levels`.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

#[test]
fn the_apps_levels_fixture_matches_the_matrix() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../apps/desktop/src/test/fixtures/tutorial-levels.json");
    let want =
        serde_json::to_string_pretty(&tamma_workflows::tutorial::levels_json()).unwrap() + "\n";
    if std::env::var_os("UPDATE_TUTORIAL_LEVELS").is_some() {
        std::fs::write(&path, &want).unwrap();
        return;
    }
    let have = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        have == want,
        "{} is out of date. Run: UPDATE_TUTORIAL_LEVELS=1 cargo test -p tamma-workflows --test tutorial_levels",
        path.display()
    );
}
