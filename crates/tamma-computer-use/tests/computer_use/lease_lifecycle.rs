use super::*;

#[test]
fn human_signals_update_the_lease_read_by_the_controller() {
    for signal in [
        HumanSignal::MouseMoved { x: 0, y: 0 },
        HumanSignal::KeyPressed,
        HumanSignal::ScreenLocked,
        HumanSignal::ObserverLost,
        HumanSignal::AppRestarted { pid: 101 },
        HumanSignal::KillSwitch,
    ] {
        let f = fixture();
        let (state, reason) = match signal {
            HumanSignal::MouseMoved { .. } | HumanSignal::KeyPressed => ("paused", "human_input"),
            HumanSignal::ScreenLocked => ("paused", "screen_locked"),
            HumanSignal::ObserverLost => ("paused", "observer_lost"),
            HumanSignal::AppRestarted { .. } => ("revoked", "app_restarted"),
            HumanSignal::KillSwitch => ("revoked", "kill_switch"),
        };
        assert_eq!(
            f.call("computer_use.capabilities", json!({})).unwrap()["available"],
            true
        );
        let lease = f.acquire(1).unwrap();
        let params = json!({"thread_id":"t","lease_id":lease["lease_id"]});
        f.call("computer_use.human_input", json!(signal)).unwrap();
        let got = f.call("computer_use.lease.get", params.clone()).unwrap();
        assert_eq!(got["state"]["state"], state);
        assert_eq!(got["state"]["reason"], reason);
        f.call("computer_use.lease.release", params).unwrap();
        assert_eq!(f.rt.counts().total_active(), 0);
        assert_eq!(
            f.call("computer_use.uncertain", json!({})).unwrap()["uncertain"],
            json!([])
        );
    }
}

#[test]
fn disappearing_window_prevents_new_leases_and_replay_mode_is_visible() {
    let f = fixture();
    f.desktop.remove_window(1);
    assert!(f.acquire(1).is_err());
    for mode in [RuntimeMode::Replay, RuntimeMode::Live] {
        f.rt.set_mode(mode);
        assert_eq!(f.rt.mode(), mode);
    }
}

#[test]
fn lease_expiry_drops_queued_actions_and_invalidates_snapshot_references() {
    use tamma_computer_use::computer::ActionRequest;
    let f = fixture();
    let lease = f.acquire(1).unwrap();
    let id = lease["lease_id"].as_str().unwrap();
    let snap = f.rt.computer.snapshot("t", id).unwrap();
    let reference = snap["elements"][0]["ref"].as_str().unwrap().to_owned();
    let action: ActionRequest =
        serde_json::from_value(json!({"lease_id":id,"kind":"press","target":{"ref":reference}}))
            .unwrap();
    f.rt.computer.enqueue("t", action).unwrap();
    assert_eq!(f.rt.counts().computer_queued_actions, 1);
    let deadline = lease["expires_at_ms"].as_u64().unwrap();
    f.clock.advance(deadline);
    assert_eq!(f.rt.expired_pending(), 1);
    assert_eq!(f.rt.sweep_expired().computer_leases_expired, 1);
    assert!(f.rt.computer.drain().is_empty());
    assert_eq!(f.rt.expired_pending(), 0);
    assert_eq!(f.rt.counts().computer_queued_actions, 0);
    assert!(matches!(
        f.rt.computer.lease(id).unwrap().state,
        tamma_computer_use::computer::LeaseState::Expired
    ));
}

#[test]
fn queued_input_is_held_on_pause_and_flushed_on_expiry_or_revocation() {
    for expire in [true, false] {
        let f = fixture();
        assert_eq!(
            f.rt.computer.snapshot("t", "missing").unwrap_err().code,
            codes::LEASE_REQUIRED
        );
        let lease = f.acquire(1).unwrap();
        let id = lease["lease_id"].as_str().unwrap();
        let first = f.rt.computer.snapshot("t", id).unwrap();
        let second = f.rt.computer.snapshot("t", id).unwrap();
        assert_ne!(first["elements"][0]["ref"], second["elements"][0]["ref"]);
        let params = json!({"thread_id":"t","lease_id":id,"kind":"set_value","target":{"ref":second["elements"][1]["ref"]}});
        assert_eq!(
            f.call("computer_use.act", params.clone())
                .unwrap_err()
                .message,
            "value is required"
        );
        let mut fill = params.clone();
        fill["value"] = json!("changed");
        f.call("computer_use.act", fill).unwrap();
        let snap = f.rt.computer.snapshot("t", id).unwrap();
        assert_eq!(snap["elements"][1]["value"], "changed");
        f.rt.computer.human_signal(&HumanSignal::KeyPressed);
        let error = f.call("computer_use.act", params.clone()).unwrap_err();
        assert_eq!(error.code, codes::PAUSED);
        assert_eq!(error.data.unwrap()["held"], true);
        f.rt.computer.resume("t", id, true).unwrap();
        f.call("computer_use.enqueue", params).unwrap();
        if expire {
            f.clock.advance(lease["expires_at_ms"].as_u64().unwrap());
            assert_eq!(
                f.rt.computer.snapshot("t", id).unwrap_err().code,
                codes::LEASE_EXPIRED
            );
        } else {
            f.rt.computer.release("t", id).unwrap();
        }
        assert!(f.rt.computer.drain().is_empty());
    }
}

#[test]
fn human_activity_during_admission_holds_the_effect_for_resume() {
    let f = fixture_with_audit(|e, desktop| {
        if e.event_type == "COMPUTER_USE.ACTION.ADMITTED" {
            desktop.human(HumanSignal::KeyPressed);
        }
    });
    let lease = f.acquire(1).unwrap();
    let id = lease["lease_id"].as_str().unwrap();
    let snap = f.rt.computer.snapshot("t", id).unwrap();
    let err=f.call("computer_use.act",json!({"thread_id":"t","lease_id":id,"kind":"press","target":{"ref":snap["elements"][0]["ref"]}})).unwrap_err();
    assert_eq!(err.code, codes::PAUSED);
    assert!(f.desktop.effects().is_empty());
    assert_eq!(f.rt.counts().computer_queued_actions, 1);
}
