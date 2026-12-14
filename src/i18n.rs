//! Display-language helpers for the desktop UI.
//!
//! The catalog and translation logic live in `planning-core` so the server can
//! localize diagnostics too. This wrapper keeps the UI's `SharedString` return
//! type for GPUI text attributes.

use gpui_kit::SharedString;

pub use planning_core::i18n::{InterfaceLanguage, set_active, tr_result_gap_summary, tr_string};
#[cfg(feature = "qa")]
pub use planning_core::i18n::active;

/// Translate an application-owned string for the active display language.
/// Unknown values pass through unchanged so user content is preserved.
pub fn tr(text: impl Into<SharedString>) -> SharedString {
    let text: SharedString = text.into();
    SharedString::from(planning_core::i18n::tr(text.to_string()))
}
