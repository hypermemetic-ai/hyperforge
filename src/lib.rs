//! Hyperforge - Multi-forge repository management
//!
//! Hyperforge manages repositories across multiple git forges (GitHub, Codeberg, GitLab)
//! using declarative configuration and git as the source of truth.

pub mod layers;
pub mod v5;

// The 0.7 activation macro emits ::plexus_rpc::__deps paths when it
// sees the package in Cargo.toml. Layers exposes its crate as `plexus`
// and no longer re-exports the old macro dependencies.
extern crate self as plexus_rpc;
#[doc(hidden)]
pub mod __deps {
    pub use {async_trait, futures, jsonrpsee, schemars, serde, serde_json, tokio, uuid};
}

// Required by plexus_macros generated code.
pub use plexus_core::serde_helpers;
