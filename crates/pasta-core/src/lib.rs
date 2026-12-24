//! PASTA's portable domain core.
//!
//! This crate classifies manifests and admits jobs only for authorized clear
//! media. It deliberately has no DRM, license, or decryption functionality.

mod adapter;
mod domain;
mod hls_download;
mod jobs;
mod manifest;
mod observability;
mod policy;
mod resolver;
mod session;

pub use adapter::*;
pub use domain::*;
pub use hls_download::*;
pub use jobs::*;
pub use manifest::*;
pub use observability::*;
pub use policy::*;
pub use resolver::*;
pub use session::*;
