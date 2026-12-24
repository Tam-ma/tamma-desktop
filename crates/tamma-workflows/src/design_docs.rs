//! The design flow's repository files: the accepted system design, NFRs, component designs
//! and (when the epic touches the interface) interface design, rendered as Markdown under
//! `<design>/<epic>/` and committed by the shared docs step ([`crate::spec_docs`]).
//!
//! * `system-design.md`: the context, the options considered, the decision, and links to the
//!   components and the NFRs;
//! * `nfr.md`: every requirement with its measurable target and how it is measured;
//! * `ux-design.md`: the interface design, when there is one;
//! * `components/<component>.md`: one per component (responsibility, interfaces, data,
//!   dependencies), linking back to the stories and NFRs it serves.
//!
//! `<design>` follows the project like the spec's folders do ([`crate::spec_docs::layout`]).

use std::path::{Component, Path};

use serde_json::Value;

use crate::spec_docs::{bullets, one_line, str_of, DocsCommit, DocsLayout, TRAILER};

/// The stage that writes the design files.
pub const STAGE_ID: &str = "design_docs";
/// Emitted once the design files are committed.
pub const WRITTEN_EVENT: &str = "WORKFLOW.DESIGN_DOCS.WRITTEN";

/// The accepted documents the design files are made of.
pub(crate) struct Accepted {
    pub epic: Value,
    pub stories: Value,
    pub system: Value,
    pub nfr: Value,
    pub components: Value,
    pub ux: Option<Value>,
}

fn list<'a>(v: &'a Value, key: &str) -> Vec<&'a Value> {
    v[key].as_array().into_iter().flatten().collect()
}

fn strs<'a>(v: &'a Value, key: &str) -> Vec<&'a str> {
    v[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

/// A table cell: one line, with `|` escaped.
fn cell(text: &str) -> String {
    one_line(text).replace('|', "\\|")
}

/// The anchor of an NFR in `nfr.md` (`NFR-1` → `nfr-1`).
fn anchor(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
}

/// The relative link from folder `from` to file `to` (both repository-relative).
fn relative(from: &str, to: &str) -> String {
    let parts = |p: &str| -> Vec<String> {
        Path::new(p)
            .components()
            .filter_map(|c| match c {
                Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect()
    };
    let (from, to) = (parts(from), parts(to));
    let common = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let mut out = "../".repeat(from.len() - common);
    out.push_str(&to[common..].join("/"));
    out
}

/// "metric <= 5 s": a requirement's measurable target.
fn target(r: &Value) -> String {
    let number = r["target"].to_string();
    let unit = str_of(r, "unit").trim();
    let value = if unit.is_empty() {
        number
    } else {
        format!("{number} {unit}")
    };
    format!(
        "{} {} {value}",
        one_line(str_of(r, "metric")),
        str_of(r, "comparator")
    )
}

fn system_design(a: &Accepted, components: &[(String, String, String)], has_ux: bool) -> String {
    let d = &a.system;
    let mut out = format!(
        "# System design: {}\n\n## Context\n\n{}\n\n## Options considered\n",
        one_line(str_of(&a.epic, "title")),
        str_of(d, "context").trim()
    );
    for alt in list(d, "alternatives") {
        out.push_str(&format!(
            "\n### {} ({})\n\n{}\n",
            one_line(str_of(alt, "title")),
            one_line(str_of(alt, "id")),
            str_of(alt, "description").trim()
        ));
        for (label, key) in [("Pros", "pros"), ("Cons", "cons")] {
            if !alt["tradeoffs"][key]
                .as_array()
                .is_none_or(|x| x.is_empty())
            {
                out.push_str(&format!("\n**{label}**\n\n"));
                bullets(&mut out, &alt["tradeoffs"][key]);
            }
        }
    }
    let chosen = str_of(&d["recommendation"], "alternativeId");
    let title = list(d, "alternatives")
        .into_iter()
        .find(|x| str_of(x, "id") == chosen)
        .map_or_else(|| chosen.to_owned(), |x| one_line(str_of(x, "title")));
    out.push_str(&format!(
        "\n## Decision\n\n**{title}**. {}\n\n## Components\n\n",
        str_of(&d["recommendation"], "rationale").trim()
    ));
    for (name, file, responsibility) in components {
        out.push_str(&format!(
            "- [{name}](components/{file}): {responsibility}\n"
        ));
    }
    out.push_str("\n## Non-functional requirements\n\nSee [nfr.md](nfr.md).\n");
    if has_ux {
        out.push_str("\n## Interface design\n\nSee [ux-design.md](ux-design.md).\n");
    }
    out
}

fn nfr(a: &Accepted, dir: &str, story_links: &[(String, String, String)]) -> String {
    let mut out = format!(
        "# Non-functional requirements: {}\n\nEvery requirement has a measurable target.\n\n| ID | Category | Requirement | Target | Measured by | Stories |\n|---|---|---|---|---|---|\n",
        one_line(str_of(&a.epic, "title"))
    );
    let stories_of = |r: &Value| -> String {
        strs(r, "storyIds")
            .into_iter()
            .map(
                |id| match story_links.iter().find(|(sid, _, _)| sid == id) {
                    Some((_, _, path)) => format!("[{id}]({})", relative(dir, path)),
                    None => cell(id),
                },
            )
            .collect::<Vec<_>>()
            .join(", ")
    };
    let reqs = list(&a.nfr, "requirements");
    for r in &reqs {
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} |\n",
            cell(str_of(r, "id")),
            cell(str_of(r, "category")),
            cell(str_of(r, "statement")),
            cell(&target(r)),
            cell(str_of(r, "measurement")),
            stories_of(r)
        ));
    }
    out.push_str("\n## Details\n");
    for r in &reqs {
        let id = str_of(r, "id");
        out.push_str(&format!(
            "\n<a id=\"{}\"></a>\n### {}: {}\n\n- **Target:** {}\n- **Measured by:** {}\n",
            anchor(id),
            one_line(id),
            one_line(str_of(r, "statement")),
            target(r),
            one_line(str_of(r, "measurement"))
        ));
    }
    out
}

