//! The scheduler, executor and lifecycle that run a plan.
//!
//! - [`Runtime`]: what an application holds; runs a plan and swaps in new ones, sent as a
//!   [`PlanUpdate`] through its one [`Updater`], which answers with an [`UpdateReport`].
//! - [`RunPlan`]: a plan as the runtime runs it; [`InputProgram`] builds an input's frame.
//! - [`DueTimes`]: each rate driver's due times; [`Scheduler`]: when ticks happened.
//! - [`Executor`]: what a tick does.
//! - [`ResourceRegistry`]: the resources nodes share.
//! - [`NodeMonitor`], [`TimingStats`]: what happened.
//! - [`Clock`]: the time ticks are timed on, [`SystemClock`] or simulated ([`SimClock`]).
//! - [`Ticker`]: ticks at given times, with no scheduler, for tests and parity traces.
//!
//! Python's `IdleCollector` has no counterpart: Rust has no garbage collector to keep out
//! of a tick.

#[cfg(test)]
mod alloc_check;
#[cfg(test)]
#[global_allocator]
static ALLOCATOR: rasl_graph::testing::alloc::CountingAllocator =
    rasl_graph::testing::alloc::CountingAllocator;
pub mod clock;
pub mod clocks;
pub mod diagnostics;
mod events;
pub mod executor;
mod fade;
pub mod histogram;
pub mod jitter;
mod ledger;
pub mod lifecycle;
pub mod measure;
pub mod monitor;
pub mod panic;
pub mod plan;
mod prepare;
mod push;
mod realtime;
pub mod resources;
pub mod runtime;
pub mod scheduler;
mod settle;
pub mod show;
pub mod testing;
pub mod ticking;
pub mod timing;
mod trash;
pub mod update;

pub use clock::{Clock, SimClock, SystemClock};
pub use clocks::{
    check_clock_inputs, check_clocks, ClockCommand, ClockError, ClockRead, ClockReads, ClockSet,
    ClockSpec,
};
pub use diagnostics::{TickTrace, TimingStats};
pub use executor::{Executor, TickObserver};
pub use histogram::LatencyHistogram;
pub use ledger::{NodeCounts, NodeEvent, NodeEventKind, NodeState};
pub use lifecycle::NodeRuntime;
pub use measure::{Durations, FailureCause, NodeMeasures};
pub use monitor::{NodeMonitor, NodeStats};
pub use plan::{
    edge_key, EdgeKey, GraphInput, InputProgram, NamedNode, NewSettings, NodeObjectsError,
    NodeSettings, PlanUpdate, PortKey, RunPlan, SimpleInput, MAX_TRANSITION_S,
};
pub use realtime::set_idle_priority;
pub use resources::ResourceRegistry;
pub use runtime::{
    start_retry_delay, Runtime, RuntimeError, RuntimeHandle, RuntimeOptions, StartRetry,
    UpdateRefused, START_RETRY_FIRST_SECONDS, START_RETRY_MAX_SECONDS,
};
pub use scheduler::Scheduler;
pub use show::{Counters, ShowMode, ShowThreadOptions, Stats};
pub use ticking::{TickOrderError, Ticker};
pub use timing::{
    find_rate_drivers, find_undriven, find_unheard, pull_rate_of, DueSinks, DueTimes, NodeSet,
    RateError, Rates, Unheard,
};
pub use update::{Generation, UpdateError, UpdateReport, UpdateSummary, Updater};
