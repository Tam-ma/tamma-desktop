use super::*;

#[test]
fn interrupted_budget_worker_retains_the_largest_reported_complexity() {
    let budgets = Budgets::new();
    crate::poison_test_lock(&budgets.inner);
    for n in ["17", "2", "-3"] {
        budgets.observe(
            "fixture",
            &HttpResponse::json(200, &Value::Null).with_header("x-complexity", n),
        );
    }
    assert_eq!(budgets.snapshot("fixture").max_complexity, 17);
    let mut response = HttpResponse::json(502, &Value::Null);
    response.body = b"not JSON".to_vec();
    assert!(
        matches!(response.parse_json(),Err(e) if e.stable_code()==Some(codes::REMOTE) && e.message.contains("502"))
    );
}
