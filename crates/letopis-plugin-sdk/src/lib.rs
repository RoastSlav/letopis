//! The Letopis plugin SDK: the wire protocol types (JSON-RPC 2.0, one JSON object per
//! line), the `plugin.toml` manifest, and both ends of the pipe: the plugin runtime
//! ([`plugin::serve`]) and the host connection ([`host::Connection`]). No internal
//! dependencies: a plugin never links Letopis's domain. The SDK never reads the clock.

pub mod host;
pub mod manifest;
mod peer;
pub mod plugin;
pub mod protocol;

pub use host::{Connection, HostHandler};
pub use manifest::{Manifest, ManifestError};
pub use peer::HostError;
pub use plugin::{HostHandle, Info, Plugin, PluginError, ServeError, serve, serve_stdio};
pub use protocol::RpcError;
