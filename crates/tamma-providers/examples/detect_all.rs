use tamma_providers::detect::detect_driver;
use tamma_providers::ids::DriverKind;
fn main() {
    let mut env: Vec<(String, String)> = std::env::vars().collect();
    if let Ok(dir) = std::env::var("SIMULATE_ISOLATION") {
        // Mimic launch_env.rs: HOME/USERPROFILE/APPDATA/LOCALAPPDATA point into a private profile.
        env.retain(|(k, _)| !["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "CLAUDE_CONFIG_DIR"].iter().any(|x| k.eq_ignore_ascii_case(x)));
        for (k, sub) in [("HOME", "home"), ("USERPROFILE", "home"), ("APPDATA", "config"), ("LOCALAPPDATA", "data"), ("CLAUDE_CONFIG_DIR", "claude")] {
            let p = std::path::Path::new(&dir).join(sub);
            std::fs::create_dir_all(&p).ok();
            env.push((k.into(), p.to_string_lossy().into_owned()));
        }
        println!("-- simulating isolated profile at {dir}");
    }
    for d in [DriverKind::ClaudeAgent, DriverKind::Codex, DriverKind::OpenCode, DriverKind::Antigravity] {
        let t = std::time::Instant::now();
        let r = detect_driver(&d, None, &env, None, 0);
        println!("{:?} installed={} path={:?} ver={:?} auth={:?} detail={} ({} ms)", d, r.installed, r.binary_path, r.version, r.auth_state, r.auth_detail, t.elapsed().as_millis());
    }
}
