//! `tamma flow check` and `tamma flow engine` (#962 W0): the tooling Tam-ma/flows CI runs on
//! flow definitions before it deploys them. Pure local: no daemon, state root or network.

use serde_json::json;
use tamma_workflows::flow_tooling::{self, Against, Report};
use tamma_workflows::shared_flows::ENGINE_API_VERSION;

use crate::cli::FlowAction;
use crate::commands::Outcome;
use crate::exit::{CliError, Exit};

pub fn run(action: &FlowAction) -> Result<Outcome, CliError> {
    match action {
        FlowAction::Engine => Ok(engine()),
        FlowAction::Check { folders, against } => {
            let against = against
                .iter()
                .map(|path| {
                    if path.is_dir() {
                        Ok(Against::Folder(path.clone()))
                    } else if path.is_file() {
                        Ok(Against::Index(path.clone()))
                    } else {
                        Err(CliError::usage(format!(
                            "--against {} is neither a folder nor an index file",
                            path.display()
                        )))
                    }
                })
                .collect::<Result<Vec<_>, _>>()?;
            let folders: Vec<&std::path::Path> = folders.iter().map(|p| p.as_path()).collect();
            let report = flow_tooling::check(&folders, &against)
                .map_err(|e| CliError::usage(e.to_string()))?;
            Ok(check_outcome(&report))
        }
    }
}

fn engine() -> Outcome {
    let catalog = flow_tooling::catalog();
    let actions = catalog["actions"]
        .as_array()
        .expect("the catalog lists its actions");
    let all = actions.len();
    let callable = actions.iter().filter(|a| a["callable"] == true).count();
    let body = json!({
        "engineApiVersion": ENGINE_API_VERSION,
        "definitionSchema": {
            "version": flow_tooling::DEFINITION_FORMAT,
            "file": flow_tooling::SCHEMA_FILE,
            "schema": flow_tooling::definition_schema(),
        },
        "catalog": catalog,
    });
    let human = format!(
        "engine {ENGINE_API_VERSION}, definition format {}, {all} actions, {callable} of them callable from a flow",
        flow_tooling::DEFINITION_FORMAT,
    );
    Outcome::ok("flow.engine", body, human)
}

/// Exit 0 with no findings, 1 with any.
pub fn check_outcome(report: &Report) -> Outcome {
    let mut human: Vec<String> = report
        .checked
        .iter()
        .map(|c| format!("checked {}@{} {}", c.id, c.version, c.sha256))
        .collect();
    for f in &report.findings {
        // `id@version`, `id`, or the stray file.
        let what: String = f
            .flow
            .iter()
            .cloned()
            .chain(f.version.iter().map(|v| format!("@{v}")))
            .chain(f.file.iter().cloned())
            .collect();
        let mut line = format!("{}: {what}", f.code);
        if let Some(at) = &f.at {
            line.push_str(&format!(" at {at}"));
        }
        if let Some(needs) = &f.needs {
            line.push_str(&format!(" needs {needs}"));
        }
        human.push(line);
    }
    human.push(format!(
        "{} checked, {} findings",
        report.checked.len(),
        report.findings.len()
    ));
    let exit = if report.findings.is_empty() {
        Exit::Ok
    } else {
        Exit::Internal
    };
    let body = json!({"checked": report.checked, "findings": report.findings});
    Outcome::with_exit("flow.check", body, human.join("\n"), exit)
}
