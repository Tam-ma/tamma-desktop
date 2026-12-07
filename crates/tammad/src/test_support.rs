use std::sync::Mutex;

/// Simulates a failed worker while holding an isolated fixture lock.
pub(crate) fn poison<T: Send>(mutex: &Mutex<T>) {
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let _held = mutex.lock().unwrap();
            panic!("fixture worker stopped");
        });
        assert!(worker.join().is_err());
    });
}

/// Runs a test that needs a process-wide setting in its own copy of the test harness.
pub(crate) fn isolated(process: impl FnOnce(&mut std::process::Command)) -> bool {
    const CHILD: &str = "TAMMAD_ISOLATED_FIXTURE";
    let thread = std::thread::current();
    let name = thread.name().expect("named test thread");
    if std::env::var(CHILD).as_deref() == Ok(name) {
        return true;
    }
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child.args(["--exact", name]).env(CHILD, name);
    process(&mut child);
    let output = child.output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}"
    );
    false
}
