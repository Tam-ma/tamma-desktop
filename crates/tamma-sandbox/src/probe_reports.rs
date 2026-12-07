use super::*;
use crate::Unavailable;

#[test]
fn every_check_failure_reaches_the_verifier_with_its_public_code() {
    use Check::*;
    let nonce = crate::sandbox::nonce().expect("random nonce");
    macro_rules! check_codes {
        ($($variant:ident => $code:literal),+ $(,)?) => {
            for check in [$($variant),+] {
                let code = match check { $($variant => $code),+ };
                let report = fail_line(&nonce, check);
                assert_eq!(report, format!("TAMMA-SANDBOX v1 fail {nonce} {code}\n"));
                let failure = parse_report(&report, &nonce).expect_err("failure report");
                assert_eq!(failure, Unavailable::CheckFailed(check));
                assert_eq!(failure.code(), code);
            }
        }
    }
    check_codes! {
        ReadDenied => "check.read_denied",
        WriteDenied => "check.write_denied",
        NetworkDenied => "check.network_denied",
        SelfConfine => "check.self_confine",
        WriteAllowed => "check.write_allowed",
    }
    assert_eq!(
        parse_report(&format!("TAMMA-SANDBOX v1 fail {nonce} unknown\n"), &nonce),
        Err(Unavailable::BadReport)
    );
}

#[test]
fn backend_arguments_reach_the_probe_and_leave_command_arguments_intact() {
    let root = std::env::current_dir().expect("absolute folder");
    let fixture = ProbeArgs {
        nonce: crate::sandbox::nonce().expect("random nonce"),
        canary: root.join("canary"),
        write_canary: root.join("write"),
        sentinel_port: 4242,
        loopback_open: false,
        backend_args: vec![],
        mode: Mode::Run(vec![
            root.join("tool").into(),
            "--".into(),
            "one arg".into(),
        ]),
    };
    let mut launch = crate::ProbeLaunch::new(root.join("probe"), build_args(&fixture));
    launch.push_backend_arg("first");
    launch.push_backend_arg("second");
    let parsed = parse_args(launch.args()).expect("valid launch");
    assert_eq!(parsed.backend_args, ["first", "second"]);
    assert_eq!(parsed.mode, fixture.mode);
}

#[test]
fn filesystem_and_execution_checks_report_ordinary_os_results() {
    let tmp = tempfile::tempdir().expect("probe fixture");
    let path = tmp.path().join("file");
    assert!(!can_read(&path));
    assert!(can_create(&path));
    assert!(!path.exists());
    std::fs::write(&path, b"keep").expect("canary");
    assert!(can_read(&path));
    assert!(!can_create(&path));
    assert_eq!(std::fs::read(&path).expect("existing canary"), b"keep");
    // An absent executable makes start return on both Unix and Windows.
    assert_eq!(
        start(tmp.path().join("missing").as_os_str(), &[]),
        EXIT_EXEC_FAILED
    );
}

#[test]
fn connection_check_recognizes_its_own_local_sentinel() {
    let sentinel =
        std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).expect("local sentinel");
    assert!(can_connect(sentinel.local_addr().expect("port").port()));
}
