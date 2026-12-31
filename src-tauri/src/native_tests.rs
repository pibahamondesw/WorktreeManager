//! What the tests in `tests/` need from the app, since they link the library instead of their own
//! copy.
#![cfg(all(debug_assertions, any(target_os = "macos", windows)))]

pub use crate::html_preview::{main_frame_bridge, SCHEME as HTML_PREVIEW_SCHEME};

#[cfg(target_os = "macos")]
pub use crate::commands::code_server::{native_test_failed_view_cleanup, native_test_view};
#[cfg(target_os = "macos")]
pub use crate::commands::embedded::{
    browser::Browser, native_test_history, native_test_lifecycle, native_test_loads,
};
#[cfg(target_os = "macos")]
pub use crate::menu::editor::native_test_nontext_event;
#[cfg(target_os = "macos")]
pub use crate::menu::{
    forward_menu_action, set_shortcut_capture, set_shortcut_context, set_shortcut_menu, setup,
};

pub fn context() -> tauri::Context {
    crate::context()
}

pub fn builder(context: &tauri::Context) -> tauri::Builder<tauri::Wry> {
    crate::builder(context)
}
