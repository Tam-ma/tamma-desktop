//! Real platform backends: local CoreSimulator (`xcrun simctl`), remote Mac over pinned SSH
//! and Android (`adb`). Frame capture (ScreenCaptureKit / scrcpy) and gesture injection for
//! iOS live in the Desktop media broker, so these backends report them as unavailable instead
//! of approximating them; lifecycle, deep links, screenshots and adb input are typed calls.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use sha2::{Digest, Sha256};

use super::backend::*;
use super::frames::{Frame, Orientation};
use crate::audit::lock;
use crate::error::{codes, CuError, ErrorKind, Result};
use crate::exec::{CommandRunner, Invocation, Output};

const IOS_CAPTURE_REASON: &str =
    "Simulator capture uses ScreenCaptureKit in the Desktop media broker (Screen Recording permission and a capturable Simulator window required)";
const ANDROID_CAPTURE_REASON: &str =
    "the scrcpy H.264/AV1 stream is negotiated by the Desktop media broker";

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn check(out: Output, what: &str) -> Result<Output> {
    if out.success() {
        Ok(out)
    } else {
        Err(CuError::new(
            ErrorKind::Unavailable,
            codes::COMMAND_FAILED,
            format!("{what} failed (exit {:?})", out.status),
        ))
    }
}

/// Parses `xcrun simctl list devices available -j`.
pub fn parse_simctl_list(
    json: &str,
    host_id: &str,
    backend: &str,
) -> Result<Vec<DeviceDescriptor>> {
    let v: serde_json::Value =
        serde_json::from_str(json).map_err(|_| CuError::invalid("unexpected simctl output"))?;
    let mut out = Vec::new();
    if let Some(runtimes) = v["devices"].as_object() {
        for devices in runtimes.values() {
            for d in devices.as_array().into_iter().flatten() {
                if d["isAvailable"].as_bool() == Some(false) {
                    continue;
                }
                let (Some(udid), Some(name)) = (d["udid"].as_str(), d["name"].as_str()) else {
                    continue;
                };
                out.push(DeviceDescriptor {
                    host_id: host_id.to_owned(),
                    device_id: udid.to_owned(),
                    name: name.to_owned(),
                    platform: Platform::Ios,
                    state: d["state"].as_str().unwrap_or("Unknown").to_owned(),
                    backend: backend.to_owned(),
                });
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name).then(a.device_id.cmp(&b.device_id)));
    Ok(out)
}

fn validate_udid(udid: &str) -> Result<()> {
    if udid.is_empty()
        || udid.len() > 64
        || !udid.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
    {
        return Err(CuError::invalid("simulator ids are UDIDs"));
    }
    Ok(())
}

/// Local CoreSimulator through `xcrun simctl`.
#[derive(Debug, Clone)]
pub struct SimctlBackend {
    runner: Arc<dyn CommandRunner>,
    host_id: String,
}

impl SimctlBackend {
    pub fn new(runner: Arc<dyn CommandRunner>) -> Self {
        SimctlBackend {
            runner,
            host_id: "local".to_owned(),
        }
    }

    fn availability(&self) -> Option<String> {
        if !cfg!(target_os = "macos") {
            return Some("CoreSimulator requires macOS".to_owned());
        }
        if !self.runner.available("xcrun") {
            return Some("xcrun was not found (install Xcode command line tools)".to_owned());
        }
        None
    }

    fn simctl(&self, args: &[&str]) -> Result<Output> {
        if let Some(reason) = self.availability() {
            return Err(CuError::unavailable(reason));
        }
        let mut argv = vec!["simctl"];
        argv.extend_from_slice(args);
        self.runner.run(&Invocation::new("xcrun", argv))
    }
}

impl DeviceBackend for SimctlBackend {
    fn name(&self) -> String {
        "ios_simctl".to_owned()
    }

    fn host_id(&self) -> String {
        self.host_id.clone()
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let reason = self.availability();
        DeviceCapabilities {
            backend: self.name(),
            host_id: self.host_id.clone(),
            available: reason.is_none(),
            reason: reason.or_else(|| Some(IOS_CAPTURE_REASON.to_owned())),
            frames: false,
            snapshot: false,
            input: false,
            deep_link: true,
            screenshot: true,
            recording: false,
        }
    }

    fn list(&self) -> Result<Vec<DeviceDescriptor>> {
        let out = check(
            self.simctl(&["list", "devices", "available", "-j"])?,
            "simctl list",
        )?;
        parse_simctl_list(&out.stdout_text(), &self.host_id, &self.name())
    }

    fn open(&self, device_id: &str) -> Result<OpenedDevice> {
        validate_udid(device_id)?;
        if !self.list()?.iter().any(|d| d.device_id == device_id) {
            return Err(CuError::not_found("no available simulator with that UDID"));
        }
        Ok(OpenedDevice {
            generation: 1,
            orientation: Orientation::Portrait,
            width: 0,
            height: 0,
            capture: CaptureState::Unavailable {
                reason: IOS_CAPTURE_REASON.to_owned(),
            },
        })
    }

    fn deep_link(&self, device_id: &str, url: &str) -> Result<()> {
        validate_udid(device_id)?;
        validate_deep_link(url)?;
        check(self.simctl(&["openurl", device_id, url])?, "simctl openurl")?;
        Ok(())
    }

    fn screenshot(&self, device_id: &str) -> Result<DeviceScreenshot> {
        validate_udid(device_id)?;
        let path = std::env::temp_dir().join(format!("tamma-sim-{}.png", uuid::Uuid::new_v4()));
        let path_str = path.to_string_lossy().into_owned();
        let res = self
            .simctl(&["io", device_id, "screenshot", "--type=png", &path_str])
            .and_then(|o| check(o, "simctl screenshot"));
        let bytes = std::fs::read(&path);
        let _ = std::fs::remove_file(&path);
        res?;
        let bytes = bytes?;
        Ok(DeviceScreenshot {
            bytes: bytes.len(),
            digest: digest(&bytes),
        })
    }
}

// ------------------------------------------------------------------------------- adb

/// Parses `adb devices -l`.
pub fn parse_adb_devices(text: &str, host_id: &str, backend: &str) -> Vec<(DeviceDescriptor, u64)> {
    let mut out = Vec::new();
    for line in text
        .lines()
        .skip_while(|l| !l.starts_with("List of devices"))
        .skip(1)
    {
        let mut parts = line.split_whitespace();
        let (Some(serial), Some(state)) = (parts.next(), parts.next()) else {
            continue;
        };
        let mut model = serial.to_owned();
        let mut transport = 1;
        for p in parts {
            if let Some(m) = p.strip_prefix("model:") {
                model = m.replace('_', " ");
            } else if let Some(t) = p.strip_prefix("transport_id:") {
                transport = t.parse().unwrap_or(1);
            }
        }
        out.push((
            DeviceDescriptor {
                host_id: host_id.to_owned(),
                device_id: serial.to_owned(),
                name: model,
                platform: Platform::Android,
                state: state.to_owned(),
                backend: backend.to_owned(),
            },
            transport,
        ));
    }
    out
}

fn validate_serial(serial: &str) -> Result<()> {
    if serial.is_empty()
        || serial.len() > 128
        || !serial
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b':' | b'-' | b'_'))
    {
        return Err(CuError::invalid("invalid adb serial"));
    }
    Ok(())
}

