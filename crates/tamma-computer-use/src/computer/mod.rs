//! D11-3 (`TAM-82`): governed native OS computer-use.

pub mod backend;
pub mod broker;
pub mod exclusions;
#[cfg(feature = "test-fixtures")]
pub mod fake;
pub mod reconcile;

pub use backend::{
    AdapterKind, AxElement, DesktopBackend, HumanSignal, ProcessInstance, Rect, SafetyHooks,
    UnattachedDesktop, WindowInfo, WindowRole,
};
pub use broker::{
    ActionKind, ActionOutcome, ActionRequest, ActionTarget, ComputerCounts, ComputerUseBroker,
    EntryPoint, KillReport, LeaseRequest, LeaseState, SafetyLease, SafetyMode,
};
pub use exclusions::{classify, Exclusion};
#[cfg(feature = "test-fixtures")]
pub use fake::{FakeDesktop, FakeEffect};
pub use reconcile::{HistoryEvent, ReconcilePlan, ReplayReport, UncertainEffect};
