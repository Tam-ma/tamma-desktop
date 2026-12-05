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
