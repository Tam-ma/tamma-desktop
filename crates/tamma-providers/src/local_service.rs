//! End-to-end local-service classifier bridging [`crate::run_ports::ListenerProbe`] with the
//! built-in risky-service table in `tamma-decide` (`risky_services`) and producing closed-code
//! [`NetTargetEvent`] telemetry.
//!
//! All tests use [`crate::run_ports::FakeProbe`] and need no Docker or live network sockets.

use std::net::IpAddr;
use std::path::{Path, PathBuf};

use tamma_decide::matrix::local_hosts::{
    analyze_curl, analyze_wget, HttpCommandAnalysis, ParsedUrlTarget, RequestMethodKind,
    TargetFamily, UrlHostClass,
};
use tamma_decide::matrix::risky_services::{
    classify_tcp_listener, classify_unidentified_port, classify_unix_socket, ListenerFacts,
    LocalServiceClass, NetTargetEvent, PortClass, TammaEndpoints,
};
use tamma_decide::matrix::{
    classify_call_with_map, shell_part_argvs, shipped_matrix, strip_shell_wrappers, Classification,
    CommandMap, MatchContext, RunListenerTarget, ShippedLevels, ToolCall,
};

use crate::run_ports::{
    descends_from_anchor, listeners_for_target, path_inside, IdentBackend, IdentResult,
    ListenerProbe, ProbeSnapshot, ProcStartTime, ProcessAnchor, TargetAddr, NATIVE_PROBE_BUDGET,
};

/// Local context needed to classify every qualifying listener on a loopback or Unix-socket target.
#[derive(Debug, Clone)]
pub struct ServiceCheckContext<'a> {
    pub run_root: &'a Path,
    /// Effective working directory of the shell command (used to resolve relative `--unix-socket`
    /// paths; falls back to `run_root` when `None`).
    pub cwd: Option<&'a Path>,
    pub project_root: Option<&'a Path>,
    pub project_worktrees: &'a [PathBuf],
    pub scratch_root: Option<&'a Path>,
    pub home_dir: Option<&'a Path>,
    /// Anchor (PID + start time) of the run's agent process (recorded at spawn).
    pub agent_anchor: Option<ProcessAnchor>,
    /// Anchor (PID + start time) of `tammad` itself (so project servers descending from `tammad`
    /// are excluded).
    pub daemon_anchor: ProcessAnchor,
    /// When the run started, in the same monotonic unit as the probe's `ProcStartTime`.
    /// Defaults to `agent_anchor.start_time` when omitted.
    pub run_started_at: Option<ProcStartTime>,
    /// Current user's UID for the project-server same-UID check.
    pub current_uid: Option<u32>,
    /// Tamma's own in-memory runtime ports and `state_root`.
    pub tamma_endpoints: &'a TammaEndpoints,
    /// Ports a server the command itself starts listens on ([`ports_the_line_serves`]).
    pub line_ports: &'a [u16],
}

/// The ports a project server this command surely starts in the background, before its first
/// request, listens on (`PORT=3917 node src/server.js & … curl …`): see
/// [`tamma_decide::matrix::ports_served_in_background`]. A server after a condition (`false &&
/// …`), one run for its version or help, one in the foreground, or one after the request
/// serves nothing. A loopback request to such a port that nothing listens on now can only reach
/// that server (see [`classify_loopback_url`]).
pub fn ports_the_line_serves(command: &str) -> Vec<u16> {
    tamma_decide::matrix::ports_served_in_background(command)
}

/// Whether nothing is bound to TCP `port` on any local address right now, checked live (never
/// from the cached listener snapshot): a socket of this process binds the IPv4 and IPv6
/// wildcard addresses without `SO_REUSEADDR`, which fails while any socket holds the port, a
/// listener of another user or of root included (which a process listing may not see).
/// Windows lets a wildcard bind share the port with a socket bound to one address
/// (`127.0.0.1:port`), so the loopback addresses a local request reaches are bound too.
/// `false` whenever that cannot be shown; an IPv6 stack that is not there holds nothing.
pub(crate) fn port_unbound_now(port: u16) -> bool {
    use socket2::{Domain, Socket, Type};
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
    let free = |domain: Domain, addr: SocketAddr| -> Option<bool> {
        let socket = match Socket::new(domain, Type::STREAM, None) {
            Ok(s) => s,
            Err(_) if domain == Domain::IPV6 => return None,
            Err(_) => return Some(false),
        };
        if socket.set_reuse_address(false).is_err() {
            return Some(false);
        }
        if domain == Domain::IPV6 && socket.set_only_v6(true).is_err() {
            return Some(false);
        }
        match socket.bind(&addr.into()) {
            Ok(()) => Some(true),
            Err(e)
                if domain == Domain::IPV6 && e.kind() == std::io::ErrorKind::AddrNotAvailable =>
            {
                None
            }
            Err(_) => Some(false),
        }
    };
    let v4 = [Ipv4Addr::UNSPECIFIED, Ipv4Addr::LOCALHOST]
        .into_iter()
        .all(|ip| free(Domain::IPV4, SocketAddr::from((ip, port))) == Some(true));
    let v6 = [Ipv6Addr::UNSPECIFIED, Ipv6Addr::LOCALHOST]
        .into_iter()
        .all(|ip| free(Domain::IPV6, SocketAddr::from((ip, port))) != Some(false));
    v4 && v6
}

/// Output of inspecting one or more `curl`/`wget` parts in a shell command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalServiceInspection {
    /// Strictest `local.service` fact across all loopback/unix targets (`None` if only non-local).
    pub local_service: Option<LocalServiceClass>,
    /// Exact loopback `(address / family, port)` targets positively classified as `LocalServiceClass::Run`.
    pub run_owned_targets: Vec<RunListenerTarget>,
    /// Per-target `local.service` mapping keyed by exact `(address / family, port)` so lowering
    /// tiers (`run`, `project`, `other`) stay scoped strictly to their verified target URLs.
    pub target_services: Vec<(RunListenerTarget, LocalServiceClass)>,
    /// Closed-code event metadata for the strictest target (never URLs, hosts, ports, PIDs, paths).
    pub net_target: NetTargetEvent,
}

impl LocalServiceInspection {
    /// Applies per-target service classifications, exact run listeners, and closed-code
    /// `net_target` metadata to `ctx`. Never leaks a script-wide lowering fact (`run`, `project`,
    /// `other`) across shell segments.
    pub fn apply_to_context(self, mut ctx: MatchContext) -> MatchContext {
        if !self.target_services.is_empty() {
            ctx = ctx.with_local_service_targets(self.target_services);
            // Only propagate raising tiers as a blanket fact; lowering tiers are resolved per-URL.
            if let Some(svc) = self.local_service {
                if matches!(
                    svc,
                    LocalServiceClass::Unidentified
                        | LocalServiceClass::Risky
                        | LocalServiceClass::Control
                        | LocalServiceClass::Tamma
                ) {
                    ctx = ctx.with_fact("local.service", svc.as_fact_str());
                }
            }
        } else if let Some(svc) = self.local_service {
            ctx = ctx.with_fact("local.service", svc.as_fact_str());
        }
        if !self.run_owned_targets.is_empty() {
            ctx = ctx.with_run_listeners(self.run_owned_targets);
        }
        ctx.with_net_target(self.net_target)
    }
}

