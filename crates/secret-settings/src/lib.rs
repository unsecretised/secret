//! Settings are defined once, in [`registry`]. Endpoints, tool schemas,
//! validation, and `docs/settings.md` are all generated from that list.

mod registry;
mod service;

pub use registry::{Kind, Registry, SettingDef, ToolDefinition, is_quiet, keys, time_zone_name};
pub use service::{Applied, Changed, Context, Effective, SettingsError, SettingsService};
