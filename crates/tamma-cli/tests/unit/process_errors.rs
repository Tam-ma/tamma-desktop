use super::*;
use crate::exit::Exit;

#[test]
fn runtime_and_executable_lookup_failures_remain_distinguishable_to_cli_clients() {
    let failure = std::io::Error::other("fixture startup failure");
    let encoded = runtime_error(failure);
    assert!(
        encoded.exit == Exit::Internal
            && encoded.message == "cannot start runtime: fixture startup failure"
    );
    let missing = session::executable_error(std::io::ErrorKind::NotFound.into());
    assert!(
        missing.exit == Exit::Unavailable && missing.message.contains("cannot locate tamma binary")
    );
}

#[tokio::test]
async fn an_interrupted_worker_returns_an_internal_cli_error() {
    let task = tokio::spawn(std::future::pending::<()>());
    task.abort();
    let result = task.await.map_err(worker_error);
    assert!(matches!(result,Err(e) if e.exit==Exit::Internal && e.message.contains("cancel")));
}
