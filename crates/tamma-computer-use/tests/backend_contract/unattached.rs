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

#[derive(Debug)]
struct OfflineAdapter;

impl tamma_computer_use::device::DeviceBackend for OfflineAdapter {
    fn name(&self) -> String {
        "fixture".into()
    }
    fn host_id(&self) -> String {
        "local".into()
    }
    fn capabilities(&self) -> tamma_computer_use::device::DeviceCapabilities {
        tamma_computer_use::device::DeviceCapabilities {
            backend: "fixture".into(),
            host_id: "local".into(),
            available: false,
            reason: None,
            frames: false,
            snapshot: false,
            input: false,
            deep_link: false,
            screenshot: false,
            recording: false,
        }
    }
    fn list(
        &self,
    ) -> tamma_computer_use::Result<Vec<tamma_computer_use::device::DeviceDescriptor>> {
        Ok(vec![])
    }
    fn open(
        &self,
        _: &str,
    ) -> tamma_computer_use::Result<tamma_computer_use::device::backend::OpenedDevice> {
        Err(tamma_computer_use::CuError::unavailable("offline"))
    }
}

impl BrowserBackend for OfflineAdapter {
    fn kind(&self) -> BackendKind {
        BackendKind::ExtensionTab
    }
    fn capabilities(&self) -> tamma_computer_use::browser::BackendCapabilities {
        let mut caps = UnattachedBackend::new(self.kind()).capabilities();
        caps.reason = None;
        caps
    }
    fn open_tab(
        &self,
        _: tamma_computer_use::browser::backend::TabTarget<'_>,
    ) -> tamma_computer_use::Result<String> {
        Err(tamma_computer_use::CuError::unavailable("offline"))
    }
    fn close_tab(&self, _: &str) {}
    fn document(
        &self,
        _: &str,
    ) -> tamma_computer_use::Result<tamma_computer_use::browser::backend::DocumentInfo> {
        Err(tamma_computer_use::CuError::unavailable("offline"))
    }
}

#[test]
fn offline_adapter_without_a_reason_reports_the_broker_default() {
    use std::sync::Arc;
    use tamma_computer_use::{
        device::DeviceBackend, memory_sink, Backends, CallContext, NativeRuntime, RuntimeConfig,
    };
    let adapter = Arc::new(OfflineAdapter);
    assert!(
        DeviceBackend::deep_link(adapter.as_ref(), "d", "fixture://local")
            .unwrap_err()
            .message
            .contains("deep_link")
    );
    assert!(DeviceBackend::screenshot(adapter.as_ref(), "d")
        .unwrap_err()
        .message
        .contains("screenshot"));
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = RuntimeConfig::new(dir.path().into());
    cfg.backends = Backends {
        browser: vec![adapter.clone()],
        devices: vec![adapter],
        ..Backends::platform_default()
    };
    let rt = NativeRuntime::open(cfg, memory_sink().0).unwrap();
    assert_eq!(
        rt.devices
            .open("t", "fixture", "local", "d", None)
            .unwrap_err()
            .message,
        "backend unavailable"
    );
    for (method, args) in [
        (
            "browser.session.open",
            json!({"thread_id":"t","backend":"extension_tab"}),
        ),
        (
            "browser.external.grant",
            json!({"thread_id":"t","backend":"extension_tab","tab_id":"T1","origin":"https://example.invalid","approved_by_human":true}),
        ),
    ] {
        let err = rt
            .dispatch(method, &args, &CallContext::human(""))
            .unwrap_err();
        assert_eq!(err.message, "extension_tab is unavailable");
    }
}