fn ux_design(a: &Accepted, ux: &Value) -> String {
    let mut out = format!(
        "# Interface design: {}\n\n## Design system\n\n{}\n",
        one_line(str_of(&a.epic, "title")),
        one_line(str_of(&ux["designSystem"], "summary"))
    );
    out.push_str("\n## Screens\n");
    for screen in list(ux, "screens") {
        out.push_str(&format!(
            "\n### {}\n\n{}\n",
            one_line(str_of(screen, "name")),
            one_line(str_of(screen, "purpose"))
        ));
        for (label, key) in [("Layout", "layout"), ("Copy", "copy")] {
            let text = str_of(screen, key);
            if !text.is_empty() {
                out.push_str(&format!("\n- **{label}:** {}\n", one_line(text)));
            }
        }
    }
    let access = &ux["accessibility"];
    out.push_str(&format!(
        "\n## Accessibility\n\n- **Contrast:** {}\n- **Focus order:** {}\n- **Keyboard:** {}\n",
        one_line(str_of(access, "contrast")),
        one_line(str_of(access, "focusOrder")),
        one_line(str_of(access, "keyboard"))
    ));
    out.push_str("\n## Responsive\n\n");
    for b in list(&ux["responsive"], "breakpoints") {
        out.push_str(&format!(
            "- **{}** ({}): {}\n",
            one_line(str_of(b, "name")),
            one_line(str_of(b, "range")),
            one_line(str_of(b, "layout"))
        ));
    }
    out.push_str("\n## Avoid\n\n");
    bullets(&mut out, &ux["avoid"]);
    out.push_str("\n## Checks\n\n");
    for c in list(ux, "checkableItems") {
        out.push_str(&format!(
            "- **{}** ({}): {}\n",
            one_line(str_of(c, "id")),
            one_line(str_of(c, "section")),
            one_line(str_of(c, "expectation"))
        ));
    }
    out
}