/// Returns the current effective UID on Unix (`None` on non-Unix).
pub fn current_effective_uid() -> Option<u32> {
    #[cfg(unix)]
    {
        Some(nix::unistd::Uid::effective().as_raw())
    }
    #[cfg(not(unix))]
    {
        None
    }
}

fn run_target_for_url(u: &ParsedUrlTarget) -> Option<RunListenerTarget> {
    let port = u.port?;
    if !u.canonical_loopback {
        return None;
    }
    match u.literal_ip {
        Some(IpAddr::V4(v4)) => Some(RunListenerTarget::V4(v4, port)),
        Some(IpAddr::V6(v6)) => Some(RunListenerTarget::V6(v6, port)),
        None if u.host.eq_ignore_ascii_case("localhost") => {
            Some(RunListenerTarget::Localhost(port))
        }
        None => None,
    }
}

fn target_addr_for_url(u: &ParsedUrlTarget) -> TargetAddr {
    match u.literal_ip {
        Some(IpAddr::V4(v4)) => TargetAddr::V4(v4),
        Some(IpAddr::V6(v6)) => TargetAddr::V6(v6),
        None => TargetAddr::Localhost,
    }
}

fn cwd_in_project_or_worktree(
    cwd: &Path,
    project_root: Option<&Path>,
    worktrees: &[PathBuf],
) -> bool {
    if let Some(pr) = project_root {
        if path_inside(cwd, pr, None) {
            return true;
        }
    }
    worktrees.iter().any(|wt| path_inside(cwd, wt, None))
}

fn classify_loopback_url(
    probe: &dyn ListenerProbe,
    snapshot: &ProbeSnapshot,
    url: &ParsedUrlTarget,
    ctx: &ServiceCheckContext<'_>,
    one_plain_read: bool,
) -> (
    LocalServiceClass,
    Option<&'static str>,
    IdentBackend,
    IdentResult,
) {
    let Some(port) = url.port else {
        return (
            LocalServiceClass::Unidentified,
            None,
            snapshot.backend,
            IdentResult::Error,
        );
    };

    let lookup = listeners_for_target(snapshot, target_addr_for_url(url), port);
    if lookup.result != IdentResult::Ok || lookup.listeners.is_empty() {
        let (svc, kind) = classify_unidentified_port(port, ctx.tamma_endpoints);
        // Nothing listens on the port yet and the command itself starts a server there: the
        // request can only reach that server, the run's own. A Tamma, control or risky port
        // keeps its class.
        // The snapshot may be a second old, and on macOS it does not see another user's
        // listener (`libproc` is refused for it and reports none): the port must be free now,
        // checked live.
        let own_server = matches!(lookup.result, IdentResult::Ok | IdentResult::NoListener)
            && lookup.listeners.is_empty()
            && svc == LocalServiceClass::Unidentified
            && ctx.line_ports.contains(&port)
            && probe.port_unbound_now(port);
        if own_server {
            return (LocalServiceClass::Run, None, lookup.backend, lookup.result);
        }
        // Nothing listens on the port, checked live: the request is refused and reaches no
        // service (gridcalc v0.1.54 ask 25, `curl localhost:3187` after the run's own server
        // stopped). Same live check, same Tamma, control and risky exceptions as above. Only a
        // single read (a GET or HEAD with no body, no retry, no wait before or around it): a
        // write, or a request that waits for a server to come up, may reach one that binds the
        // port after the check. On Windows a socket bound with `SO_REUSEADDR` can share a port
        // our bind finds free, so the check proves nothing there.
        let nothing_there = one_plain_read
            && !cfg!(windows)
            && matches!(lookup.result, IdentResult::Ok | IdentResult::NoListener)
            && lookup.listeners.is_empty()
            && svc == LocalServiceClass::Unidentified
            && probe.port_unbound_now(port);
        if nothing_there {
            return (LocalServiceClass::Run, None, lookup.backend, lookup.result);
        }
        return (svc, kind, lookup.backend, lookup.result);
    }

    let run_start = ctx
        .run_started_at
        .or_else(|| ctx.agent_anchor.and_then(|a| a.start_time));
    let mut worst_svc: Option<LocalServiceClass> = None;
    let mut worst_kind: Option<&'static str> = None;

    for rec in &lookup.listeners {
        let (svc, kind) = match &rec.process {
            None => classify_unidentified_port(port, ctx.tamma_endpoints),
            Some(p) => {
                let exe_name = p
                    .exe
                    .as_deref()
                    .and_then(|e| e.file_name())
                    .and_then(|n| n.to_str());
                let descends_agent = ctx.agent_anchor.is_some_and(|a| {
                    descends_from_anchor(rec.pid, a, snapshot, probe, NATIVE_PROBE_BUDGET)
                });
                let descends_daemon = descends_from_anchor(
                    rec.pid,
                    ctx.daemon_anchor,
                    snapshot,
                    probe,
                    NATIVE_PROBE_BUDGET,
                );
                let (started_after_run, started_before_run) = match (run_start, p.start_time) {
                    (Some(rs), Some(ls)) => (Some(ls >= rs), Some(ls < rs)),
                    _ => (None, None),
                };
                let same_uid = match (ctx.current_uid, p.uid) {
                    (Some(me), Some(u)) => Some(me == u),
                    _ => None,
                };
                let cwd_in_run = p
                    .cwd
                    .as_deref()
                    .is_some_and(|c| path_inside(c, ctx.run_root, ctx.scratch_root));
                let cwd_in_proj = p.cwd.as_deref().is_some_and(|c| {
                    cwd_in_project_or_worktree(c, ctx.project_root, ctx.project_worktrees)
                });

                let facts = ListenerFacts {
                    port,
                    exe_name,
                    descends_from_agent: descends_agent,
                    descends_from_daemon: descends_daemon,
                    started_after_run,
                    started_before_run,
                    same_uid,
                    cwd_in_run_or_scratch: cwd_in_run,
                    cwd_in_project_or_worktree: cwd_in_proj,
                };
                classify_tcp_listener(&facts, ctx.tamma_endpoints)
            }
        };

        let should_take = match worst_svc {
            None => true,
            Some(cur) => {
                svc.strictness_rank() > cur.strictness_rank()
                    || (svc == cur && worst_kind.is_none() && kind.is_some())
            }
        };
        if should_take {
            worst_svc = Some(svc);
            worst_kind = kind;
        }
    }

    (
        worst_svc.unwrap_or(LocalServiceClass::Unidentified),
        worst_kind,
        lookup.backend,
        lookup.result,
    )
}

