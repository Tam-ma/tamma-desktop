//! A preview command reports its own ephemeral port and stays registered until the caller drops it.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]

use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
};
use tamma_core::agent_pids::AgentPidRegistry;
use tamma_workflows::visual_verify::{start_preview_command, PreviewSandbox};

#[test]
fn discovered_https_preview_keeps_its_route_and_releases_its_registered_process() {
    // The preview command runs this same test in an isolated working directory. It only
    // needs to accept TCP for the production readiness probe. A second connection below
    // verifies that the returned endpoint belongs to this process.
    const CHILD: &str = "invoice-preview-child";
    if Path::new(CHILD).is_file() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        println!("https://{}/invoices", listener.local_addr().unwrap());
        std::io::stdout().flush().unwrap();
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let _ = stream.write_all(b"invoice preview");
        }
        return;
    }

    let cwd = tempfile::tempdir().unwrap();
    std::fs::write(cwd.path().join(CHILD), b"fixture").unwrap();
    let command = [
        std::env::current_exe()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        "--exact".into(),
        "discovered_https_preview_keeps_its_route_and_releases_its_registered_process".into(),
        "--nocapture".into(),
    ];
    let pids = AgentPidRegistry::new();
    let (url, guard) = start_preview_command(
        cwd.path(),
        &command,
        None,
        &pids,
        PreviewSandbox::Unconfined,
    )
    .unwrap();
    let address = url
        .strip_prefix("https://")
        .unwrap()
        .strip_suffix("/invoices")
        .unwrap();
    let mut body = String::new();
    TcpStream::connect(address)
        .unwrap()
        .read_to_string(&mut body)
        .unwrap();
    assert_eq!(body, "invoice preview");
    assert_eq!(pids.snapshot().len(), 1);
    drop(guard);
    assert!(pids.snapshot().is_empty());
}
