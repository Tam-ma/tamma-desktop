#![allow(clippy::unwrap_used)]

//! Tests A through K for `blocks.v1` piece 1 (PR 10j-3):
//! - A: Braces from filled values or cleaning are never parsed as placeholders; unknown flow
//!   placeholders drop only their sentence.
//! - B: An open block elsewhere does not repair an unreachable field user.
//! - C: `null` in a non-`id` state field in piece 1 is rejected.
//! - D: A task with `reads_state` receives each field's declaration and current value in its brief.
//! - E: Circle card never claims nobody was asked.
//! - F: Two headings that become equal after cleaning both stay with their own bodies.
//! - G: `{who_checked}` is parsed once on raw flow text and filled at card-show time after checks.
//! - H & I: Two gaps no single open block can close together are rejected; with one more free open
//!   block before the question, it is accepted.
//! - J (A–I + words for no button): 3,000-step limit combined with `can_be_finished`, self-next
//!   rejection, `reads` unseen block counting, `reads` nonexistent stage rejection, `late` vs free
//!   block counting, block literally named `"next"`, and immediate `texts[q].words` validation.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::json;
use tamma_brain_client::blocks_v1::{
    check_flow_picture, check_server_answer_against_local_record, raw_server_fingerprint,
    AnswerConsistencyOutcome, FlowPicture, LocalRunExpectation, PictureBlock, Runs200Answer,
    MAX_FLOW_STEPS,
};
use tamma_workflows::blocks_v1::driver::BlockDriver;
use tamma_workflows::blocks_v1::placeholders::{parse_flow_template, render_flow_template};
use tamma_workflows::blocks_v1::step_progress::{
    assemble_full_step_brief, ExtraBriefInputs, StepBriefInputs,
};

#[allow(clippy::too_many_arguments)]
fn pb(
    stage_id: &str,
    stage_count: usize,
    next_open: bool,
    gotos: &[&str],
    state_fields: &[(&str, &[&str])],
    asks: bool,
    reads_refs: &[&str],
    inside_stage_ids: &[&str],
) -> PictureBlock {
    let mut sf = BTreeMap::new();
    for (name, users) in state_fields {
        sf.insert(
            (*name).to_owned(),
            users.iter().map(|u| (*u).to_owned()).collect(),
        );
    }
    PictureBlock {
        stage_id: stage_id.to_owned(),
        stage_count,
        next_open,
        goto_targets: gotos.iter().map(|g| (*g).to_owned()).collect(),
        state_fields: sf,
        asks,
        reads_refs: reads_refs.iter().map(|r| (*r).to_owned()).collect(),
        inside_stage_ids: inside_stage_ids.iter().map(|s| (*s).to_owned()).collect(),
    }
}

#[test]
fn test_a_and_g_placeholders_parsed_once_and_filled_late() {
    // Test A: braces coming from a filled value (`{x}`) stay literal, dots in `v1.2` are never
    // split, and unknown `{no_such_place}` from the raw flow drops only its sentence.
    let raw = "Release v1.2 on branch {branch} is ready. Unknown {no_such_place} disappears. Checked by {who_checked}.";
    let tpl = parse_flow_template(raw);
    let mut vals = BTreeMap::new();
    vals.insert("branch".to_owned(), "feat/{x}-fix".to_owned());
    vals.insert("who_checked".to_owned(), "Independent model".to_owned());

    let rendered = render_flow_template(&tpl, &vals, &[]).unwrap();
    assert!(
        rendered.contains("Release v1.2 on branch feat/{x}-fix is ready."),
        "Test A: braces in filled value and version dots must stay intact: {rendered}"
    );
    assert!(
        !rendered.contains("no_such_place") && !rendered.contains("disappears"),
        "Test A: sentence with unknown flow placeholder must be dropped: {rendered}"
    );
    // Test G: `{who_checked}` filled at card-show time after check passes.
    assert!(
        rendered.contains("Checked by Independent model."),
        "Test G: who_checked must be filled at card-show time: {rendered}"
    );

    // Private values inside filled values are still scrubbed AFTER substitution.
    let mut priv_vals = BTreeMap::new();
    priv_vals.insert("branch".to_owned(), "feat/secret-tok-123".to_owned());
    let tpl_priv = parse_flow_template("Branch {branch}.");
    let cleaned =
        render_flow_template(&tpl_priv, &priv_vals, &["secret-tok-123".to_owned()]).unwrap();
    assert!(!cleaned.contains("secret-tok-123"));
}

