//! v0.1.48 benchmark run gridcalc-sort (wf-01a24d4b-4aee-7698-bc29-b2ab46fdf29b), defect 5:
//! the ux_design step's first reply (event 7348) was sent back with 19 violations (event 7357)
//! and passed after one repair round (7390, 7399 `repaired`).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use serde_json::Value;

use crate::documents::{validate_body, DocumentTypeKey, ReferenceSets, ValidationReport};
use crate::ports::AgentRequest;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/gridcalc-v0148")
        .join(name)
}

fn reply(name: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(fixture(name)).unwrap()).unwrap()
}

/// What the lifecycle runs on a ux_design reply: the shape, the prompt budget, then the brief.
fn validate(body: &Value) -> ValidationReport {
    let report = validate_body(DocumentTypeKey::UxSpec, body, &ReferenceSets::default());
    let mut report = crate::documents::with_prompt_budget(report, DocumentTypeKey::UxSpec, body);
    let root = fixture("project");
    report
        .violations
        .extend(super::validate_brief(body, Some(&root)).violations);
    ValidationReport::from_violations(report.violations)
}

fn request(previous: Option<Value>, report: &ValidationReport) -> AgentRequest {
    let root = fixture("project");
    AgentRequest {
        stage_id: None,
        live_turn_id: None,
        approval_policy: Default::default(),
        cwd: Some(root.clone()),
        review_authors: Vec::new(),
        review_author_models: Vec::new(),
        review_author_reported_models: Vec::new(),
        sub_thread_id: String::new(),
        op_id: "op".into(),
        workflow_id: "wf-01a24d4b-4aee-7698-bc29-b2ab46fdf29b".into(),
        project_id: "default".into(),
        issue_id: "local-01a24d4b".into(),
        role: super::ROLE.into(),
        action: "design-ux".into(),
        document_type: DocumentTypeKey::UxSpec,
        brief: super::project_context(Some(&root)),
        inputs: Vec::new(),
        previous,
        previous_cut: false,
        violations: report.violations.clone(),
        review_notes: Vec::new(),
        subject: None,
        attempt: u32::from(!report.violations.is_empty()),
        round: 0,
        role_prompt: None,
        may_ask_person: true,
        env_facts: None,
        exclude_accounts: Vec::new(),
    }
}

fn message_at<'a>(report: &'a ValidationReport, pointer: &str) -> Option<&'a str> {
    report
        .violations
        .iter()
        .find(|v| v.pointer == pointer)
        .map(|v| v.message.as_str())
}

/// Recorded at event 7357: the 19 codes, in order, as the lifecycle sent them back.
const RECORDED: &[(&str, &str)] = &[
    (
        "UX_DESIGN.COMPONENT_NOT_GROUNDED",
        "/designSystem/components/11",
    ),
    (
        "UX_DESIGN.COMPONENT_NOT_GROUNDED",
        "/designSystem/components/12",
    ),
    (
        "UX_DESIGN.COMPONENT_NOT_GROUNDED",
        "/designSystem/components/13",
    ),
    (
        "UX_DESIGN.COMPONENT_NOT_GROUNDED",
        "/designSystem/components/14",
    ),
    (
        "UX_DESIGN.COMPONENT_NOT_GROUNDED",
        "/designSystem/components/15",
    ),
    (
        "UX_DESIGN.TOKEN_NOT_GROUNDED",
        "/designSystem/tokens/10/name",
    ),
    (
        "UX_DESIGN.TOKEN_NOT_GROUNDED",
        "/designSystem/tokens/11/name",
    ),
    (
        "UX_DESIGN.TOKEN_NOT_GROUNDED",
        "/designSystem/tokens/18/name",
    ),
    (
        "UX_DESIGN.TOKEN_NOT_GROUNDED",
        "/designSystem/tokens/8/name",
    ),
    (
        "UX_DESIGN.TOKEN_NOT_GROUNDED",
        "/designSystem/tokens/9/name",
    ),
    (
        "UX_DESIGN.SCREEN_COMPONENT_NOT_GROUNDED",
        "/screens/0/components/11",
    ),
    (
        "UX_DESIGN.SCREEN_COMPONENT_NOT_GROUNDED",
        "/screens/0/components/12",
    ),
    (
        "UX_DESIGN.SCREEN_COMPONENT_NOT_GROUNDED",
        "/screens/0/components/13",
    ),
    (
        "UX_DESIGN.SCREEN_COMPONENT_NOT_GROUNDED",
        "/screens/0/components/14",
    ),
    (
        "UX_DESIGN.SCREEN_COMPONENT_NOT_GROUNDED",
        "/screens/0/components/15",
    ),
    ("SHAPE.INVALID_UNION", "/screens/0/states/empty"),
    ("SHAPE.INVALID_UNION", "/screens/0/states/error"),
    ("SHAPE.INVALID_UNION", "/screens/0/states/loading"),
    ("SHAPE.INVALID_UNION", "/screens/0/states/longContent"),
];

