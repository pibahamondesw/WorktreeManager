//! What `tests/menu.rs` needs from the app, since it links the library instead of its own copy.
#![cfg(all(debug_assertions, target_os = "macos"))]

pub use crate::commands::code_server::{native_test_failed_view_cleanup, native_test_view};
pub use crate::commands::embedded::native_test_lifecycle;
pub use crate::menu::editor::native_test_nontext_event;
pub use crate::menu::{
    forward_menu_action, set_shortcut_capture, set_shortcut_context, set_shortcut_menu, setup,
};

pub fn context() -> tauri::Context {
    crate::context()
}