fn component(
    c: &Value,
    folder: &str,
    names: &[(String, String, String)],
    story_links: &[(String, String, String)],
    nfrs: &[&Value],
) -> String {
    let mut out = format!(
        "# {}\n\nComponent {} of the [system design](../system-design.md).\n\n## Responsibility\n\n{}\n\n## Interfaces\n\n| Name | Kind | Description |\n|---|---|---|\n",
        one_line(str_of(c, "name")),
        one_line(str_of(c, "id")),
        str_of(c, "responsibility").trim()
    );
    for i in list(c, "interfaces") {
        out.push_str(&format!(
            "| {} | {} | {} |\n",
            cell(str_of(i, "name")),
            cell(str_of(i, "kind")),
            cell(str_of(i, "description"))
        ));
    }
    out.push_str("\n## Data\n\n");
    let data = list(c, "data");
    if data.is_empty() {
        out.push_str("- Owns no data.\n");
    }
    for d in data {
        out.push_str(&format!(
            "- **{}:** {}\n",
            one_line(str_of(d, "name")),
            one_line(str_of(d, "description"))
        ));
    }
    out.push_str("\n## Dependencies\n\n");
    let deps = strs(c, "dependsOn");
    let external = strs(c, "externalDependencies");
    if deps.is_empty() && external.is_empty() {
        out.push_str("- None.\n");
    }
    for id in deps {
        match names.iter().find(|(cid, _, _)| cid == id) {
            Some((_, name, file)) => out.push_str(&format!("- [{name}]({file})\n")),
            None => out.push_str(&format!("- {}\n", one_line(id))),
        }
    }
    for e in external {
        out.push_str(&format!("- {} (external)\n", one_line(e)));
    }
    let stories = strs(c, "storyIds");
    if !stories.is_empty() {
        out.push_str("\n## Stories\n\n");
        for id in stories {
            match story_links.iter().find(|(sid, _, _)| sid == id) {
                Some((_, title, path)) => {
                    out.push_str(&format!("- [{id}: {title}]({})\n", relative(folder, path)))
                }
                None => out.push_str(&format!("- {}\n", one_line(id))),
            }
        }
    }
    let ids = strs(c, "nfrIds");
    if !ids.is_empty() {
        out.push_str("\n## Non-functional requirements\n\n");
        for id in ids {
            let statement = nfrs
                .iter()
                .find(|r| str_of(r, "id") == id)
                .map(|r| one_line(str_of(r, "statement")))
                .unwrap_or_default();
            out.push_str(&format!(
                "- [{}](../nfr.md#{}): {statement}\n",
                one_line(id),
                anchor(id)
            ));
        }
    }
    out
}

/// Every file the design flow writes, as (repository-relative path, content).
pub(crate) fn files(layout: &DocsLayout, a: &Accepted) -> Vec<(String, String)> {
    let dir = format!("{}/{}", layout.design, str_of(&a.epic, "slug"));
    let folder = format!("{dir}/components");
    // (story id, title, path): where the spec flow put each story's file.
    let story_links: Vec<(String, String, String)> =
        crate::spec_docs::files(layout, &a.epic, &a.stories)
            .into_iter()
            .skip(1)
            .zip(list(&a.stories, "stories"))
            .map(|((path, _), s)| {
                (
                    str_of(s, "id").to_owned(),
                    one_line(str_of(s, "title")),
                    path,
                )
            })
            .collect();
    let comps = list(&a.components, "components");
    // (id, name, file name) of each component.
    let names: Vec<(String, String, String)> = comps
        .iter()
        .map(|c| {
            (
                str_of(c, "id").to_owned(),
                one_line(str_of(c, "name")),
                format!("{}.md", str_of(c, "slug")),
            )
        })
        .collect();
    let index: Vec<(String, String, String)> = comps
        .iter()
        .zip(&names)
        .map(|(c, (_, name, file))| {
            (
                name.clone(),
                file.clone(),
                one_line(str_of(c, "responsibility")),
            )
        })
        .collect();
    let nfrs = list(&a.nfr, "requirements");
    let mut out = vec![
        (
            format!("{dir}/system-design.md"),
            system_design(a, &index, a.ux.is_some()),
        ),
        (format!("{dir}/nfr.md"), nfr(a, &dir, &story_links)),
    ];
    if let Some(ux) = &a.ux {
        out.push((format!("{dir}/ux-design.md"), ux_design(a, ux)));
    }
    for (c, (_, _, file)) in comps.iter().zip(&names) {
        out.push((
            format!("{folder}/{file}"),
            component(c, &folder, &names, &story_links, &nfrs),
        ));
    }
    out
}

