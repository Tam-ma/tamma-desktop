use super::*;

#[test]
fn history_prunes_the_oldest_finished_login_and_keeps_pending_sessions() {
    let sessions = LoginRegistry::default();
    let (pending, control, _) = sessions.begin("ongoing", LoginMethod::OfficialCli, 0);
    let mut completed = Vec::new();
    for time in 1..=MAX_FINISHED_LOGINS as i64 + 1 {
        let (view, _, fresh) = sessions.begin("repeated", LoginMethod::OfficialCli, time);
        assert!(fresh);
        let error = ProviderError::new(ErrorKind::AuthExpired, "fixture signed out");
        let finished = sessions.finish(&view.login_id, &Err(error), time).unwrap();
        assert_eq!(finished.status, LoginStatus::Failed);
        assert_eq!(finished.error_kind, Some(ErrorKind::AuthExpired));
        completed.push(view.login_id);
    }
    assert!(sessions.get(&completed[0]).is_none());
    for id in &completed[1..] {
        assert!(sessions.get(id).is_some());
    }
    assert_eq!(
        sessions.latest_for("REPEATED").unwrap().login_id,
        *completed.last().unwrap()
    );
    assert_eq!(
        sessions.get(&pending.login_id).unwrap().status,
        LoginStatus::Pending
    );
    sessions.cancel_for("ONGOING");
    assert!(control.is_cancelled());
    assert!(sessions.latest_for("ongoing").is_none());
    assert!(sessions.latest_for("repeated").is_some());
}

#[test]
fn simultaneous_sign_ins_use_the_login_id_to_break_the_timestamp_tie() {
    let sessions = LoginRegistry::default();
    let mut ids = Vec::new();
    for _ in 0..3 {
        let (v, _, _) = sessions.begin("fixture", LoginMethod::OfficialCli, 4);
        sessions.finish(&v.login_id, &Err(ProviderError::unsupported("fixture")), 4);
        ids.push(v.login_id);
    }
    let most_recent = ids.iter().max().unwrap();
    assert_eq!(
        &sessions.latest_for("FIXTURE").unwrap().login_id,
        most_recent
    );
    // A worker that unwinds while holding the registry leaves the other workflows accessible.
    let lost = std::panic::catch_unwind(|| {
        let _guard = sessions.entries.lock().unwrap();
        panic!("fixture worker stopped");
    });
    assert!(lost.is_err());
    assert_eq!(
        &sessions.latest_for("fixture").unwrap().login_id,
        most_recent
    );
}

#[test]
fn setup_cannot_run_serializes_the_reason_for_the_settings_view() {
    use crate::driver::ReasonCode;
    for code in [
        None,
        Some(ReasonCode::AgySignInUnconfirmed),
        Some(ReasonCode::MultilineThroughBatchShim),
        Some(ReasonCode::Other),
    ] {
        let mut error = ProviderError::new(ErrorKind::CannotRun, "fixture reason");
        error.code = code;
        let wire = serde_json::to_value(AuthStatus::cannot_run(&error)).unwrap();
        assert_eq!(wire["state"], "cannot_run");
        assert_eq!(wire["detail"], "fixture reason");
        assert_eq!(
            wire.get("code").and_then(Value::as_str),
            code.map(ReasonCode::as_str)
        );
    }
}
