#![cfg_attr(test, allow(clippy::disallowed_types))]
// Prevents an extra console window on Windows in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    tamma_desktop_lib::run();
}