/// Escapes text for `adb shell input text` (runs in the device shell): a conservative
/// allow-list, spaces as `%s`.
pub fn adb_input_text(text: &str) -> Result<String> {
    if text.is_empty() || text.chars().count() > 512 {
        return Err(CuError::invalid("text must be 1-512 characters"));
    }
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            ' ' => out.push_str("%s"),
            c if c.is_ascii_alphanumeric()
                || matches!(c, '.' | ',' | '@' | '_' | '-' | '+' | ':' | '/') =>
            {
                out.push(c);
            }
            _ => {
                return Err(CuError::unsupported(
                    "adb text input supports letters, digits, spaces and . , @ _ - + : /",
                ))
            }
        }
    }
    Ok(out)
}

/// Android through `adb` (lifecycle, deep links, input, screenshots).
#[derive(Debug, Clone)]
pub struct AdbBackend {
    runner: Arc<dyn CommandRunner>,
    host_id: String,
}

impl AdbBackend {
    pub fn new(runner: Arc<dyn CommandRunner>) -> Self {
        AdbBackend {
            runner,
            host_id: "local".to_owned(),
        }
    }

    fn adb(&self, serial: Option<&str>, args: &[&str]) -> Result<Output> {
        if !self.runner.available("adb") {
            return Err(CuError::unavailable(
                "adb was not found (install Android platform-tools)",
            ));
        }
        let mut argv: Vec<&str> = Vec::new();
        if let Some(s) = serial {
            validate_serial(s)?;
            argv.extend(["-s", s]);
        }
        argv.extend_from_slice(args);
        self.runner.run(&Invocation::new("adb", argv))
    }

