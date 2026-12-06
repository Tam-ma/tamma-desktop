use super::*;
#[test]
fn runtime_options_preserve_the_independent_wire_and_display_fields() {
    let custom = opt("id", "action", "Shown text");
    let mut asked = spec("P4").unwrap().asked().unwrap();
    asked.options = vec![AskedOption {
        id: custom.id.into(),
        action: custom.action.into(),
        text: custom.text.into(),
    }];
    assert_eq!(asked.option("id").unwrap().action, "action");
    assert_eq!(
        asked.criteria(&["id".into()]),
        [("id".into(), "Shown text".into())]
    );
    asked.kind = Kind::Noul;
    assert!(!asked.asks_choice());
    asked.extra.push(Extra {
        question: "review".into(),
        instructions: "Choose a result".into(),
        kind: Kind::Choice,
    });
    assert!(asked.asks_choice());
}
