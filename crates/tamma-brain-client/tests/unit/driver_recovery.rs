use super::*;

#[tokio::test]
async fn discontinued_waits_never_acknowledge_an_answer() {
    let waits = HumanWaits::default();
    let pending = PendingHuman {
        run_id: "run".into(),
        root_run_id: None,
        wait_id: "wait".into(),
        step_seq: 2,
        stage_id: "review".into(),
        kind: HumanWaitKind::Question,
        reason_code: None,
        question: "private fixture".into(),
        options: vec![],
        action_key: None,
        expires_at_ms: 0,
        requires_user_answer: false,
        held_for_orchestrator: false,
        binds: None,
        plan_stage_id: None,
        plan_body: None,
        plan_sha256: None,
        plan_truncated: false,
        plan_invalid: false,
        has_structured_bind: false,
    };
    let answer = || HumanAnswer {
        wait_id: "wait".into(),
        choice: "yes".into(),
        answer: None,
        answered_by: AnsweredBy::User,
    };
    let diagnostic = format!("{pending:?}");
    assert!(diagnostic.contains("review") && !diagnostic.contains("private fixture"));
    for received in [false, true] {
        let rx = waits.register(pending.clone());
        assert!(format!("{waits:?}") == "HumanWaits { pending: 1 }");
        let outcome = if received {
            let (result, _) = tokio::join!(waits.answer("run", answer()), async {
                drop(rx.await);
            });
            result
        } else {
            drop(rx);
            waits.answer("run", answer()).await
        };
        assert!(matches!(outcome,Err(BrainClientError::Local(m)) if m=="the run stopped waiting"));
        assert!(waits.all().is_empty());
    }
    crate::interrupt_lock_owner(|| {
        waits
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    });
    assert!(
        matches!(waits.answer("run",answer()).await,Err(BrainClientError::Local(m)) if m.contains("lock poisoned"))
    );
}
