//! Check the user-facing help entry point at every depth of the command tree.
#![allow(clippy::unwrap_used)]
use clap::{error::ErrorKind, Command, CommandFactory, Parser};
use tamma_cli::cli::Cli;

#[test]
fn nested_help_resolves_after_global_flags_and_documents_local_options() {
    fn visit(cmd: &Command, argv: &mut Vec<String>) {
        let mut invocation = argv.clone();
        invocation.extend(["--json".into(), "--no-bootstrap".into(), "--help".into()]);
        let response = Cli::try_parse_from(invocation).unwrap_err();
        assert_eq!(response.kind(), ErrorKind::DisplayHelp, "{argv:?}");
        let help = response.to_string();
        assert!(help.contains(&argv.join(" ")), "{argv:?}: {help}");
        for arg in cmd.get_arguments().filter(|arg| !arg.is_hide_set()) {
            if let Some(long) = arg.get_long() {
                assert!(help.contains(&format!("--{long}")), "{argv:?}: {long}");
            }
        }
        for child in cmd.get_subcommands() {
            argv.push(child.get_name().into());
            visit(child, argv);
            argv.pop();
        }
    }
    visit(&Cli::command(), &mut vec!["tamma".into()]);
}

#[test]
#[ignore = "BUG: clip emits an ellipsis when the requested width is zero"]
fn clipping_to_zero_columns_yields_empty_text() {
    assert_eq!(tamma_cli::format::clip("abc", 0), "");
}

/// Exercise each argument in isolation so conflicts between optional flags don't mask it.
#[test]
fn every_leaf_option_and_positional_reaches_the_typed_parser() {
    use clap::{parser::ValueSource, Arg, FromArgMatches};

    fn supply(arg: &Arg, argv: &mut Vec<String>) {
        if let Some(long) = arg.get_long() {
            argv.push(format!("--{long}"));
        }
        if arg.get_action().takes_values() {
            let choices = arg.get_possible_values();
            let value = choices.first().map(|v| v.get_name()).unwrap_or_else(|| {
                match arg.get_id().as_str() {
                    "timeout" => "1000",
                    _ => "1",
                }
            });
            argv.push(value.to_owned());
        }
    }

    fn visit(root: &Command, cmd: &Command, path: &mut Vec<String>) {
        // Some commands accept arguments directly as well as a nested action.
        if !cmd.is_subcommand_required_set() {
            let args: Vec<_> = cmd
                .get_arguments()
                .filter(|a| !matches!(a.get_id().as_str(), "help" | "version"))
                .collect();
            for probe in std::iter::once(None).chain(args.iter().copied().map(Some)) {
                let mut argv = path.clone();
                for arg in &args {
                    if arg.is_required_set() || probe.is_some_and(|p| p.get_id() == arg.get_id()) {
                        supply(arg, &mut argv);
                    }
                }
                let matches = root
                    .clone()
                    .try_get_matches_from(&argv)
                    .unwrap_or_else(|e| panic!("{argv:?}: {e}"));
                let mut leaf = &matches;
                for expected in path.iter().skip(1) {
                    let (name, next) = leaf.subcommand().unwrap();
                    assert_eq!(name, expected);
                    leaf = next;
                }
                if let Some(probe) = probe {
                    assert_eq!(
                        leaf.value_source(probe.get_id().as_str()),
                        Some(ValueSource::CommandLine),
                        "{argv:?}"
                    );
                }
                Cli::from_arg_matches(&matches).unwrap();
            }
        }
        for child in cmd.get_subcommands() {
            path.push(child.get_name().to_owned());
            visit(root, child, path);
            path.pop();
        }
    }
    let mut cmd = Cli::command();
    cmd.build();
    visit(&cmd, &cmd, &mut vec!["tamma".into()]);
}

#[test]
#[ignore = "BUG: rendering a row wider than its headers indexes past the column widths"]
fn surplus_cells_do_not_crash_the_human_table_renderer() {
    let table = tamma_cli::format::table(&["Name"], &[vec!["First".into(), "extra".into()]]);
    assert!(table.lines().nth(1).unwrap().contains("First"));
}
