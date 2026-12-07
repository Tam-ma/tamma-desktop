use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn paused_run_consumes_the_desktop_answer_and_records_its_choice() {
    let home = Home::new();
    let (mock, daemon, mut c, ws) = paid_without_test_command(&home).await;
    confirm_test_command(&mut c, &ws).await;
    let mut p = start_params(false);
    p["workflow_id"] = json!("await-human.v1");
    let started = c.call("brain.run.start", p).await.unwrap();
    let run = &started["run_id"];
    let wait = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let result = c
                .call("brain.run.pending", json!({"run_id": run}))
                .await
                .unwrap();
            if let Some(wait) = result["pending"].as_array().unwrap().first() {
                break wait.clone();
            }
        }
    })
    .await
    .expect("the mock opened its question");
    assert_eq!(wait["run_id"], *run);
    let answer = "Please use the reviewed invoice format";
    c.call(
        "brain.run.respond",
        json!({"run_id":run, "wait_id":wait["wait_id"], "choice":"approve", "answer":answer}),
    )
    .await
    .unwrap();

    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let status = c
                .call("brain.run.status", json!({"run_id":run}))
                .await
                .unwrap();
            if status["active"] == false
                && status["status"] != "running"
                && status["status"] != "awaiting_human"
            {
                break;
            }
        }
    })
    .await
    .expect("the resumed run finished");
    let page = c
        .call("brain.run.events", json!({"run_id":run}))
        .await
        .unwrap();
    let events = page["events"].as_array().unwrap();
    assert_eq!(events.last().unwrap()["kind"], "run.finished");
    let resumed = events.iter().find(|e| e["kind"] == "run.resumed").unwrap();
    assert_eq!(resumed["wait_id"], wait["wait_id"]);
    assert_eq!(resumed["choice"], "approve");
    assert_eq!(resumed["answered_by"], "user");
    let requests = mock.requests();
    let answers: Vec<_> = requests
        .iter()
        .filter(|(path, _)| path == "/v1/workflows/respond")
        .collect();
    assert_eq!(answers.len(), 1);
    assert_eq!(answers[0].1["answer"], answer);
    daemon.shutdown().await;
}