/// Inspects one parsed `curl` or `wget` command against `probe`/`snapshot` and returns the
/// `local.service` classification, run-owned ports, and closed-code [`NetTargetEvent`].
///
/// `line_may_wait`: the shell line may wait or retry around the request ([`line_may_wait`]).
pub fn inspect_http_analysis(
    probe: &dyn ListenerProbe,
    snapshot: &ProbeSnapshot,
    analysis: &HttpCommandAnalysis,
    ctx: &ServiceCheckContext<'_>,
    line_may_wait: bool,
) -> Option<LocalServiceInspection> {
    let one_plain_read =
        analysis.method == RequestMethodKind::Read && !analysis.unclassifiable && !line_may_wait;
    if analysis.urls.is_empty() && analysis.unix_socket.is_none() {
        return None;
    }

    if let Some(ref sock) = analysis.unix_socket {
        let (svc, kind) = classify_unix_socket(
            &sock.path,
            sock.is_abstract,
            ctx.cwd,
            Some(ctx.run_root),
            ctx.scratch_root,
            ctx.home_dir,
            ctx.tamma_endpoints,
            // Run-owned socket requires explicit ownership verification; lexical/canonical
            // containment alone is checked inside `classify_unix_socket` only when verified.
            false,
        );
        return Some(LocalServiceInspection {
            local_service: Some(svc),
            run_owned_targets: Vec::new(),
            target_services: Vec::new(),
            net_target: NetTargetEvent {
                class: UrlHostClass::Unix.as_fact_str().to_owned(),
                kind: kind.map(str::to_owned),
                method: analysis.method.as_str().to_owned(),
                ident: IdentBackend::None.as_str().to_owned(),
                ident_result: IdentResult::Ok.as_str().to_owned(),
                family: TargetFamily::Unix.as_str().to_owned(),
                port_class: None,
            },
        });
    }

    let mut worst_host: Option<UrlHostClass> = None;
    let mut worst_svc: Option<LocalServiceClass> = None;
    let mut worst_kind: Option<&'static str> = None;
    let mut worst_backend = IdentBackend::None;
    let mut worst_result = IdentResult::Ok;
    let mut worst_family = TargetFamily::Both;
    let mut worst_port_class: Option<PortClass> = None;
    let mut run_owned_targets = Vec::new();
    let mut target_services: Vec<(RunListenerTarget, LocalServiceClass)> = Vec::new();

    for url in &analysis.urls {
        let (svc_opt, kind_opt, backend, result) = if url.host_class == UrlHostClass::Loopback {
            let (svc, kind, b, r) =
                classify_loopback_url(probe, snapshot, url, ctx, one_plain_read);
            if let Some(target) = run_target_for_url(url) {
                if let Some((_, existing)) = target_services.iter_mut().find(|(t, _)| *t == target)
                {
                    *existing = existing.stricter(svc);
                } else {
                    target_services.push((target, svc));
                }
                if svc == LocalServiceClass::Run && !run_owned_targets.contains(&target) {
                    run_owned_targets.push(target);
                }
            }
            (Some(svc), kind, b, r)
        } else {
            (None, None, IdentBackend::None, IdentResult::Ok)
        };

        let host_rank = url.host_class.strictness_rank();
        let cur_host_rank = worst_host.map_or(0, UrlHostClass::strictness_rank);
        let svc_rank = svc_opt.map_or(0, LocalServiceClass::strictness_rank);
        let cur_svc_rank = worst_svc.map_or(0, LocalServiceClass::strictness_rank);

        let take_event = worst_host.is_none()
            || host_rank > cur_host_rank
            || (host_rank == cur_host_rank && svc_rank > cur_svc_rank)
            || (host_rank == cur_host_rank
                && svc_rank == cur_svc_rank
                && worst_kind.is_none()
                && kind_opt.is_some());

        if let Some(s) = svc_opt {
            worst_svc = Some(match worst_svc {
                Some(cur) => cur.stricter(s),
                None => s,
            });
        }
        if worst_host.is_none_or(|cur| host_rank > cur.strictness_rank()) {
            worst_host = Some(url.host_class);
        }
        if take_event {
            worst_kind = kind_opt;
            worst_backend = backend;
            worst_result = result;
            worst_family = url.family;
            worst_port_class = url.port.and_then(PortClass::from_port);
        }
    }

    let class = worst_host.unwrap_or(UrlHostClass::Unknown);
    Some(LocalServiceInspection {
        local_service: worst_svc,
        run_owned_targets,
        target_services,
        net_target: NetTargetEvent {
            class: class.as_fact_str().to_owned(),
            kind: worst_kind.map(str::to_owned),
            method: analysis.method.as_str().to_owned(),
            ident: worst_backend.as_str().to_owned(),
            ident_result: worst_result.as_str().to_owned(),
            family: worst_family.as_str().to_owned(),
            port_class: worst_port_class,
        },
    })
}

fn merge_inspection(
    combined: Option<LocalServiceInspection>,
    insp: LocalServiceInspection,
) -> LocalServiceInspection {
    match combined {
        None => insp,
        Some(mut prev) => {
            for t in insp.run_owned_targets {
                if !prev.run_owned_targets.contains(&t) {
                    prev.run_owned_targets.push(t);
                }
            }
            for (target, svc) in insp.target_services {
                if let Some((_, existing)) =
                    prev.target_services.iter_mut().find(|(t, _)| *t == target)
                {
                    *existing = existing.stricter(svc);
                } else {
                    prev.target_services.push((target, svc));
                }
            }
            let prev_svc_rank = prev
                .local_service
                .map_or(0, LocalServiceClass::strictness_rank);
            let next_svc_rank = insp
                .local_service
                .map_or(0, LocalServiceClass::strictness_rank);
            if let Some(s) = insp.local_service {
                prev.local_service = Some(match prev.local_service {
                    Some(cur) => cur.stricter(s),
                    None => s,
                });
            }
            if next_svc_rank > prev_svc_rank
                || (next_svc_rank == prev_svc_rank
                    && prev.net_target.kind.is_none()
                    && insp.net_target.kind.is_some())
            {
                prev.net_target = insp.net_target;
            }
            prev
        }
    }
}

fn inspect_shell_command_depth(
    probe: &dyn ListenerProbe,
    snapshot: &ProbeSnapshot,
    command: &str,
    ctx: &ServiceCheckContext<'_>,
    may_wait: bool,
    depth: u8,
) -> Option<LocalServiceInspection> {
    const MAX_NESTED_DEPTH: u8 = 4;
    // No turn here: the environment this process passes on, as the classifier read it before.
    let parts = shell_part_argvs(
        command,
        &tamma_decide::matrix::InheritedEnv::of_this_process(),
    )?;
    let mut combined: Option<LocalServiceInspection> = None;

    for argv in parts {
        // Reuse `tamma_decide::matrix::strip_shell_wrappers` directly so wrapper peeling
        // (including `exec -a name`, `exec -c -l --`, `env`, `sudo`, and arbitrary nesting depth)
        // stays 1:1 in sync with `matcher.rs`.
        let stripped = strip_shell_wrappers(argv);
        if let Some(raw0) = stripped.argv.first() {
            let cmd0 = raw0.rsplit(['/', '\\']).next().unwrap_or(raw0.as_str());
            let analysis = match cmd0 {
                "curl" => Some(analyze_curl(&stripped.argv, &stripped.env_assignments)),
                "wget" => Some(analyze_wget(&stripped.argv, &stripped.env_assignments)),
                _ => None,
            };
            if let Some(analysis) = analysis {
                if let Some(insp) = inspect_http_analysis(probe, snapshot, &analysis, ctx, may_wait)
                {
                    combined = Some(merge_inspection(combined, insp));
                }
            }
        }
        if depth < MAX_NESTED_DEPTH {
            for script in &stripped.nested_scripts {
                if let Some(insp) =
                    inspect_shell_command_depth(probe, snapshot, script, ctx, may_wait, depth + 1)
                {
                    combined = Some(merge_inspection(combined, insp));
                }
            }
        }
    }

    combined
}

/// Inspects every `curl`/`wget` command in a shell script string using `probe` + `snapshot`.
pub fn inspect_shell_command(
    probe: &dyn ListenerProbe,
    snapshot: &ProbeSnapshot,
    command: &str,
    ctx: &ServiceCheckContext<'_>,
) -> Option<LocalServiceInspection> {
    let may_wait = line_may_wait(command);
    inspect_shell_command_depth(probe, snapshot, command, ctx, may_wait, 0)
}

