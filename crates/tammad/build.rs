#![cfg_attr(test, allow(clippy::disallowed_types))]
include!("../../build-support/windows_resources.rs");

fn main() {
    embed_windows_resources("tammad", "Tamma background service");
}