    fn screen_size(&self, serial: &str) -> (u32, u32) {
        self.adb(Some(serial), &["shell", "wm", "size"])
            .ok()
            .and_then(|o| {
                let text = o.stdout_text();
                let dims = text.rsplit(':').next()?.trim().to_owned();
                let (w, h) = dims.split_once('x')?;
                Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
            })
            .unwrap_or((0, 0))
    }
}

impl DeviceBackend for AdbBackend {
    fn name(&self) -> String {
        "android_adb".to_owned()
    }

    fn host_id(&self) -> String {
        self.host_id.clone()
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let available = self.runner.available("adb");
        DeviceCapabilities {
            backend: self.name(),
            host_id: self.host_id.clone(),
            available,
            reason: Some(if available {
                ANDROID_CAPTURE_REASON.to_owned()
            } else {
                "adb was not found (install Android platform-tools)".to_owned()
            }),
            frames: false,
            snapshot: false,
            input: available,
            deep_link: available,
            screenshot: available,
            recording: false,
        }
    }

    fn list(&self) -> Result<Vec<DeviceDescriptor>> {
        let out = check(self.adb(None, &["devices", "-l"])?, "adb devices")?;
        Ok(
            parse_adb_devices(&out.stdout_text(), &self.host_id, &self.name())
                .into_iter()
                .map(|(d, _)| d)
                .collect(),
        )
    }

    fn open(&self, device_id: &str) -> Result<OpenedDevice> {
        validate_serial(device_id)?;
        let out = check(self.adb(None, &["devices", "-l"])?, "adb devices")?;
        let (desc, transport) = parse_adb_devices(&out.stdout_text(), &self.host_id, &self.name())
            .into_iter()
            .find(|(d, _)| d.device_id == device_id)
            .ok_or_else(|| CuError::not_found("no adb device with that serial"))?;
        if desc.state != "device" {
            return Err(CuError::unavailable(format!(
                "the device is `{}`; authorize USB debugging on the handset",
                desc.state
            )));
        }
        let (width, height) = self.screen_size(device_id);
        Ok(OpenedDevice {
            // adb assigns a new transport id on reconnect: a replaced handset gets a new pin.
            generation: transport,
            orientation: Orientation::Portrait,
            width,
            height,
            capture: CaptureState::Unavailable {
                reason: ANDROID_CAPTURE_REASON.to_owned(),
            },
        })
    }

    fn tap(&self, device_id: &str, x: u32, y: u32) -> Result<()> {
        let (xs, ys) = (x.to_string(), y.to_string());
        check(
            self.adb(Some(device_id), &["shell", "input", "tap", &xs, &ys])?,
            "adb tap",
        )?;
        Ok(())
    }

    fn swipe(&self, device_id: &str, from: (u32, u32), to: (u32, u32), ms: u32) -> Result<()> {
        let args: Vec<String> = [from.0, from.1, to.0, to.1, ms]
            .iter()
            .map(u32::to_string)
            .collect();
        let mut argv = vec!["shell", "input", "swipe"];
        argv.extend(args.iter().map(String::as_str));
        check(self.adb(Some(device_id), &argv)?, "adb swipe")?;
        Ok(())
    }

    fn type_text(&self, device_id: &str, text: &str) -> Result<()> {
        let escaped = adb_input_text(text)?;
        check(
            self.adb(Some(device_id), &["shell", "input", "text", &escaped])?,
            "adb text",
        )?;
        Ok(())
    }

    fn deep_link(&self, device_id: &str, url: &str) -> Result<()> {
        validate_deep_link(url)?;
        // The device shell parses this command line: single-quote the URL (quotes are
        // rejected by `validate_deep_link`).
        let quoted = format!("'{url}'");
        check(
            self.adb(
                Some(device_id),
                &[
                    "shell",
                    "am",
                    "start",
                    "-a",
                    "android.intent.action.VIEW",
                    "-d",
                    &quoted,
                ],
            )?,
            "adb deep link",
        )?;
        Ok(())
    }

    fn screenshot(&self, device_id: &str) -> Result<DeviceScreenshot> {
        let out = check(
            self.adb(Some(device_id), &["exec-out", "screencap", "-p"])?,
            "adb screencap",
        )?;
        Ok(DeviceScreenshot {
            bytes: out.stdout.len(),
            digest: digest(&out.stdout),
        })
    }
}

// ------------------------------------------------------------------------- remote Mac

/// The authenticated SSH transport to a remote Mac's signed-in GUI session.
pub trait SshLink: Send + Sync + std::fmt::Debug {
    /// The host key fingerprint presented by the remote (`SHA256:...`).
    fn host_identity(&self) -> Result<String>;
    fn alive(&self) -> bool;
    fn latency_ms(&self) -> Option<u64>;
    /// Runs a typed remote helper command.
    fn exec(&self, argv: &[&str]) -> Result<Output>;
    /// Compressed frames from the remote capture helper.
    fn poll_frames(&self, _device_id: &str) -> Vec<Frame> {
        Vec::new()
    }
}

