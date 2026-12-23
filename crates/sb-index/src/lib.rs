//! Persistent filename-index stores and root-local/XDG/volatile selection (ADR-0028/0031).

mod selection;
mod sqlite;
mod volatile;

pub use selection::{SelectedStore, open_stores};
pub use volatile::VolatileIndexStore;
