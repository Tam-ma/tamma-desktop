use super::*;

#[test]
fn unavailable_backends_report_the_operation_the_client_requested() {
    use PreviewOp::*;
    for kind in BackendKind::ALL {
        let b = UnattachedBackend::new(kind);
        b.close_tab("absent");
        assert_eq!(
            b.document("absent").unwrap_err().kind,
            ErrorKind::Unavailable
        );
        for op in PreviewOp::ALL {
            let err = match op {
                Navigate => b.navigate("tab", "about:blank").unwrap_err(),
                Click => b.click("tab", "button").unwrap_err(),
                Type => b.type_text("tab", "field", "a").unwrap_err(),
                Select => b.select("tab", "list", "a").unwrap_err(),
                Snapshot => b.snapshot("tab").unwrap_err(),
                Screenshot => b.screenshot("tab").unwrap_err(),
                Console => b.console("tab").unwrap_err(),
                Network => b.network("tab").unwrap_err(),
                Viewport => b
                    .set_viewport(
                        "tab",
                        &tamma_computer_use::browser::Viewport::preset("mobile").unwrap(),
                    )
                    .unwrap_err(),
                Appearance => b
                    .set_appearance("tab", tamma_computer_use::browser::Appearance::System)
                    .unwrap_err(),
                Recording => b.set_recording("tab", true).unwrap_err(),
            };
            assert_eq!(err.kind, ErrorKind::Unsupported);
            assert!(err.message.contains(kind.as_str()));
            assert!(err.message.contains(op.as_str()));
        }
        assert_eq!(
            b.evaluate_json("tab", "1").unwrap_err(),
            b.snapshot("tab").unwrap_err()
        );
        assert_eq!(
            b.capture_screenshot_png("tab").unwrap_err(),
            b.screenshot("tab").unwrap_err()
        );
        assert_eq!(
            b.cookie_count("tab").unwrap_err().kind,
            ErrorKind::Unsupported
        );
    }
}

#[test]
fn unattached_desktop_refuses_each_native_effect_and_has_no_inputs_to_release() {
    use tamma_computer_use::computer::{
        backend::{AxAction, InputEvent},
        AdapterKind, DesktopBackend, UnattachedDesktop,
    };
    let desktop = UnattachedDesktop;
    let reason = desktop.availability().unwrap_err();
    assert_eq!(desktop.adapter(), AdapterKind::Unattached);
    assert!(!desktop.isolated());
    assert!(!desktop.safety_hooks().complete());
    for err in [
        desktop.windows().unwrap_err(),
        desktop.focused_window().unwrap_err(),
        desktop.ax_tree(1).unwrap_err(),
        desktop.capture(1).unwrap_err(),
        desktop.hit_test(1, 1, 1).unwrap_err(),
        desktop.perform(1, "button", &AxAction::Press).unwrap_err(),
        desktop
            .inject(1, &InputEvent::Scroll { dx: 0, dy: 1 })
            .unwrap_err(),
    ] {
        assert_eq!(err.kind, ErrorKind::Unavailable);
        assert_eq!(err.message, reason);
    }
    assert!(desktop.release_all().unwrap().is_empty());
    assert!(desktop.poll_human().is_empty());
}

#[test]
fn simulator_capabilities_match_default_device_operations() {
    use std::sync::Arc;
    use tamma_computer_use::{
        device::{DeviceBackend, SimctlBackend},
        exec::ScriptedRunner,
    };
    let sim = SimctlBackend::new(Arc::new(ScriptedRunner::new(&[])));
    let caps = sim.capabilities();
    assert!(!caps.snapshot && !caps.input && !caps.recording);
    for (name, err) in [
        ("snapshot", sim.snapshot("sim").unwrap_err()),
        ("tap", sim.tap("sim", 1, 1).unwrap_err()),
        ("swipe", sim.swipe("sim", (1, 1), (2, 2), 1).unwrap_err()),
        ("type", sim.type_text("sim", "word").unwrap_err()),
        ("recording", sim.set_recording("sim", true).unwrap_err()),
    ] {
        assert_eq!(err.kind, ErrorKind::Unsupported);
        assert!(err.message.contains(name));
        assert!(err.message.contains(&caps.backend));
    }
    sim.close("sim");
    let (frames, signals) = sim.poll("sim");
    assert!(frames.is_empty() && signals.is_empty());
    assert_eq!(sim.link_latency_ms(), None);
}