/// Single-quotes an argument for the remote login shell (quotes inside are refused).
pub fn remote_quote(arg: &str) -> Result<String> {
    if arg.contains('\'') || arg.contains('\n') {
        return Err(CuError::invalid(
            "remote arguments cannot contain quotes or newlines",
        ));
    }
    Ok(format!("'{arg}'"))
}

/// OpenSSH with strict host-key checking against a dedicated pinned `known_hosts` file.
#[derive(Debug, Clone)]
pub struct SystemSshLink {
    runner: Arc<dyn CommandRunner>,
    destination: String,
    known_hosts: std::path::PathBuf,
    pinned_fingerprint: String,
}

impl SystemSshLink {
    pub fn new(
        runner: Arc<dyn CommandRunner>,
        destination: &str,
        known_hosts: std::path::PathBuf,
        pinned_fingerprint: &str,
    ) -> Result<Self> {
        if destination.is_empty()
            || destination.starts_with('-')
            || !destination
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'@'))
        {
            return Err(CuError::invalid("invalid SSH destination"));
        }
        Ok(SystemSshLink {
            runner,
            destination: destination.to_owned(),
            known_hosts,
            pinned_fingerprint: pinned_fingerprint.to_owned(),
        })
    }

    fn ssh(&self, remote: &[String]) -> Result<Output> {
        let kh = format!("UserKnownHostsFile={}", self.known_hosts.display());
        let mut argv: Vec<String> = [
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            &kh,
            "-o",
            "ConnectTimeout=5",
            "--",
            &self.destination,
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        argv.extend_from_slice(remote);
        self.runner.run(&Invocation::new("ssh", argv))
    }
}

impl SshLink for SystemSshLink {
    fn host_identity(&self) -> Result<String> {
        // StrictHostKeyChecking against the pinned file means a successful round trip proves
        // the remote presented the pinned key.
        let out = self.ssh(&["true".to_owned()])?;
        if out.success() {
            Ok(self.pinned_fingerprint.clone())
        } else {
            Err(CuError::forbidden(
                codes::HOST_IDENTITY_MISMATCH,
                "the remote host key did not match the pinned identity (or the host is unreachable)",
            ))
        }
    }

    fn alive(&self) -> bool {
        self.ssh(&["true".to_owned()]).is_ok_and(|o| o.success())
    }

    fn latency_ms(&self) -> Option<u64> {
        let start = std::time::Instant::now();
        self.alive()
            .then(|| u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX))
    }

    fn exec(&self, argv: &[&str]) -> Result<Output> {
        let quoted = argv
            .iter()
            .map(|a| remote_quote(a))
            .collect::<Result<Vec<_>>>()?;
        self.ssh(&quoted)
    }
}

#[derive(Debug, Default)]
struct RemoteState {
    lost: HashMap<String, bool>,
}

/// iOS Simulators on a remote Mac. The host identity is pinned at construction; any mismatch
/// refuses control, and SSH loss ends control and invalidates refs.
#[derive(Debug, Clone)]
pub struct RemoteMacBackend {
    host_id: String,
    pinned_identity: String,
    link: Arc<dyn SshLink>,
    state: Arc<Mutex<RemoteState>>,
}

impl RemoteMacBackend {
    pub fn new(host_id: &str, pinned_identity: &str, link: Arc<dyn SshLink>) -> Self {
        RemoteMacBackend {
            host_id: host_id.to_owned(),
            pinned_identity: pinned_identity.to_owned(),
            link,
            state: Arc::new(Mutex::new(RemoteState::default())),
        }
    }

    fn verify(&self) -> Result<()> {
        let presented = self.link.host_identity()?;
        if presented != self.pinned_identity {
            return Err(CuError::forbidden(
                codes::HOST_IDENTITY_MISMATCH,
                "the remote Mac presented a host identity that does not match the pinned one",
            ));
        }
        if !self.link.alive() {
            return Err(CuError::new(
                ErrorKind::Unavailable,
                codes::LINK_LOST,
                "the SSH link to the remote Mac is down",
            ));
        }
        Ok(())
    }

    fn simctl(&self, args: &[&str]) -> Result<Output> {
        self.verify()?;
        let mut argv = vec!["xcrun", "simctl"];
        argv.extend_from_slice(args);
        check(self.link.exec(&argv)?, "remote simctl")
    }
}

