pub(crate) fn poison_test_lock<T: Send>(lock: &std::sync::Mutex<T>) {
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let _guard = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            panic!("fixture worker interrupted");
        });
        assert!(worker.join().is_err());
    });
}
