use super::*;

#[test]
fn failed_git_commands_identify_the_branch_and_whether_an_identity_is_needed() {
    for (detail, code) in [
        ("please tell me who you are", codes::GIT_IDENTITY),
        ("empty ident", codes::GIT_IDENTITY),
        ("cannot open index", codes::GIT_FAILED),
    ] {
        let error = git_failure("topic", "rebase", detail);
        assert!(error.stable_code() == Some(code) && error.code == tamma_core::ErrorCode::Internal);
        assert!(error
            .data
            .is_some_and(|d| d["branch"] == "topic" && d["stderr"] == detail));
    }
}
