//! The application core (ADR-0001, ADR-0005): a synchronous state machine behind
//! [`AppHandle`](sb_core::AppHandle). It resolves keys through the keymap, does all seek
//! arithmetic, debounces auditioning, runs the shelf and export flows and derives the
//! `ViewModel`. Frontends and adapters only meet it through `sb-core` types.

mod app;
mod commands;
mod hold;
mod keymap;
mod rubber;
#[cfg(test)]
mod search;
mod seek;
mod shelves;
mod sync;
mod tap_tempo;
mod tree;

pub use app::{App, Ports, Startup};
