use super::*;

#[tokio::test]
async fn revised_documents_keep_their_body_ancestry_and_issue() {
    let fx = Fx::new();
    let daemon = fx.start().await;
    let mut c = client(&daemon).await;
    let body = valid_example(DocumentTypeKey::Design);
    let first = call(
        &mut c,
        "document.register",
        json!({"document_type":"design","body":body,"issue_id":"export"}),
    )
    .await;
    let parent = &first["document"]["envelope"]["documentId"];
    assert!(parent.is_string());
    let second = call(
        &mut c,
        "document.register",
        json!({"document_type":"design","supersedes_document_id":parent,"body":body}),
    )
    .await;
    let child = &second["document"]["envelope"]["documentId"];
    assert_ne!(child, parent);
    let read = call(&mut c, "document.get", json!({"document_id":child})).await;
    assert_eq!(read["envelope"]["body"], body);
    assert_eq!(read["issue_id"], "export");
    let history = call(&mut c, "document.lineage", json!({"document_id":child})).await;
    assert_eq!(history["parents"][0]["envelope"]["documentId"], *parent);
    assert_eq!(history["revisions"][0]["envelope"]["documentId"], *parent);
    assert_eq!(history["revisions"][1]["envelope"]["documentId"], *child);
    let history = call(&mut c, "document.lineage", json!({"document_id":parent})).await;
    assert_eq!(history["children"][0]["envelope"]["documentId"], *child);
    for bad in [json!({}), json!({"document_id":child,"issue_id":"export"})] {
        assert_eq!(
            call_err(&mut c, "document.lineage", bad).await.kind(),
            Some(tamma_core::ErrorCode::InvalidParams)
        );
    }
    daemon.shutdown().await;
}
