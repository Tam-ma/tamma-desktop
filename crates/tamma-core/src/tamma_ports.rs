//! The loopback ports Tamma itself is listening on right now: its LAN gateway (its configured
//! port, whether or not it is on), a sign-in's callback, a screen check's preview server. Each
//! listener registers its port for as long as it listens ([`register_tamma_port`]).
//!
//! A turn whose commands share this computer's loopback publishes the set to a file
//! ([`publish_to`]) that is rewritten on every change, and each command reads it when it starts
//! ([`read_published`]), so a listener Tamma opens mid-turn is denied to the turn's next command.
//! The decision matrix locks requests to these ports at 101.
//!
//! Here rather than in `tamma-decide` so every crate with a listener can register it.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};

#[derive(Default)]
struct State {
    /// Registered port → number of live registrations.
    ports: BTreeMap<u16, usize>,
    /// Published file → number of live publications.
    files: BTreeMap<PathBuf, usize>,
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

impl State {
    /// Rewrites every published file. A file that can't be rewritten is removed, so a command
    /// reading it is refused rather than given a stale list.
    fn publish(&self) {
        for path in self.files.keys() {
            if write_ports(path, &self.ports).is_err() {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

/// Writes `ports` to `path` whole: a reader sees the old list or the new one, never part.
fn write_ports(path: &Path, ports: &BTreeMap<u16, usize>) -> io::Result<()> {
    let list: Vec<String> = ports.keys().map(u16::to_string).collect();
    let mut name = path.as_os_str().to_owned();
    name.push(".next");
    let next = PathBuf::from(name);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    io::Write::write_all(
        &mut options.open(&next)?,
        format!("[{}]", list.join(",")).as_bytes(),
    )?;
    std::fs::rename(&next, path)
}

/// Holds one registration until dropped (when its listener stops).
#[derive(Debug)]
pub struct TammaPortGuard {
    port: u16,
}

impl TammaPortGuard {
    /// The registered port (0: nothing registered).
    pub fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for TammaPortGuard {
    fn drop(&mut self) {
        let mut state = state();
        let Some(count) = state.ports.get_mut(&self.port) else {
            return;
        };
        *count -= 1;
        if *count == 0 {
            state.ports.remove(&self.port);
            state.publish();
        }
    }
}

/// Registers a port Tamma listens on until the returned guard is dropped. Port 0 (not bound)
/// registers nothing.
pub fn register_tamma_port(port: u16) -> TammaPortGuard {
    if port != 0 {
        let mut state = state();
        let count = state.ports.entry(port).or_insert(0);
        *count += 1;
        if *count == 1 {
            state.publish();
        }
    }
    TammaPortGuard { port }
}

/// The ports registered now, ascending.
pub fn registered_tamma_ports() -> Vec<u16> {
    state().ports.keys().copied().collect()
}

/// Keeps `path` holding the registered ports until dropped; then the file is removed.
#[derive(Debug)]
pub struct PublishedPorts {
    path: PathBuf,
}

impl Drop for PublishedPorts {
    fn drop(&mut self) {
        let mut state = state();
        let Some(count) = state.files.get_mut(&self.path) else {
            return;
        };
        *count -= 1;
        if *count == 0 {
            state.files.remove(&self.path);
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Writes the registered ports to `path` now and on every change, until the guard drops.
/// `path`'s folder must be one the commands reading it can't write.
pub fn publish_to(path: &Path) -> io::Result<PublishedPorts> {
    let mut state = state();
    write_ports(path, &state.ports)?;
    *state.files.entry(path.to_path_buf()).or_insert(0) += 1;
    Ok(PublishedPorts {
        path: path.to_path_buf(),
    })
}

/// The ports a [`publish_to`] file holds. A missing or malformed file is an error.
pub fn read_published(path: &Path) -> io::Result<Vec<u16>> {
    let text = std::fs::read_to_string(path)?;
    let inner = text
        .trim()
        .strip_prefix('[')
        .and_then(|t| t.strip_suffix(']'))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "not a port list"))?;
    inner
        .split(',')
        .filter(|p| !p.is_empty())
        .map(|p| {
            p.parse::<u16>()
                .ok()
                .filter(|&p| p != 0)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "not a port"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    /// One test, since the registry is shared by the whole process.
    #[test]
    fn a_published_file_follows_every_registration_until_it_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("ports");
        let other = dir.path().join("other");
        assert_eq!(register_tamma_port(0).port(), 0);
        assert!(registered_tamma_ports().is_empty());

        let first = register_tamma_port(40001);
        let published = publish_to(&file).unwrap();
        let again = publish_to(&file).unwrap();
        let second_file = publish_to(&other).unwrap();
        assert_eq!(read_published(&file).unwrap(), [40001]);

        let late = register_tamma_port(40002);
        let twice = register_tamma_port(40002);
        assert_eq!(read_published(&file).unwrap(), [40001, 40002]);
        assert_eq!(read_published(&other).unwrap(), [40001, 40002]);
        drop(twice);
        assert_eq!(read_published(&file).unwrap(), [40001, 40002]);
        drop(late);
        assert_eq!(read_published(&file).unwrap(), [40001]);
        assert_eq!(registered_tamma_ports(), [40001]);

        drop(second_file);
        assert!(!other.exists());
        drop(published);
        assert_eq!(read_published(&file).unwrap(), [40001]);
        drop(again);
        assert!(!file.exists());
        drop(first);
        assert!(registered_tamma_ports().is_empty());

        // A file that can no longer be written is removed, not left stale.
        let gone = dir.path().join("gone");
        std::fs::create_dir(&gone).unwrap();
        let in_gone = gone.join("ports");
        let held = publish_to(&in_gone).unwrap();
        std::fs::remove_dir_all(&gone).unwrap();
        let blocked = register_tamma_port(40003);
        assert!(read_published(&in_gone).is_err());
        drop((blocked, held));
        assert!(publish_to(&in_gone).is_err());
    }

    #[test]
    fn only_a_list_of_ports_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("p");
        for (text, want) in [
            ("[]", Some(vec![])),
            ("[5,6]", Some(vec![5, 6])),
            (" [7] ", Some(vec![7])),
        ] {
            std::fs::write(&file, text).unwrap();
            assert_eq!(read_published(&file).ok(), want, "{text}");
        }
        for bad in ["", "5", "[0]", "[70000]", "[a]", "[5,]x", "[,5"] {
            std::fs::write(&file, bad).unwrap();
            assert!(read_published(&file).is_err(), "{bad}");
        }
        assert!(read_published(&dir.path().join("missing")).is_err());
    }
}
