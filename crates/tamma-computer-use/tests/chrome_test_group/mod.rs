//! Real-Chrome tests run one at a time in the nextest test group `headless-chrome`
//! (.config/nextest.toml). nextest runs every test in its own process, so an in-process lock
//! cannot keep two Chrome instances apart; the group can, but only for the tests its filter
//! selects. Every helper that starts Chrome calls [`assert_in_chrome_test_group`] first, so a
//! test the filter misses fails instead of running beside other Chrome tests.
//!
//! Shared by the Chrome tests of tamma-computer-use and tamma-workflows (by `#[path]`).

/// The nextest test group that runs real-Chrome tests one at a time.
pub const CHROME_TEST_GROUP: &str = "headless-chrome";

/// Why a test that starts Chrome must not run in `group`, the value of `NEXTEST_TEST_GROUP`.
/// `None` (no variable: plain `cargo test`) and the Chrome group are fine.
pub fn chrome_test_group_error(group: Option<&str>) -> Option<String> {
    match group {
        None => None,
        Some(g) if g == CHROME_TEST_GROUP => None,
        Some(g) => Some(format!(
            "this test starts Chrome, but nextest ran it in test group {g:?}, not \
             {CHROME_TEST_GROUP:?}: start its name with `headless_` or move it to a \
             tests/headless_*.rs binary (see .config/nextest.toml)"
        )),
    }
}

/// Panics when nextest runs the calling test outside [`CHROME_TEST_GROUP`].
pub fn assert_in_chrome_test_group() {
    let group = std::env::var("NEXTEST_TEST_GROUP").ok();
    if let Some(error) = chrome_test_group_error(group.as_deref()) {
        panic!("{error}");
    }
}
