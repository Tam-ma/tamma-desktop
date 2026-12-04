//! The confinement probe as its own binary (tests). See `tamma_sandbox::probe`.

fn main() {
    std::process::exit(tamma_sandbox::probe::main());
}