/// The design step's commit.
pub(crate) fn commit(layout: &DocsLayout, a: &Accepted) -> DocsCommit {
    let files = files(layout, a);
    let count = list(&a.components, "components").len();
    let message = format!(
        "docs: design for {}\n\nThe system design, the measurable NFRs{} and {count} component design{}, as accepted.\n\n{TRAILER}\n",
        one_line(str_of(&a.epic, "title")),
        if a.ux.is_some() { ", the interface design" } else { "" },
        if count == 1 { "" } else { "s" },
    );
    DocsCommit {
        files,
        message,
        event: WRITTEN_EVENT,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::documents::{examples::valid_example, DocumentTypeKey as K};

    fn accepted(ux: Option<Value>) -> Accepted {
        Accepted {
            epic: valid_example(K::Epic),
            stories: valid_example(K::Stories),
            system: valid_example(K::Design),
            nfr: valid_example(K::Nfr),
            components: valid_example(K::Components),
            ux,
        }
    }

    fn layout() -> DocsLayout {
        DocsLayout {
            epics: "docs/epics".into(),
            stories: "docs/stories".into(),
            design: "docs/design".into(),
        }
    }

    #[test]
    fn relative_links_climb_to_the_common_folder() {
        assert_eq!(
            relative("docs/design/x/components", "docs/stories/x-1-a.md"),
            "../../../stories/x-1-a.md"
        );
        assert_eq!(relative("docs/design/x", "docs/design/x/nfr.md"), "nfr.md");
        assert_eq!(relative("a/b", "c.md"), "../../c.md");
    }

    #[test]
    fn the_design_files_are_named_by_the_epic_and_each_component() {
        let out = files(&layout(), &accepted(None));
        let paths: Vec<&str> = out.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(
            paths,
            [
                "docs/design/invoice-export/system-design.md",
                "docs/design/invoice-export/nfr.md",
                "docs/design/invoice-export/components/invoice-exporter.md",
                "docs/design/invoice-export/components/export-guard.md",
            ]
        );
        let system = &out[0].1;
        assert!(system.contains("## Decision"), "{system}");
        assert!(
            system.contains("[Invoice exporter](components/invoice-exporter.md)"),
            "{system}"
        );
        assert!(!system.contains("ux-design.md"), "{system}");
        let nfr = &out[1].1;
        assert!(nfr.contains("| NFR-2 | security |"), "{nfr}");
        assert!(nfr.contains("= 100 %"), "{nfr}");
        assert!(nfr.contains("<a id=\"nfr-1\"></a>"), "{nfr}");
        assert!(
            nfr.contains("[S1](../../stories/invoice-export-1-export-csv.md)"),
            "{nfr}"
        );
        let guard = &out[3].1;
        assert!(guard.contains("- Owns no data."), "{guard}");
        assert!(guard.contains("- None."), "{guard}");
        let message = commit(&layout(), &accepted(None)).message;
        assert!(message.starts_with("docs: design for Invoice export\n"));
        assert!(message.contains("2 component designs"), "{message}");
    }

    #[test]
    fn an_interface_design_gets_its_own_file_and_a_link() {
        let ux = json!({
            "designSystem": {"summary": "Reuse the accent."},
            "screens": [{"name": "Export", "purpose": "Pick dates.", "layout": "One column."}],
            "accessibility": {"contrast": "AA", "focusOrder": "Top down", "keyboard": "Tab"},
            "responsive": {"breakpoints": [{"name": "compact", "range": "< 720px", "layout": "Stack."}]},
            "avoid": ["Purple gradients"],
            "checkableItems": [{"id": "c1", "section": "layout", "expectation": "One column."}]
        });
        let out = files(&layout(), &accepted(Some(ux)));
        assert_eq!(out[2].0, "docs/design/invoice-export/ux-design.md");
        assert!(out[2].1.contains("### Export"), "{}", out[2].1);
        assert!(out[0].1.contains("[ux-design.md](ux-design.md)"));
    }

    use serde_json::json;
}