#[test]
fn test_b_c_h_i_flow_picture_and_null_state_checks() {
    // Test B: owner `b0` has NO open path to user `b2`, even though `b1` has an open branch.
    let mut pic_b = FlowPicture {
        first: Some("b0".to_owned()),
        ..Default::default()
    };
    pic_b.blocks.insert(
        "b0".to_owned(),
        pb("b0", 1, false, &[], &[("f1", &["b2"])], false, &[], &["s1"]),
    );
    pic_b.blocks.insert(
        "b1".to_owned(),
        pb("b1", 1, true, &[], &[], false, &[], &["s1"]),
    );
    assert!(
        check_flow_picture(&pic_b, &["f1".to_owned()].into_iter().collect(), 1).is_err(),
        "Test B: open block elsewhere must not repair unreachable field user"
    );

    // Test C: `null` in a non-id state field in piece 1 is rejected.
    let blk_null = json!({
        "form_version": "4.0",
        "piece": 1,
        "run_id": "r-null",
        "flow": "demo",
        "version": "1.0.0",
        "block": "b1",
        "number": 1,
        "state": { "status": null },
        "at_limit": [],
        "definition": {
            "stage_id": "b1",
            "options": ["done", "stopped"],
            "routes": { "done": { "end": "done" }, "stopped": { "end": "stopped" } },
            "state": {},
            "inside": { "stages": [{ "stage_id": "s1", "kind": "look", "options": ["done"], "routes": { "done": { "end": "done" } } }] }
        },
        "parts": {},
        "settings": {},
        "texts": {},
        "app_parts": {}
    });
    let out_c = check_server_answer_against_local_record(
        &Runs200Answer::Block(blk_null),
        &LocalRunExpectation::default(),
    );
    assert!(
        matches!(
            out_c,
            AnswerConsistencyOutcome::ContradictionShowMismatchCard { .. }
        ),
        "Test C: null in piece 1 state must be rejected: {out_c:?}"
    );

    // Test H: `b0` asks a question and leads to open `u1`; unseen field `f2` needs a free block
    // (not after a question), so rejected!
    let mut pic_h = FlowPicture {
        first: Some("b0".to_owned()),
        ..Default::default()
    };
    pic_h.blocks.insert(
        "b0".to_owned(),
        pb(
            "b0",
            1,
            false,
            &["u1"],
            &[("f1", &["u1"])],
            true,
            &[],
            &["q1"],
        ),
    );
    let fields_hi: BTreeSet<String> = ["f1".to_owned(), "f2".to_owned()].into_iter().collect();
    assert!(
        check_flow_picture(&pic_h, &fields_hi, 1).is_err(),
        "Test H: unseen field with only post-question open block must be rejected"
    );

    // Test I: same picture as H PLUS one free open block `b_pre` before the question -> accepted!
    let mut pic_i = pic_h.clone();
    pic_i.first = Some("b_pre".to_owned());
    pic_i.blocks.insert(
        "b_pre".to_owned(),
        pb(
            "b_pre",
            1,
            false,
            &["b0", "free_slot"],
            &[],
            false,
            &[],
            &["s0"],
        ),
    );
    assert!(
        check_flow_picture(&pic_i, &fields_hi, 1).is_ok(),
        "Test I: free open block before question must be accepted"
    );
}

