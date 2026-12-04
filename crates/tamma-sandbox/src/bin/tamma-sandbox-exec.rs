//! The sandbox trampoline as its own binary. Tamma's own executable can do the same by
//! calling `tamma_sandbox::linux::trampoline::dispatch` first thing in `main`.

#[cfg(target_os = "linux")]
fn main() {
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let code = tamma_sandbox::linux::trampoline::dispatch(&args).unwrap_or(2);
    std::process::exit(code);
}

#[cfg(not(target_os = "linux"))]
fn main() {
    std::process::exit(2);
}
