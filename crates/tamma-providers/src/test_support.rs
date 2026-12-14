//! Ports tests check live, shared by every test process on the computer.
//!
//! Deciding a request to a loopback port binds that port for a moment to see that nothing
//! listens there (`local_service::port_unbound_now`). Two test processes checking the same
//! port at once (a merge queue next to a local run) see each other's bind and read the port as
//! taken. Every test that checks a named port live holds [`fixed_ports`] while it does.

/// The lock for this test process.
static FIXED_PORTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Holds the checked ports for one test: the lock above for this process, and a lock file for
/// every other one on the computer.
pub(crate) struct FixedPorts {
    _file: std::fs::File,
    _here: std::sync::MutexGuard<'static, ()>,
}

pub(crate) fn fixed_ports() -> FixedPorts {
    let here = FIXED_PORTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let path = std::env::temp_dir().join("tamma-gridcalc-fixed-ports.lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .unwrap_or_else(|e| panic!("open {}: {e}", path.display()));
    file.lock()
        .unwrap_or_else(|e| panic!("lock {}: {e}", path.display()));
    FixedPorts {
        _file: file,
        _here: here,
    }
}
