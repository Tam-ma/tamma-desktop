#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
//! The Juice budget through the running daemon: the person sets it, it survives a restart,
//! and it is read per project with what is used and remaining this month, in US dollars.
mod common;
use common::{client, Home};
use serde_json::json;

#[tokio::test]
async fn the_juice_budget_is_set_read_and_kept_across_a_restart() {
    let home = Home::new();
    let d = home.start().await;
    let mut c = client(&d).await;
    let set = c
        .call(
            "governance.design_budget.set",
            json!({"project_id": "shop", "usd": 12.5}),
        )
        .await
        .unwrap();
    assert_eq!(set["limit_usd"], 12.5, "{set}");
    c.call(
        "governance.design_budget.set",
        json!({"project_id": "shop", "usd": -1}),
    )
    .await
    .unwrap_err();
    d.shutdown().await;

    let d = home.start().await;
    let mut c = client(&d).await;
    let read = c
        .call(
            "governance.design_budget.get",
            json!({"project_id": "shop"}),
        )
        .await
        .unwrap();
    assert_eq!(
        (
            &read["state"],
            &read["limit_usd"],
            &read["used_usd"],
            &read["remaining_usd"]
        ),
        (&json!("within"), &json!(12.5), &json!(0.0), &json!(12.5)),
        "{read}"
    );
    assert_eq!(read["period"], "month");
    let other = c
        .call(
            "governance.design_budget.get",
            json!({"project_id": "blog"}),
        )
        .await
        .unwrap();
    assert_eq!(other["state"], "none", "{other}");
    d.shutdown().await;
}