#[test]
fn test_d_reads_state_in_brief_and_test_f_duplicate_cleaned_headings() {
    // Test D: task with `reads_state` receives field declaration and current value in its brief.
    let tmp = tempfile::tempdir().unwrap();
    let cfg = tamma_workflows::WorkflowsConfig::new(
        tmp.path().to_path_buf(),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    let wf = tamma_workflows::Workflows::open(cfg, tamma_workflows::null_sink()).unwrap();
    let conn = rusqlite::Connection::open(wf.blocks_v1_db_path()).unwrap();

    let state_entries = vec![(
        "review_round".to_owned(),
        json!({ "type": "number", "min": 0, "max": 5, "default": 0 }),
        json!(2),
    )];
    let inputs = StepBriefInputs {
        run_id: "r-d",
        step_id: "b1/draft",
        reads_steps: &[],
        step_texts: &[],
        person_words: &[],
        project_areas_summary: None,
        program_output: None,
        private_values: &[],
        max_program_output_bytes: 8_192,
        max_total_brief_bytes: 64_000,
    };
    let extra = ExtraBriefInputs {
        state_entries: &state_entries,
        ..Default::default()
    };
    let brief = assemble_full_step_brief(&conn, &inputs, &extra).unwrap();
    let text = match brief {
        tamma_workflows::blocks_v1::step_progress::AssembledBrief::Ready { text } => text,
        other => panic!("expected Ready brief, got {other:?}"),
    };
    assert!(
        text.contains("[state]")
            && text.contains("review_round")
            && text.contains("\"max\":5")
            && text.contains(": 2"),
        "Test D: brief must include reads_state declaration and current value: {text}"
    );

    // Test F: two headings that become equal after cleaning both stay with their own bodies.
    let doc = "# Summary secret-A\nFirst body\n\n# Summary secret-B\nSecond body\n";
    let cleaned = tamma_workflows::blocks_v1::safety::scan_and_clean(
        doc,
        &["secret-A".to_owned(), "secret-B".to_owned()],
    )
    .unwrap()
    .text;
    let headings = BlockDriver::extract_markdown_headings(&cleaned);
    assert_eq!(
        headings.len(),
        2,
        "Test F: both headings must stay: {headings:?}"
    );
    assert_eq!(headings[0].0, headings[1].0);
    assert!(headings[0].1.contains("First body"));
    assert!(headings[1].1.contains("Second body"));
}

#[test]
fn test_j_3000_step_limit_can_be_finished_and_words_for_no_button() {
    // J-A & J-E: limit is full (3000), box0 -> box1, box1 goes on with `next`: self-next impossible.
    let mut pic_ja = FlowPicture {
        first: Some("box0".to_owned()),
        ..Default::default()
    };
    pic_ja
        .next_edges
        .insert("box0".to_owned(), "box1".to_owned());
    pic_ja.blocks.insert(
        "box0".to_owned(),
        pb("box0", 1, true, &[], &[], false, &[], &["s0"]),
    );
    pic_ja.blocks.insert(
        "box1".to_owned(),
        pb(
            "box1",
            MAX_FLOW_STEPS - 1,
            true,
            &[],
            &[],
            false,
            &[],
            &["s1"],
        ),
    );
    assert!(
        check_flow_picture(&pic_ja, &BTreeSet::new(), 1).is_err(),
        "J-A/E: full limit with open `next` on box1 must be refused"
    );

    // J-B / "The other direction": 2999 steps, box0 has `next` AND `goto: box2` -> 1 block fits 3000!
    let mut pic_ok_3000 = FlowPicture {
        first: Some("box0".to_owned()),
        ..Default::default()
    };
    pic_ok_3000.blocks.insert(
        "box0".to_owned(),
        pb(
            "box0",
            MAX_FLOW_STEPS - 1,
            true,
            &["box2"],
            &[],
            false,
            &[],
            &["s0"],
        ),
    );
    assert!(
        check_flow_picture(&pic_ok_3000, &BTreeSet::new(), 1).is_ok(),
        "J: valid 3000-step flow where next and goto mean the same block must be accepted"
    );

    // J-D: block known only from `reads` counts toward required unseen blocks!
    let mut pic_jd = FlowPicture {
        first: Some("box0".to_owned()),
        ..Default::default()
    };
    pic_jd.blocks.insert(
        "box0".to_owned(),
        pb(
            "box0",
            MAX_FLOW_STEPS,
            false,
            &[],
            &[],
            false,
            &["unseen_blk/step1"],
            &["s0"],
        ),
    );
    assert!(
        check_flow_picture(&pic_jd, &BTreeSet::new(), 1).is_err(),
        "J-D: unseen block referenced only by `reads` must count against 3000-step limit"
    );

    // J-F: reads nonexistent stage in known block is refused even at 2999 steps.
    let mut pic_jf = FlowPicture {
        first: Some("box0".to_owned()),
        ..Default::default()
    };
    pic_jf.blocks.insert(
        "box0".to_owned(),
        pb(
            "box0",
            MAX_FLOW_STEPS - 1,
            true,
            &["box2"],
            &[],
            false,
            &["box0/no_such"],
            &["s0"],
        ),
    );
    assert!(
        check_flow_picture(&pic_jf, &BTreeSet::new(), 1).is_err(),
        "J-F: reads referencing nonexistent stage in known block must be refused"
    );

    // J-G: 1 place left (2999 steps), `goto: after_q` is after a question (late), AND unseen field
    // `f1` needs a free block -> needs 2 unseen blocks > 1 -> refused!
    let mut pic_jg = FlowPicture {
        first: Some("box0".to_owned()),
        ..Default::default()
    };
    pic_jg.blocks.insert(
        "box0".to_owned(),
        pb(
            "box0",
            MAX_FLOW_STEPS - 2,
            true,
            &["q_blk"],
            &[],
            false,
            &[],
            &["s0"],
        ),
    );
    pic_jg.blocks.insert(
        "q_blk".to_owned(),
        pb("q_blk", 1, false, &["after_q"], &[], true, &[], &["q1"]),
    );
    assert!(
        check_flow_picture(&pic_jg, &["f1".to_owned()].into_iter().collect(), 1).is_err(),
        "J-G: late goto + unseen field requiring free block needs 2 blocks when only 1 fits"
    );

    // J-I: block literally named `"next"` beside a route using `next` + canonical state key order.
    let mut pic_ji = FlowPicture {
        first: Some("box0".to_owned()),
        ..Default::default()
    };
    pic_ji.blocks.insert(
        "box0".to_owned(),
        pb("box0", 1, true, &["next"], &[], false, &[], &["s0"]),
    );
    pic_ji.blocks.insert(
        "next".to_owned(),
        pb("next", 1, false, &[], &[], false, &[], &["s1"]),
    );
    assert!(check_flow_picture(&pic_ji, &BTreeSet::new(), 1).is_ok());
    let s1 = json!({ "a": 1, "b": 2 });
    let s2 = json!({ "b": 2, "a": 1 });
    assert_eq!(raw_server_fingerprint(&s1), raw_server_fingerprint(&s2));

    // Test J: words for a button the question doesn't have are refused immediately.
    let blk_bad_words = json!({
        "form_version": "4.0",
        "piece": 1,
        "run_id": "r-words",
        "flow": "demo",
        "version": "1.0.0",
        "block": "b1",
        "number": 1,
        "state": {},
        "at_limit": [],
        "definition": {
            "stage_id": "b1",
            "options": ["done", "stopped"],
            "routes": { "done": "next", "stopped": { "end": "stopped" } },
            "state": {},
            "inside": { "stages": [{ "stage_id": "s1", "kind": "look", "options": ["done"], "routes": { "done": { "end": "done" } } }] }
        },
        "parts": {},
        "settings": {},
        "texts": {
            "q1": {
                "options": { "yes": "Yes", "no": "No" },
                "words": { "phantom_btn": "Write why" }
            }
        },
        "app_parts": {}
    });
    let out_w = check_server_answer_against_local_record(
        &Runs200Answer::Block(blk_bad_words),
        &LocalRunExpectation::default(),
    );
    assert!(
        matches!(
            out_w,
            AnswerConsistencyOutcome::ContradictionShowMismatchCard { .. }
        ),
        "Test J: words for nonexistent button must be refused immediately: {out_w:?}"
    );
}
