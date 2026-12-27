//! The analysis engine (ADR-0006, ADR-0007, ADR-0013): the `Analysis` adapter over a [`Registry`] of
//! decoders, stream analyzers and file analyzers, chosen per facet by a `SelectionPolicy`.
//!
//! Per request, the planner answers each facet from the cache (keyed by path, size, mtime,
//! provider id and provider version), then runs cheap file analyzers, then one decode per
//! stream-analyzer cost tier, cheapest first, each reported as it ends, then expensive file
//! analyzers. Every provider the policy picks
//! runs once, and each one that produces the facet reports it. The policy is asked again after
//! each round with failed providers marked; once it picks nothing new the facet is settled, and
//! `FacetFailed` is emitted only if no provider produced it.
//!
//! Only successful facets are cached. A provider that fails is marked failed for that request
//! (the policy picks the next), but the failure is not negatively cached, so a provider that
//! always fails runs again on every request before its fallback.
//!
//! Threads: the caller of [`Engine`]'s `Analysis` methods only updates the scheduling lanes.
//! One worker thread owns the registry and the cache and runs one request at a time. When the
//! policy ignores `known`, the decode runs on a scoped second thread alongside the cheap file
//! analyzers. A superseding request cancels the running job's `CancelToken`, which reaches the
//! decoder and file analyzers; the job's later events are dropped.

mod cache;
mod engine;
mod plan;
mod policy;
mod registry;

pub use engine::{Engine, EngineHandle};
pub use policy::{AllListed, ByKind, FirstListed};
pub use registry::{Registry, RegistryBuilder, RegistryError};

#[cfg(test)]
mod tests;