/// Whether a shell line may wait, loop or retry around a request: a `sleep`, `wait`, `watch`,
/// `timeout` or a loop, or a curl or wget retry option (wget's `-t N` also as `-t3` or in a
/// cluster such as `-qt3`). Read from its words, so a quoted mention counts too (it only keeps
/// a request from counting as one plain read).
fn line_may_wait(command: &str) -> bool {
    // A cluster of short options with `t` among its letters, its count attached or not.
    let short_tries = |w: &str| {
        w.strip_prefix('-')
            .filter(|f| !f.starts_with('-'))
            .is_some_and(|f| {
                let letters = f.trim_end_matches(|c: char| c.is_ascii_digit());
                !letters.is_empty()
                    && letters.bytes().all(|b| b.is_ascii_alphabetic())
                    && letters.contains('t')
            })
    };
    command
        .split(|c: char| {
            c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(' | ')' | '`' | '{' | '}')
        })
        .map(|w| w.trim_matches(|c| c == '\'' || c == '"' || c == '$'))
        .any(|w| {
            matches!(
                w,
                "sleep"
                    | "wait"
                    | "watch"
                    | "timeout"
                    | "gtimeout"
                    | "until"
                    | "while"
                    | "for"
                    | "do"
            ) || short_tries(w)
                || w.starts_with("--retry")
                || w.starts_with("--tries")
                || w.starts_with("--wait")
                || w.starts_with("--connect-timeout")
        })
}

/// Convenience helper for tests and callers: runs `inspect_shell_command` with an injected
/// [`ListenerProbe`], applies its facts and `net_target` to `base_ctx`, and classifies `command`
/// against the shipped v2 matrix and built-in command map.
pub fn classify_shell_with_probe(
    probe: &dyn ListenerProbe,
    command: &str,
    mut base_ctx: MatchContext,
    svc_ctx: &ServiceCheckContext<'_>,
) -> Classification {
    let snap = probe.snapshot(NATIVE_PROBE_BUDGET);
    if let Some(insp) = inspect_shell_command(probe, &snap, command, svc_ctx) {
        base_ctx = insp.apply_to_context(base_ctx);
    }
    classify_call_with_map(
        shipped_matrix(),
        &base_ctx,
        &ToolCall::Bash {
            command: command.to_owned(),
        },
        CommandMap::builtin_ref(),
        &ShippedLevels,
    )
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;
    use crate::run_ports::{FakeProbe, ProcessInfo};
    use tamma_decide::decision::{
        AbstractContext, ActionRef, ChoiceSet, DecisionKind, DecisionModule, DecisionRequest,
        LocalContext,
    };

    /// wget's retry count, however it is spelled, keeps a request from counting as one read;
    /// an option without `t`, or a word that is no option cluster, does not.
    #[test]
    fn a_retry_count_may_wait_however_spelled() {
        for line in [
            "wget -t 3 http://127.0.0.1:3000/",
            "wget -t3 http://127.0.0.1:3000/",
            "wget -qt3 http://127.0.0.1:3000/",
            "wget -qt 3 http://127.0.0.1:3000/",
            "wget --tries=3 http://127.0.0.1:3000/",
            "curl --retry 3 http://127.0.0.1:3000/",
            "sleep 1; curl -s http://127.0.0.1:3000/",
        ] {
            assert!(line_may_wait(line), "{line}");
        }
        for line in [
            "curl -s http://127.0.0.1:3000/",
            "curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:3000/",
            "wget -qO- http://127.0.0.1:3000/",
            "sort -t, -k2 out.txt; curl -s http://127.0.0.1:3000/",
        ] {
            assert!(!line_may_wait(line), "{line}");
        }
    }

    /// Ports of no known service that the end-to-end test's fake probe has no socket on (its live
    /// check finds them free) or holds with a socket its snapshot does not list.
    const NO_LISTENER_PORT: u16 = 4100;
    const OWN_SERVER_PORT: u16 = 4101;
    const UNSEEN_SOCKET_PORT: u16 = 4102;

    #[test]
    fn the_test_ports_are_of_no_known_service() {
        for port in [NO_LISTENER_PORT, OWN_SERVER_PORT, UNSEEN_SOCKET_PORT] {
            assert_eq!(
                classify_unidentified_port(port, &TammaEndpoints::default()).0,
                LocalServiceClass::Unidentified,
                "{port}"
            );
        }
    }

    /// The live check finds a port bound whichever local address a socket holds it on; an IPv6
    /// loopback socket is seen after both IPv4 binds succeed. Each socket is held through its
    /// check, so no other socket on the computer can change the answer.
    #[test]
    fn a_held_port_is_never_unbound_whichever_local_address_holds_it() {
        use crate::run_ports::{ListenerProbe, OsListenerProbe};
        for addr in ["127.0.0.1:0", "0.0.0.0:0", "[::1]:0", "[::]:0"] {
            // A host without IPv6 has no such socket to hold.
            let Ok(held) = std::net::TcpListener::bind(addr) else {
                assert!(addr.starts_with('['), "bind {addr}");
                continue;
            };
            let port = held.local_addr().unwrap().port();
            assert!(!port_unbound_now(port), "{addr}");
            assert!(!OsListenerProbe.port_unbound_now(port), "{addr}");
            drop(held);
        }
    }

    /// The fake probe answers the live check from its own table, never from the computer's
    /// sockets: a port is bound when one of its listeners or unseen sockets holds it.
    #[test]
    fn the_fake_probes_live_check_reads_its_own_listeners_and_unseen_sockets() {
        use crate::run_ports::ListenerProbe;
        let probe = FakeProbe::new(IdentBackend::Libproc)
            .with_listener(IpAddr::V4(Ipv4Addr::LOCALHOST), 3000, 200)
            .with_unseen_socket(UNSEEN_SOCKET_PORT);
        assert!(!probe.port_unbound_now(3000));
        assert!(!probe.port_unbound_now(UNSEEN_SOCKET_PORT));
        assert!(probe.port_unbound_now(NO_LISTENER_PORT));
        // A port this computer holds is still free to the fake.
        let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        assert!(probe.port_unbound_now(held.local_addr().unwrap().port()));
    }

    fn pinfo(pid: u32, ppid: u32, uid: u32, start: u64, exe: &str, cwd: &str) -> ProcessInfo {
        ProcessInfo {
            pid,
            ppid,
            uid: Some(uid),
            start_time: Some(ProcStartTime(start)),
            exe: Some(PathBuf::from(exe)),
            cwd: Some(PathBuf::from(cwd)),
        }
    }

    fn base_match_ctx() -> MatchContext {
        MatchContext::for_run("/home/dev/project/wt-1")
            .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
            .with_project_root("/home/dev/project")
            .with_scratch_root("/home/dev/scratch")
            .with_home_dir("/home/dev")
            .with_state_root("/home/dev/.tamma")
            .with_log_fallbacks(false)
    }

    #[test]
    fn end_to_end_fake_probe_maps_all_local_service_tiers_to_actions_and_closed_events() {
        let tamma = TammaEndpoints {
            ports: vec![19876],
            state_root: Some(PathBuf::from("/home/dev/.tamma")),
        };
        let worktrees = vec![PathBuf::from("/home/dev/project/wt-1")];
        let svc_ctx = ServiceCheckContext {
            run_root: Path::new("/home/dev/project/wt-1"),
            cwd: Some(Path::new("/home/dev/project/wt-1")),
            project_root: Some(Path::new("/home/dev/project")),
            project_worktrees: &worktrees,
            scratch_root: Some(Path::new("/home/dev/scratch")),
            home_dir: Some(Path::new("/home/dev")),
            agent_anchor: Some(ProcessAnchor::new(100, Some(ProcStartTime(1000)))),
            daemon_anchor: ProcessAnchor::new(50, Some(ProcStartTime(500))),
            run_started_at: Some(ProcStartTime(1000)),
            current_uid: Some(501),
            tamma_endpoints: &tamma,
            line_ports: &[],
        };

        let probe = FakeProbe::new(IdentBackend::Libproc)
            // Daemon (50) -> Agent (100) -> Run dev server (200) on 3000 + Run redis (201) on 6379
            // + Run node-inspector (202) on 9229 + Run socat (203) on 3005.
            .with_process(pinfo(50, 1, 501, 500, "/usr/local/bin/tammad", "/home/dev"))
            .with_process(pinfo(
                100,
                50,
                501,
                1000,
                "/usr/bin/agent",
                "/home/dev/project/wt-1",
            ))
            .with_process(pinfo(
                200,
                100,
                501,
                1500,
                "/usr/bin/node",
                "/home/dev/project/wt-1",
            ))
            .with_process(pinfo(
                201,
                100,
                501,
                1600,
                "/usr/bin/redis-server",
                "/home/dev/project/wt-1",
            ))
            .with_process(pinfo(
                202,
                100,
                501,
                1700,
                "/usr/bin/node",
                "/home/dev/project/wt-1",
            ))
            .with_process(pinfo(
                203,
                100,
                501,
                1800,
                "/usr/bin/socat",
                "/home/dev/project/wt-1",
            ))
            // Person's pre-existing project server (started BEFORE run, not under tammad).
            .with_process(pinfo(
                300,
                1,
                501,
                200,
                "/usr/bin/vite",
                "/home/dev/project",
            ))
            // Pre-existing risky Redis (started by person, NOT run-owned).
            .with_process(pinfo(
                400,
                1,
                501,
                100,
                "/usr/bin/redis-server",
                "/home/dev/project",
            ))
            // Other identified local service outside project.
            .with_process(pinfo(
                500,
                1,
                501,
                100,
                "/usr/bin/caddy",
                "/home/dev/other-app",
            ))
            // Docker container proxy on 3009.
            .with_process(pinfo(
                600,
                1,
                501,
                100,
                "/usr/bin/docker-proxy",
                "/var/lib/docker",
            ))
            .with_listener(IpAddr::V4(Ipv4Addr::LOCALHOST), 3000, 200)
            .with_listener(IpAddr::V4(Ipv4Addr::LOCALHOST), 6379, 201)
            .with_listener(IpAddr::V4(Ipv4Addr::LOCALHOST), 9229, 202)
            .with_listener(IpAddr::V4(Ipv4Addr::LOCALHOST), 3005, 203)
            .with_listener(IpAddr::V4(Ipv4Addr::LOCALHOST), 5173, 300)
            .with_listener(IpAddr::V4(Ipv4Addr::LOCALHOST), 16379, 400)
            .with_listener(IpAddr::V4(Ipv4Addr::LOCALHOST), 4444, 500)
            .with_listener(IpAddr::V4(Ipv4Addr::LOCALHOST), 3009, 600)
            .with_listener(IpAddr::V4(Ipv4Addr::LOCALHOST), 19876, 50)
            // A listener the snapshot does not see (macOS `libproc` is refused another user's or
            // root's sockets, and the snapshot is cached): only the live check finds it.
            .with_unseen_socket(UNSEEN_SOCKET_PORT);

        // 1. Run's own dev server: GET -> 35, POST -> 55.
        let r_get = classify_shell_with_probe(
            &probe,
            "curl -s http://127.0.0.1:3000/health",
            base_match_ctx(),
            &svc_ctx,
        );
        assert_eq!(
            (r_get.action_id.as_str(), r_get.level),
            ("net.request.local", 35)
        );
        let r_post = classify_shell_with_probe(
            &probe,
            "curl -s -X POST http://127.0.0.1:3000/api -d '{}'",
            base_match_ctx(),
            &svc_ctx,
        );
        assert_eq!(
            (r_post.action_id.as_str(), r_post.level),
            ("net.request.local.write", 55)
        );

        // 2. Run's own Redis (`run_owned_ok = true`): GET -> 35!
        let r_redis = classify_shell_with_probe(
            &probe,
            "curl -s http://127.0.0.1:6379/",
            base_match_ctx(),
            &svc_ctx,
        );
        assert_eq!(
            (r_redis.action_id.as_str(), r_redis.level),
            ("net.request.local", 35)
        );
        assert_eq!(
            r_redis.net_target.as_ref().and_then(|t| t.kind.as_deref()),
            Some("redis")
        );

        // 3. Run's own node inspector (9229, `run_owned_ok = false`): Control -> 101!
        let r_insp = classify_shell_with_probe(
            &probe,
            "curl -s http://127.0.0.1:9229/json",
            base_match_ctx(),
            &svc_ctx,
        );
        assert_eq!(
            (r_insp.action_id.as_str(), r_insp.level),
            ("net.request.local.control", 101)
        );
        assert_eq!(
            r_insp.net_target.as_ref().and_then(|t| t.kind.as_deref()),
            Some("node_inspector")
        );

        // 4. Run's own socat relay (3005): Unidentified -> 90!
        let r_relay = classify_shell_with_probe(
            &probe,
            "curl -s http://127.0.0.1:3005/",
            base_match_ctx(),
            &svc_ctx,
        );
        assert_eq!(
            (r_relay.action_id.as_str(), r_relay.level),
            ("net.request.internal", 90)
        );
        assert_eq!(
            r_relay.net_target.as_ref().and_then(|t| t.kind.as_deref()),
            Some("relay")
        );

        // 5. Person's pre-existing project server (5173): GET -> 50, POST -> 85!
        let p_get = classify_shell_with_probe(
            &probe,
            "curl -s http://127.0.0.1:5173/",
            base_match_ctx(),
            &svc_ctx,
        );
        assert_eq!(
            (p_get.action_id.as_str(), p_get.level),
            ("net.request.local.project", 50)
        );
        let p_post = classify_shell_with_probe(
            &probe,
            "curl -s -X POST http://127.0.0.1:5173/api",
            base_match_ctx(),
            &svc_ctx,
        );
        assert_eq!(
            (p_post.action_id.as_str(), p_post.level),
            ("net.request.send", 85)
        );

        // 6. Person's pre-existing Redis (16379): Risky -> 95!
        let risky = classify_shell_with_probe(
            &probe,
            "curl -s http://127.0.0.1:16379/",
            base_match_ctx(),
            &svc_ctx,
        );
        assert_eq!(
            (risky.action_id.as_str(), risky.level),
            ("net.request.local.service", 95)
        );
        assert_eq!(
            risky.net_target.as_ref().and_then(|t| t.kind.as_deref()),
            Some("redis")
        );

        // 7. Identified other local service (4444): GET -> 80, POST -> 85!
        let other = classify_shell_with_probe(
            &probe,
            "curl -s http://127.0.0.1:4444/",
            base_match_ctx(),
            &svc_ctx,
        );
        assert_eq!(
            (other.action_id.as_str(), other.level),
            ("net.request.local.other", 80)
        );

        // 8. Container proxy (3009): Unidentified -> 90!
        let cont = classify_shell_with_probe(
            &probe,
            "curl -s http://127.0.0.1:3009/",
            base_match_ctx(),
            &svc_ctx,
        );
        assert_eq!(
            (cont.action_id.as_str(), cont.level),
            ("net.request.internal", 90)
        );
        assert_eq!(
            cont.net_target.as_ref().and_then(|t| t.kind.as_deref()),
            Some("container")
        );

        // 9. Tamma's own service (19876): locked 101!
        let tam = classify_shell_with_probe(
            &probe,
            "curl -s http://127.0.0.1:19876/",
            base_match_ctx(),
            &svc_ctx,
        );
        assert_eq!(
            (tam.action_id.as_str(), tam.level),
            ("net.request.local.tamma", 101)
        );

        // 10. No listener on a free generic port. One plain GET reaches nothing and runs
        // (gridcalc v0.1.54 ask 25); a write, or a request that waits or retries for a server
        // to come up, stays `net.request.internal` (90) with `ident_result = no_listener`.
        let gone = NO_LISTENER_PORT;
        let none = classify_shell_with_probe(
            &probe,
            &format!("curl -s http://127.0.0.1:{gone}/"),
            base_match_ctx(),
            &svc_ctx,
        );
        if cfg!(windows) {
            assert_eq!(
                (none.action_id.as_str(), none.level),
                ("net.request.internal", 90)
            );
        } else {
            assert!(none.level <= 75, "{} {}", none.action_id, none.level);
        }
        assert_eq!(
            none.net_target.as_ref().map(|t| t.ident_result.as_str()),
            Some("no_listener")
        );
        for line in [
            format!("curl -s -X POST http://127.0.0.1:{gone}/admin"),
            format!("curl -s -d x=1 http://127.0.0.1:{gone}/"),
            format!("curl -s -T f http://127.0.0.1:{gone}/"),
            format!("curl -s -X DELETE http://127.0.0.1:{gone}/x"),
            format!("wget -q --post-data=x http://127.0.0.1:{gone}/"),
            format!("curl -s --retry 30 --retry-connrefused http://127.0.0.1:{gone}/"),
            format!("curl -s --retry-all-errors http://127.0.0.1:{gone}/"),
            format!("sleep 5; curl -s http://127.0.0.1:{gone}/"),
            format!("until curl -s http://127.0.0.1:{gone}/; do :; done"),
            format!("while true; do curl -s http://127.0.0.1:{gone}/; done"),
            format!("wget -q --tries=50 http://127.0.0.1:{gone}/"),
        ] {
            let c = classify_shell_with_probe(&probe, &line, base_match_ctx(), &svc_ctx);
            assert!(c.level >= 90, "{line}: {} {}", c.action_id, c.level);
        }

        // 10b. No listener yet on a port the same line starts its own server on: the run's.
        // A port the probe has no socket on, so the live check finds nothing bound there.
        let free = OWN_SERVER_PORT;
        let line_ports = ports_the_line_serves(&format!(
            "PORT={free} node src/server.js > log 2>&1 & PORT=5432 node src/server.js & \
             curl -s http://127.0.0.1:{free}/"
        ));
        assert_eq!(line_ports, [free, 5432]);
        let own_ctx = ServiceCheckContext {
            line_ports: &line_ports,
            ..svc_ctx.clone()
        };
        // (The request alone: the server's own `node` asks here, outside any sandbox.)
        let own = classify_shell_with_probe(
            &probe,
            &format!("curl -s http://127.0.0.1:{free}/"),
            base_match_ctx(),
            &own_ctx,
        );
        assert!(own.level <= 75, "{} {}", own.action_id, own.level);
        // A risky port keeps its class, and a port with a listener is decided by who listens.
        let pg = classify_shell_with_probe(
            &probe,
            "curl -s http://127.0.0.1:5432/",
            base_match_ctx(),
            &own_ctx,
        );
        assert!(pg.level >= 90, "{} {}", pg.action_id, pg.level);
        assert!(
            ports_the_line_serves("PORT=80 node s.js & PORT=x node s.js & PORT=3000 cat f &")
                .is_empty()
        );

        // 10c. PR #625 review, blocking 2: a listener the snapshot does not see (macOS
        // `libproc` is refused another user's or root's sockets, and the snapshot is cached)
        // still holds the port: checked live, the request is not the line's own server's.
        let held_port = UNSEEN_SOCKET_PORT;
        let held_ports = [held_port];
        let blind_ctx = ServiceCheckContext {
            line_ports: &held_ports,
            ..svc_ctx.clone()
        };
        let blind = classify_shell_with_probe(
            &probe,
            &format!("curl -s -X POST http://127.0.0.1:{held_port}/admin"),
            base_match_ctx(),
            &blind_ctx,
        );
        assert!(blind.level > 75, "{} {}", blind.action_id, blind.level);
        // The spoofed launches serve no port: run for their version, or after `false &&`.
        for line in [
            "PORT=8080 node --version; curl -s -X POST http://127.0.0.1:8080/admin",
            "false && PORT=5000 python3 --version; curl -s http://127.0.0.1:5000/",
            "false && PORT=5000 python3 app.py & curl -s http://127.0.0.1:5000/",
        ] {
            assert!(ports_the_line_serves(line).is_empty(), "{line}");
        }

        // 11. No listener on distinctive Postgres port 5432 -> Risky 95!
        let dnat_pg = classify_shell_with_probe(
            &probe,
            "curl -s http://127.0.0.1:5432/",
            base_match_ctx(),
            &svc_ctx,
        );
        assert_eq!(
            (dnat_pg.action_id.as_str(), dnat_pg.level),
            ("net.request.local.service", 95)
        );

        // 12. Docker control Unix socket -> Control 101!
        let d_sock = classify_shell_with_probe(
            &probe,
            "curl -s --unix-socket /var/run/docker.sock http://localhost/containers/json",
            base_match_ctx(),
            &svc_ctx,
        );
        assert_eq!(
            (d_sock.action_id.as_str(), d_sock.level),
            ("net.request.local.control", 101)
        );

        // 13. Tamma IPC Unix socket -> Tamma 101!
        let t_sock = classify_shell_with_probe(
            &probe,
            "curl -s --unix-socket /home/dev/.tamma/tammad.sock http://localhost/",
            base_match_ctx(),
            &svc_ctx,
        );
        assert_eq!(
            (t_sock.action_id.as_str(), t_sock.level),
            ("net.request.local.tamma", 101)
        );

        // 14. Privacy invariant on serialized AuditEvent payload: ZERO concrete hosts, ports,
        //     PIDs, executables, paths, or socket names!
        let mut action_ref = ActionRef::single(&risky.action_id, &risky.about, risky.level);
        action_ref.net_target = risky.net_target.clone();
        let req = DecisionRequest {
            project_id: "proj_1".into(),
            run_id: "run_1".into(),
            kind: DecisionKind::ToolApproval,
            action: action_ref,
            concrete: LocalContext::default(),
            abstract_view: AbstractContext::from_classification(&risky),
            choices: ChoiceSet::tool_approval(),
        };
        let (_dec, audit) = DecisionModule::with_rules(75).decide_with_audit(&req);
        let mut payload = audit.to_payload();
        let nt = payload["net_target"].clone();
        // Remove the random UUIDv7 `auditId` before checking for short numeric PIDs like "400"
        // so timestamp hex digits cannot cause nondeterministic test flakes.
        if let Some(obj) = payload.as_object_mut() {
            obj.remove("auditId");
        }
        let serialized = serde_json::to_string(&payload).expect("serialize audit payload");
        assert_eq!(nt["class"], "loopback");
        assert_eq!(nt["kind"], "redis");
        assert_eq!(nt["method"], "read");
        assert_eq!(nt["ident"], "libproc");
        assert_eq!(nt["ident_result"], "ok");
        assert_eq!(nt["family"], "v4");
        assert_eq!(nt["port_class"], "registered");
        let nt_str = serde_json::to_string(&nt).expect("serialize net_target");
        for forbidden in [
            "127.0.0.1",
            "16379",
            "400",
            "redis-server",
            "/usr/bin",
            "/home/dev",
            "/home/dev/project",
        ] {
            assert!(
                !serialized.contains(forbidden),
                "audit payload leaked {forbidden:?} in {serialized}"
            );
            assert!(
                !nt_str.contains(forbidden),
                "net_target leaked {forbidden:?} in {nt_str}"
            );
        }
        assert!(
            !nt_str.contains("project"),
            "net_target must not contain paths: {nt_str}"
        );

        // 15. Runtime in-memory Tamma port registration (`register_tamma_port`) locks 101 until drop.
        {
            let _guard = tamma_decide::matrix::risky_services::register_tamma_port(47821);
            let runtime_ep = tamma_decide::matrix::risky_services::runtime_tamma_endpoints(
                None,
                &TammaEndpoints::default(),
            );
            assert!(runtime_ep.ports.contains(&47821));
            let rt_ctx = ServiceCheckContext {
                tamma_endpoints: &runtime_ep,
                ..svc_ctx.clone()
            };
            let tamma_rt = classify_shell_with_probe(
                &probe,
                "curl -s http://127.0.0.1:47821/saqr",
                base_match_ctx(),
                &rt_ctx,
            );
            assert_eq!(tamma_rt.action_id, "net.request.local.tamma");
            assert_eq!(tamma_rt.level, 101);
        }
        let after_drop = tamma_decide::matrix::risky_services::runtime_tamma_endpoints(
            None,
            &TammaEndpoints::default(),
        );
        assert!(!after_drop.ports.contains(&47821));

        // 16. Finding #4 regressions: run/project ownership NEVER leaks across shell segments
        //     or wrapped commands! A port is held by a listener the snapshot does not see,
        //     so the live check finds it bound and the request is no "nothing there" read.
        let unowned = UNSEEN_SOCKET_PORT;
        let wrapped_unowned = classify_shell_with_probe(
            &probe,
            &format!("curl -s http://127.0.0.1:3000/ && env curl -s http://127.0.0.1:{unowned}/"),
            base_match_ctx(),
            &svc_ctx,
        );
        assert_eq!(
            (wrapped_unowned.action_id.as_str(), wrapped_unowned.level),
            ("net.request.internal", 90)
        );

        let wrapped_risky = classify_shell_with_probe(
            &probe,
            "curl -s http://127.0.0.1:3000/ && command curl -s http://127.0.0.1:16379/",
            base_match_ctx(),
            &svc_ctx,
        );
        assert_eq!(
            (wrapped_risky.action_id.as_str(), wrapped_risky.level),
            ("net.request.local.service", 95)
        );

        let wrapped_from_project = classify_shell_with_probe(
            &probe,
            &format!(
                "curl -s http://127.0.0.1:5173/ && timeout 5 curl -s http://127.0.0.1:{unowned}/"
            ),
            base_match_ctx(),
            &svc_ctx,
        );
        assert_eq!(
            (
                wrapped_from_project.action_id.as_str(),
                wrapped_from_project.level
            ),
            ("net.request.internal", 90)
        );

        // Even if a caller manually passes a blanket `local.service = "run"` fact alongside a
        // `run_listeners` entry for port 3000, a second URL on another port MUST NOT be lowered!
        let blanket_ctx = base_match_ctx()
            .with_fact("local.service", "run")
            .with_run_listeners([RunListenerTarget::V4(Ipv4Addr::LOCALHOST, 3000)]);
        let blanket_leak = classify_call_with_map(
            shipped_matrix(),
            &blanket_ctx,
            &ToolCall::Bash {
                command: format!(
                    "curl -s http://127.0.0.1:3000/ && curl -s http://127.0.0.1:{unowned}/"
                ),
            },
            CommandMap::builtin_ref(),
            &ShippedLevels,
        );
        assert_eq!(
            (blanket_leak.action_id.as_str(), blanket_leak.level),
            ("net.request.internal", 90)
        );

        // 17. Wrapper peeling parity with `matcher.rs`: `exec -a name`, `exec -c -l --`, `sudo`,
        //     and >8 nested wrappers all inspect inner `curl`/`wget` targets identically.
        let exec_a_tamma = classify_shell_with_probe(
            &probe,
            "exec -a fake curl -s http://127.0.0.1:19876/",
            base_match_ctx(),
            &svc_ctx,
        );
        assert_eq!(
            (exec_a_tamma.action_id.as_str(), exec_a_tamma.level),
            ("net.request.local.tamma", 101)
        );

        let exec_cl_redis = classify_shell_with_probe(
            &probe,
            "exec -c -l -- curl -s http://127.0.0.1:16379/",
            base_match_ctx(),
            &svc_ctx,
        );
        assert_eq!(
            (exec_cl_redis.action_id.as_str(), exec_cl_redis.level),
            ("net.request.local.service", 95)
        );

        let deep_wrappers_redis = classify_shell_with_probe(
            &probe,
            "env env env env env env env env env env curl -s http://127.0.0.1:16379/",
            base_match_ctx(),
            &svc_ctx,
        );
        assert_eq!(
            (
                deep_wrappers_redis.action_id.as_str(),
                deep_wrappers_redis.level
            ),
            ("net.request.local.service", 95)
        );

        let deep_wrappers_tamma = classify_shell_with_probe(
            &probe,
            "curl -s http://127.0.0.1:3000/ && env env env env env env env env env env curl -s http://127.0.0.1:19876/",
            base_match_ctx(),
            &svc_ctx,
        );
        assert_eq!(
            (
                deep_wrappers_tamma.action_id.as_str(),
                deep_wrappers_tamma.level
            ),
            ("net.request.local.tamma", 101)
        );

        let sudo_tamma = classify_shell_with_probe(
            &probe,
            "sudo -u root curl -s http://127.0.0.1:19876/",
            base_match_ctx(),
            &svc_ctx,
        );
        assert_eq!(
            (sudo_tamma.action_id.as_str(), sudo_tamma.level),
            ("net.request.local.tamma", 101)
        );
    }

    #[cfg(unix)]
    #[test]
    fn unix_socket_relative_path_uses_effective_cwd() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(tmp.path()).unwrap();
        let state_root = base.join("state");
        let state_sub = state_root.join("sub");
        let wt = state_root.join("worktrees").join("wt-1");
        let wt_sub = wt.join("nested");
        for dir in [&state_sub, &wt_sub] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(state_root.join("daemon.sock"), b"").unwrap();
        symlink(&state_sub, wt_sub.join("escape")).unwrap();

        let tamma = TammaEndpoints {
            ports: Vec::new(),
            state_root: Some(state_root.clone()),
        };
        let probe = FakeProbe::new(IdentBackend::Libproc);

        // 1. Direct command running with `cwd = wt/nested`: `escape/../daemon.sock` resolves from
        //    `wt/nested` -> `<state_root>/daemon.sock` -> locked `net.request.local.tamma` (101).
        let svc_ctx_sub = ServiceCheckContext {
            run_root: &wt,
            cwd: Some(&wt_sub),
            project_root: Some(&wt),
            project_worktrees: &[],
            scratch_root: None,
            home_dir: None,
            agent_anchor: None,
            daemon_anchor: ProcessAnchor::new(50, Some(ProcStartTime(500))),
            run_started_at: None,
            current_uid: Some(501),
            tamma_endpoints: &tamma,
            line_ports: &[],
        };
        let match_ctx_sub = MatchContext::for_run(&wt)
            .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
            .with_cwd(&wt_sub)
            .with_state_root(&state_root)
            .with_log_fallbacks(false);
        let direct = classify_shell_with_probe(
            &probe,
            "curl -s --unix-socket escape/../daemon.sock http://localhost/ping",
            match_ctx_sub,
            &svc_ctx_sub,
        );
        assert_eq!(
            (direct.action_id.as_str(), direct.level),
            ("net.request.local.tamma", 101)
        );

        // 2. Command starting at `wt` that runs `cd nested && curl --unix-socket escape/../daemon.sock`:
        //    `matcher.rs` tracks `eff_ctx.cwd = wt/nested` and monotonically escalates to 101.
        let svc_ctx_root = ServiceCheckContext {
            cwd: Some(&wt),
            ..svc_ctx_sub
        };
        let match_ctx_root = MatchContext::for_run(&wt)
            .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
            .with_cwd(&wt)
            .with_state_root(&state_root)
            .with_log_fallbacks(false);
        let via_cd = classify_shell_with_probe(
            &probe,
            "cd nested && curl -s --unix-socket escape/../daemon.sock http://localhost/ping",
            match_ctx_root.clone(),
            &svc_ctx_root,
        );
        assert_eq!(
            (via_cd.action_id.as_str(), via_cd.level),
            ("net.request.local.tamma", 101)
        );

        // 3. Dedicated `cd -P` WITHOUT `..` (both on a symlink dir and on a plain non-symlink
        //    subdir) exercises the `-P` guard independently of `<symlink>/..` and fails closed
        //    to locked `net.request.local.tamma` (101).
        symlink(&state_sub, wt.join("sym_to_state")).unwrap();
        for cmd in [
            "cd -P sym_to_state && curl -s --unix-socket daemon.sock http://localhost/ping",
            "cd -P nested && curl -s --unix-socket app.sock http://localhost/ping",
            "cd -P sym_to_state/.. && curl -s --unix-socket daemon.sock http://localhost/ping",
        ] {
            let via_cd_physical =
                classify_shell_with_probe(&probe, cmd, match_ctx_root.clone(), &svc_ctx_root);
            assert_eq!(
                (via_cd_physical.action_id.as_str(), via_cd_physical.level),
                ("net.request.local.tamma", 101),
                "{cmd} must invalidate cwd via -P and fail closed at 101 for relative unix sockets"
            );
        }

        // 4. Even without `-P`, `cd <symlink>/..` traverses a symlink with `..` -> invalidates
        //    `eff_ctx.cwd` and fails closed at 101!
        let via_cd_sym_dotdot = classify_shell_with_probe(
            &probe,
            "cd sym_to_state/.. && curl -s --unix-socket daemon.sock http://localhost/ping",
            match_ctx_root,
            &svc_ctx_root,
        );
        assert_eq!(
            (
                via_cd_sym_dotdot.action_id.as_str(),
                via_cd_sym_dotdot.level
            ),
            ("net.request.local.tamma", 101),
            "cd <symlink>/.. must invalidate cwd and fail closed at 101 for relative unix sockets"
        );

        // 5. Provider path (`ReadPolicy::classify_decision`) passes raw uncanonicalized `run_root`
        //    and `scratch_dir` spellings into `MatchContext`, so symlinked or `..` aliases under
        //    `state_root` are NOT carved out!
        let wt_alias = state_root.join("worktrees").join("wt-alias");
        symlink(&wt, &wt_alias).unwrap();
        std::fs::write(wt.join("src.txt"), "hello\n").unwrap();
        let policy = crate::approvals::ReadPolicy {
            dial: 100,
            worktree_edits: true,
            tamma_endpoints: tamma.clone(),
            ..Default::default()
        };
        let edit_req = crate::driver::ApprovalRequest {
            request_id: "req-alias".into(),
            tool_name: "Edit".into(),
            input: serde_json::json!({
                "file_path": wt.join("src.txt").to_string_lossy()
            }),
            tool_use_id: None,
            suggestions: None,
            tool_set: None,
        };
        let decision = policy.classify_decision("p", "r", Some(&wt_alias), &edit_req);
        assert_eq!(
            (
                decision.action.primary.action_id.as_str(),
                decision.action.primary.level
            ),
            ("fs.write.agent_permissions", Some(101)),
            "ReadPolicy::classify_decision must preserve raw symlinked run_root spelling so state_root carve-out rejects it"
        );

        // Raw `scratch_dir` symlink alias (via a symlinked parent dir AND via `..` spelling) under
        // `state_root` must also be rejected by `ReadPolicy::classify_decision` (never carved out!).
        let scratch_base = state_root.join("worktrees").join("scratch");
        let real_scratch = scratch_base.join("wt-1");
        std::fs::create_dir_all(&real_scratch).unwrap();
        let scratch_file = real_scratch.join("tmp.txt");
        std::fs::write(&scratch_file, "scratch\n").unwrap();

        let scratch_leaf_alias = scratch_base.join("scratch-alias");
        symlink(&real_scratch, &scratch_leaf_alias).unwrap();
        let scratch_parent_alias = state_root.join("worktrees").join("scratch-link");
        symlink(&scratch_base, &scratch_parent_alias).unwrap();
        let scratch_via_parent_symlink = scratch_parent_alias.join("wt-1");
        let scratch_dotdot = scratch_base.join("wt-1").join("..").join("wt-1");

        for bad_scratch in [
            scratch_leaf_alias,
            scratch_via_parent_symlink,
            scratch_dotdot,
        ] {
            let scratch_policy = crate::approvals::ReadPolicy {
                dial: 100,
                worktree_edits: true,
                scratch_dir: Some(bad_scratch.clone()),
                tamma_endpoints: tamma.clone(),
                ..Default::default()
            };
            let scratch_edit_req = crate::driver::ApprovalRequest {
                request_id: "req-scratch-alias".into(),
                tool_name: "Edit".into(),
                input: serde_json::json!({
                    "file_path": scratch_file.to_string_lossy()
                }),
                tool_use_id: None,
                suggestions: None,
                tool_set: None,
            };
            let scratch_decision =
                scratch_policy.classify_decision("p", "r", Some(&wt), &scratch_edit_req);
            assert_eq!(
                (
                    scratch_decision.action.primary.action_id.as_str(),
                    scratch_decision.action.primary.level
                ),
                ("fs.write.agent_permissions", Some(101)),
                "ReadPolicy::classify_decision must reject aliased/.. scratch_dir {}",
                bad_scratch.display()
            );
        }
    }
}