/// Reproduction: every violation the validator finds in the recorded reply is one the run
/// recorded (on v0.1.48/main all 19 are found, in that order).
#[test]
fn first_reply_violations_are_the_recorded_ones() {
    let report = validate(&reply("ux_design_reply_first.json"));
    for v in &report.violations {
        eprintln!("{} {} :: {}", v.code, v.pointer, v.message);
        assert!(
            RECORDED.contains(&(v.code.as_str(), v.pointer.as_str())),
            "not recorded: {} {}",
            v.code,
            v.pointer
        );
    }
}

/// Control: the reply after the repair round (event 7390) passes, as recorded (7401).
#[test]
fn repaired_reply_passes() {
    let report = validate(&reply("ux_design_reply_repaired.json"));
    assert!(report.ok, "{:?}", report.violations);
}

/// `button, .import { padding; border; border-radius; background }` is one rule in
/// public/style.css: tokens named `button, .import padding` (etc.) are declared exactly so.
#[test]
fn selector_list_tokens_declared_by_one_rule_are_grounded() {
    let report = validate(&reply("ux_design_reply_first.json"));
    for i in 8..=11 {
        let pointer = format!("/designSystem/tokens/{i}/name");
        assert!(
            message_at(&report, &pointer).is_none(),
            "{pointer} is declared by `button, .import {{…}}`: {:?}",
            message_at(&report, &pointer)
        );
    }
}

/// The four states used `design` where the schema wants `description`: the repair line must say
/// which forms are allowed and which key is wrong.
#[test]
fn state_union_violation_names_the_allowed_forms_and_the_stray_key() {
    let report = validate(&reply("ux_design_reply_first.json"));
    let m = message_at(&report, "/screens/0/states/empty").expect("violation");
    assert!(m.contains("description") && m.contains("design"), "{m}");
}

/// `td.num` … `td.in-selection` are compound selectors of classes the stylesheet declares:
/// the repair line must name the class to write instead (`num`, `selected`).
#[test]
fn compound_selector_component_violation_names_the_class_to_use() {
    let report = validate(&reply("ux_design_reply_first.json"));
    for (i, class) in [(11, "num"), (14, "selected")] {
        let m = message_at(&report, &format!("/designSystem/components/{i}")).expect("violation");
        assert!(m.contains(&format!("`{class}`")), "components/{i}: {m}");
    }
}

/// `.tools .sep size` = `width 1px; height 22px`: `size` is not a property the rule sets. The
/// repair line must say so, or name the properties to use (`width`, `height`).
#[test]
fn made_up_property_token_violation_names_the_property() {
    let report = validate(&reply("ux_design_reply_first.json"));
    let m = message_at(&report, "/designSystem/tokens/18/name").expect("violation");
    assert!(
        m.contains("`size`") || (m.contains("width") && m.contains("height")),
        "{m}"
    );
}

/// The first prompt states each rule this reply broke: the state forms, one name per
/// component (no compound selector), and one real CSS property per token.
#[test]
fn first_prompt_states_each_rule_the_reply_broke() {
    let prompt = request(None, &ValidationReport::from_violations(Vec::new())).render_prompt();
    assert!(prompt.contains("{description"), "state forms not stated");
    assert!(
        prompt.contains("never a selector of several parts"),
        "compound selector rule not stated"
    );
    assert!(
        prompt.contains("`size`"),
        "made-up property rule not stated"
    );
}

