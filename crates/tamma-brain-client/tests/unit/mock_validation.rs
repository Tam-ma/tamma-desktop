use super::*;
use crate::{device::DeviceIdentity, BrainResult};

#[test]
fn the_mock_rejects_incomplete_proofs_and_keys_that_do_not_match_the_registered_device(
) -> BrainResult<()> {
    let dir = tempfile::tempdir()?;
    let device = DeviceIdentity::load_or_create(
        dir.path(),
        &*crate::seat_vault::MemorySeatVault::for_dir(dir.path()),
    )?;
    let other_dir = tempfile::tempdir()?;
    let other = DeviceIdentity::load_or_create(
        other_dir.path(),
        &*crate::seat_vault::MemorySeatVault::for_dir(other_dir.path()),
    )?;
    let proof = device.sign_dpop("GET", "/test", "fixture", now_ms(), None)?;
    let mut state = State::default();
    let (payload, _) = proof
        .split_once('.')
        .ok_or_else(|| crate::BrainClientError::Invalid("missing fixture fields".into()))?;
    for (candidate, message) in [
        ("absent".to_owned(), "invalid dpop proof"),
        ("AA.AA".into(), "invalid dpop proof"),
        (format!("{payload}.AA"), "invalid dpop proof"),
        (proof.clone(), "unknown device"),
    ] {
        let rejected = verify_proof(&mut state, &candidate, "GET", "/test", "fixture", None);
        assert!(matches!(rejected,Err((401,v)) if v["message"]==message));
        assert!(state.jtis.is_empty());
    }
    state
        .devices
        .insert(device.device_id().into(), other.verifying_key());
    assert!(
        matches!(verify_proof(&mut state,&proof,"GET","/test","fixture",None),Err((401,v)) if v["message"]=="invalid dpop proof")
    );
    assert!(state.jtis.is_empty());
    Ok(())
}

#[test]
fn cycle_fan_in_distinguishes_an_unfinished_child_from_a_terminal_halt() {
    let mut state = State::default();
    state.runs.insert("child".into(), RunState::default());
    assert!(!child_ended_short(&state, "child"));
    for (kind, short) in [("complete", false), ("halt", true), ("escalate", true)] {
        state
            .runs
            .get_mut("child")
            .unwrap_or_else(|| unreachable!())
            .ended = Some(json!({"kind":kind}));
        assert_eq!(child_ended_short(&state, "child"), short);
    }
}
