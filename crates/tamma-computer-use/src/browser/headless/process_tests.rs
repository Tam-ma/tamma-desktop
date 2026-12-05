use super::*;

#[test]
fn replacing_and_dropping_guards_release_the_ports_they_own() {
    // Use the current Rust test executable as an inert, portable child.
    let exe = std::env::current_exe().unwrap();
    let args = ["--list".to_string()];
    let mut first = ChromeProcessGuard::spawn(&exe, &args).unwrap();
    let mut second = ChromeProcessGuard::spawn(&exe, &args).unwrap();
    first.set_cdp_port(61001);
    second.set_cdp_port(61001);
    first.set_cdp_port(61002);
    assert!(active_cdp_ports().contains(&61001));
    assert!(active_cdp_ports().contains(&61002));
    drop(second);
    assert!(!active_cdp_ports().contains(&61001));
    assert!(active_cdp_ports().contains(&61002));
    drop(first);
    assert!(!active_cdp_ports().contains(&61002));
}
