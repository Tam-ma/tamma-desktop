use super::*;

#[test]
fn cancel_command_only_stops_the_clone_named_by_the_ui() {
    use tauri::Manager;
    let app = tauri::test::mock_app();
    let jobs = CloneJobs::default();
    let first = Arc::new(CloneJob::default());
    let second = Arc::new(CloneJob::default());
    {
        let mut map = jobs.jobs.lock().unwrap();
        map.insert("first".into(), first.clone());
        map.insert("second".into(), second.clone());
    }
    app.manage(jobs);
    assert!(!project_clone_cancel(app.state(), "absent".into()));
    assert!(project_clone_cancel(app.state(), "second".into()));
    assert!(second.is_cancelled());
    assert!(!first.is_cancelled());
}
