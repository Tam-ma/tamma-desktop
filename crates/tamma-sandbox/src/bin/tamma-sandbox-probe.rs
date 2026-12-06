//! The confinement probe as its own binary (tests). See `tamma_sandbox::probe`.
#![cfg_attr(test, allow(clippy::disallowed_types))]
#![deny(unsafe_code)]

fn main() {
    std::process::exit(tamma_sandbox::probe::main());
}
