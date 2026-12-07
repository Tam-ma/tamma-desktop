use super::*;

#[test]
fn a_busy_truncate_records_a_heal_only_after_the_passive_checkpoint_succeeds() {
    let temp = tempfile::tempdir().unwrap();
    let root = tamma_core::StateRoot::open(temp.path()).unwrap();
    let store = Store::open(&root, Default::default()).unwrap();
    let engine = HealthEngine::new(Default::default());
    let inputs = HealthInputs {
        store: &store,
        native: None,
        context: None,
    };
    let req = HealRequest {
        checkpoint: Some(CheckpointMode::Truncate),
        ..Default::default()
    };
    for offline in [true, false] {
        let head = store.head().unwrap();
        let report = engine.heal_with_checkpoint(&inputs, &req, "manual", |mode| {
            if mode == CheckpointMode::Passive && offline {
                return Err(tamma_store::StoreError::Closed);
            }
            let mut r = store.checkpoint(mode)?;
            r.busy = mode == CheckpointMode::Truncate;
            Ok(r)
        });
        if offline {
            assert_eq!(report.unwrap_err(), "store is shut down");
            assert_eq!(engine.summary()["heals"], 0);
            assert_eq!(store.head().unwrap(), head);
        } else {
            let report = report.unwrap();
            assert_eq!(
                report["actions"],
                json!(["wal_checkpoint_truncate_deferred", "wal_checkpoint"])
            );
            let page = store
                .read_page(&tamma_store::EventQuery::after(head))
                .unwrap();
            assert_eq!(page.events[0].payload, report);
            assert_eq!(engine.summary()["last_heal"], report);
        }
    }
}