impl DeviceBackend for RemoteMacBackend {
    fn name(&self) -> String {
        "ios_remote_ssh".to_owned()
    }

    fn host_id(&self) -> String {
        self.host_id.clone()
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let verified = self.verify();
        DeviceCapabilities {
            backend: self.name(),
            host_id: self.host_id.clone(),
            available: verified.is_ok(),
            reason: verified.err().map(|e| e.message),
            frames: true,
            snapshot: false,
            input: false,
            deep_link: true,
            screenshot: false,
            recording: false,
        }
    }

    fn list(&self) -> Result<Vec<DeviceDescriptor>> {
        let out = self.simctl(&["list", "devices", "available", "-j"])?;
        parse_simctl_list(&out.stdout_text(), &self.host_id, &self.name())
    }

    fn open(&self, device_id: &str) -> Result<OpenedDevice> {
        validate_udid(device_id)?;
        if !self.list()?.iter().any(|d| d.device_id == device_id) {
            return Err(CuError::not_found(
                "no available simulator with that UDID on the remote Mac",
            ));
        }
        lock(&self.state).lost.insert(device_id.to_owned(), false);
        Ok(OpenedDevice {
            generation: 1,
            orientation: Orientation::Portrait,
            width: 0,
            height: 0,
            capture: CaptureState::Streaming,
        })
    }

    fn poll(&self, device_id: &str) -> (Vec<Frame>, Vec<DeviceSignal>) {
        if !self.link.alive() {
            let mut st = lock(&self.state);
            let already = st.lost.insert(device_id.to_owned(), true).unwrap_or(false);
            if already {
                return (Vec::new(), Vec::new());
            }
            return (
                Vec::new(),
                vec![DeviceSignal::LinkLost {
                    reason: "ssh link dropped".to_owned(),
                }],
            );
        }
        (self.link.poll_frames(device_id), Vec::new())
    }

    fn link_latency_ms(&self) -> Option<u64> {
        self.link.latency_ms()
    }

    fn deep_link(&self, device_id: &str, url: &str) -> Result<()> {
        validate_udid(device_id)?;
        validate_deep_link(url)?;
        self.simctl(&["openurl", device_id, url])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::exec::ScriptedRunner;

    #[test]
    fn parses_simctl_and_adb() {
        let json = r#"{"devices":{"com.apple.CoreSimulator.SimRuntime.iOS-18-0":[
            {"udid":"0A1B-2C","name":"iPhone 16","state":"Booted","isAvailable":true},
            {"udid":"FF00","name":"Old","state":"Shutdown","isAvailable":false}]}}"#;
        let list = parse_simctl_list(json, "local", "ios_simctl").unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "iPhone 16");
        let adb = "List of devices attached\nemulator-5554 device product:sdk model:Pixel_8 device:emu transport_id:7\nR58M unauthorized usb:1 transport_id:3\n";
        let parsed = parse_adb_devices(adb, "local", "android_adb");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].0.name, "Pixel 8");
        assert_eq!(parsed[0].1, 7);
        assert_eq!(parsed[1].0.state, "unauthorized");
    }

    #[test]
    fn adb_input_is_escaped_and_typed() {
        assert_eq!(adb_input_text("hello world").unwrap(), "hello%sworld");
        assert!(adb_input_text("a;rm -rf").is_err());
        let r = ScriptedRunner::new(&["adb"]);
        r.on(
            &["adb", "devices"],
            0,
            "List of devices attached\nemulator-5554 device model:Pixel_8 transport_id:2\n",
        );
        r.on(
            &["adb", "-s", "emulator-5554", "shell", "wm"],
            0,
            "Physical size: 1080x2400\n",
        );
        let b = AdbBackend::new(Arc::new(r.clone()));
        let opened = b.open("emulator-5554").unwrap();
        assert_eq!(
            (opened.width, opened.height, opened.generation),
            (1080, 2400, 2)
        );
        b.deep_link("emulator-5554", "myapp://item?id=1&x=2")
            .unwrap();
        let last = r.calls().pop().unwrap();
        assert_eq!(last.args.last().unwrap(), "'myapp://item?id=1&x=2'");
        assert!(b.deep_link("emulator-5554", "javascript:alert(1)").is_err());
    }

    #[test]
    fn simctl_reports_platform_honestly() {
        let b = SimctlBackend::new(Arc::new(ScriptedRunner::new(&[])));
        let caps = b.capabilities();
        assert!(!caps.available);
        assert!(!caps.frames && !caps.input);
        assert_eq!(b.list().unwrap_err().code, codes::PLATFORM_UNAVAILABLE);
    }
}