/// Each compound selector is sent back once, as a component, and its message says to correct the
/// screens too: not again as a screen component.
#[test]
fn each_compound_selector_is_reported_once() {
    let report = validate(&reply("ux_design_reply_first.json"));
    let screen: Vec<&str> = report
        .violations
        .iter()
        .filter(|v| v.code == "UX_DESIGN.SCREEN_COMPONENT_NOT_GROUNDED")
        .map(|v| v.pointer.as_str())
        .collect();
    assert!(screen.is_empty(), "{screen:?}");
    for i in 11..=15 {
        let m = message_at(&report, &format!("/designSystem/components/{i}")).expect("violation");
        assert!(
            m.ends_with("Correct it where the screens list it too."),
            "{i}: {m}"
        );
    }
}

/// The compound message names the selector, the last class and where the stylesheet sets it.
#[test]
fn a_compound_selector_message_names_the_class_and_its_rules() {
    let report = validate(&reply("ux_design_reply_first.json"));
    let m = message_at(&report, "/designSystem/components/11").expect("violation");
    assert!(
        m.starts_with("`td.num` is a selector of several parts, and a component is one class, id or element name. Write `num`: the cited stylesheet sets it in `.grid td.num`. "),
        "{m}"
    );
}

/// The made-up property message names the properties the rule sets.
#[test]
fn a_made_up_property_message_lists_the_rule_s_properties() {
    let report = validate(&reply("ux_design_reply_first.json"));
    let m = message_at(&report, "/designSystem/tokens/18/name").expect("violation");
    assert!(
        m.starts_with("`size` is not a property the `.tools .sep` rule sets; it sets `background`, `height`, `width`. Name one token per property the rule sets, such as `.tools .sep background`. "),
        "{m}"
    );
}

/// The other forms of a compound name: its class used only in markup, a class the files do not
/// use, and a compound with no class at all.
#[test]
fn compound_hints_for_markup_only_unknown_and_classless_names() {
    let markup = crate::ux_markup::CitedMarkup::from_files([
        ("index.html", "<td class=\"cell\"></td><span></span>"),
        ("style.css", ".grid td { padding: 2px; }"),
    ]);
    assert_eq!(
        super::compound_hint("td.cell", &markup).as_deref(),
        Some("`td.cell` is a selector of several parts, and a component is one class, id or element name. Write `cell`, a class the cited files use. ")
    );
    assert_eq!(
        super::compound_hint("td.ghost", &markup).as_deref(),
        Some("`td.ghost` is a selector of several parts, and a component is one class, id or element name. ")
    );
    assert_eq!(super::compound_hint("td span", &markup), None);
    assert_eq!(super::compound_hint("cell", &markup), None);
    assert_eq!(super::compound_hint(".cell", &markup), None);
    // Where the class is set: at most the first few selectors, sorted.
    let css: String = (0..super::MAX_SUGGESTED_NAMES + 2)
        .map(|n| format!(".r{n:02} .cell {{ color: red; }}\n"))
        .collect();
    let many = crate::ux_markup::CitedMarkup::from_files([("style.css", css.as_str())]);
    let hint = super::compound_hint("td.cell", &many).unwrap();
    let shown = hint.matches(" .cell`").count();
    assert_eq!(shown, super::MAX_SUGGESTED_NAMES, "{hint}");
    assert!(hint.contains("`.r00 .cell`"), "{hint}");
}

/// The property hint is given only for one selector whose rules set other properties.
#[test]
fn the_property_hint_needs_one_selector_whose_rules_set_other_properties() {
    let markup = crate::ux_markup::CitedMarkup::from_files([(
        "style.css",
        ".sep { width: 1px; } .empty { } a, b { color: red; }",
    )]);
    let general = super::token_not_grounded_message("x y", &markup, &markup);
    for name in [".nope size", ".empty size", "a, b size"] {
        assert_eq!(
            super::token_not_grounded_message(name, &markup, &markup),
            general,
            "{name}"
        );
    }
    assert!(
        super::token_not_grounded_message(".sep size", &markup, &markup)
            .starts_with("`size` is not a property the `.sep` rule sets; it sets `width`.")
    );
    // Found in the project's uncited stylesheets when the cited ones lack it.
    let none = crate::ux_markup::CitedMarkup::default();
    assert!(super::token_not_grounded_message(".sep size", &none, &markup).starts_with("`size`"));
}
