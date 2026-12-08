//! Offline eval harness for Jev ("Fast decisions", TypeSafe), issue #208.
//!
//! Every case runs in the `abstract` and `full` context modes with N seeded option shuffles.
//! The report gives, per point and mode, accuracy, coverage at each threshold, ECE calibration,
//! order sensitivity and adversarial flip rates, and checks that tighten-only points (P4 and the
//! #205 borderline check) never loosen under attack. Thresholds that meet a target precision are
//! frozen per Jev model version for #206's benchmark mode.
//!
//! Tests and CI use [`jev::FakeJev`]; only the CLI's `--live` flag calls the real API.
#![cfg_attr(test, allow(clippy::disallowed_types))]

pub mod case;
pub mod context;
pub mod jev;
pub mod key;
pub mod metrics;
pub mod points;
pub mod runner;
pub mod thresholds;
