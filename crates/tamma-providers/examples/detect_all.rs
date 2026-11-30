use tamma_providers::detect::detect_driver;
use tamma_providers::ids::DriverKind;
fn main() {
    let env: Vec<(String, String)> = std::env::vars().collect();
    for d in [DriverKind::ClaudeAgent, DriverKind::Codex, DriverKind::Gemini, DriverKind::Cursor, DriverKind::OpenCode, DriverKind::Antigravity] {
        let t = std::time::Instant::now();
        let r = detect_driver(&d, None, &env, None, 0);
        println!("{:?} installed={} path={:?} ver={:?} auth={:?} detail={} ({} ms)", d, r.installed, r.binary_path, r.version, r.auth_state, r.auth_detail, t.elapsed().as_millis());
    }
}
