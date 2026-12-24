//! Public types shared by the core engine, tools, and desktop host.
//!
//! This crate is the only place those callers agree on IDs, grouping,
//! tool metadata, settings, and the detector trait. No algorithms live here.

mod detection;
mod groups;
mod settings;
mod tool;

pub use detection::{
    DataTypeSpec, DetectedPayload, Detector, RawData, TYPE_BASE64_IMAGE, TYPE_BASE64_TEXT,
    TYPE_DATE, TYPE_FILE, TYPE_FILES, TYPE_IMAGE, TYPE_IMAGE_FILE, TYPE_JSON, TYPE_JSON_ARRAY,
    TYPE_TEXT, TYPE_XML,
};
pub use groups::GroupId;
pub use settings::{AppSettings, ThemePreference, WindowState};
pub use tool::{ToolId, ToolMetadata, JSON_FORMATTER_ID, SETTINGS_ID};
