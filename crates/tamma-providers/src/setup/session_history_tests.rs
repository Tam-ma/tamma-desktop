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
