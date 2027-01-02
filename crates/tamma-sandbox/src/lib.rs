//! `tamma-sandbox` — runs a command so the OS enforces the limits the approval matcher assumes
//! for `shell.run.sandboxed`: writes only in the run folder and its scratch folder, no network
//! except loopback ports the run owns (and Tamma's proxy, when given), no reads of secrets,
//! other apps' folders or Tamma's state root.
//!
//! * [`Policy`] — the limits for one command, built from the run's folders and its
//!   [`Purpose`] (agent command, git hook, setup step, dependency install).
//! * [`Backend`] — one OS mechanism: macOS Seatbelt ([`macos`]), Linux bwrap with Landlock and
//!   seccomp (`linux`), or Windows AppContainer (`windows`).
//! * [`Sandbox`] — a backend that passed the self-test on this machine.
//! * [`SandboxedCommand::spawn`] — the per-spawn check: the [`probe`] runs inside the sandbox,
//!   checks the limits from there (a canary it must not read or write, a loopback port it must
//!   not reach), reports on stdout, and only then becomes the command. [`Confined`] is the
//!   receipt; nothing else makes one.
//!
//! Fails closed: no backend, a failed self-test, a policy a backend cannot express, or a
//! spawn without a good report all mean "not confined". Errors and events carry closed codes
//! only, never paths.
#![cfg_attr(test, allow(clippy::disallowed_types))]
#![deny(unsafe_code)]

pub mod backend;
pub mod defaults;
#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
mod mounts;
pub mod policy;
pub mod probe;
mod sandbox;
#[cfg(windows)]
pub mod windows;
#[cfg(any(windows, test))]
mod winplan;

pub use backend::{
    platform_backend, platform_backends, Backend, BackendKind, LocalServerReach, ProbeLaunch,
    Unavailable,
};
pub use mounts::{
    cleanup_mount_points, cleanup_recorded_mount_points, mount_lock_folders, MountLease,
};
pub use policy::{Deny, Network, Policy, PolicyBuilder, PolicyError, Proxy, Purpose, RunPaths};
pub use probe::Check;
pub use sandbox::{Confined, Sandbox, SandboxConfig, SandboxedCommand, VerifiedChild};
