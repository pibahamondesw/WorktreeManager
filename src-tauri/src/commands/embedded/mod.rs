//! Embedded surfaces: web UIs served by a local process and shown in a hidden child webview of the
//! main window, one per task. Each surface is an [`Adapter`] behind a [`Surfaces`] registry that
//! owns the session lifecycle; switching tasks only hides views, closing a task ends its session.

pub mod browser;
mod idle;
mod page_history;
mod process;
mod registry;
#[cfg(test)]
mod registry_tests;
mod view;

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};
use std::time::Instant;

use serde::Deserialize;
use tauri::{AppHandle, Manager, State};

pub(crate) use registry::{Adapter, Lease, SessionInfo, Slot, Surfaces, View, LABEL_ROOT};
#[cfg(all(debug_assertions, target_os = "macos"))]
pub(crate) use view::close_on_error;
pub(crate) use view::{attach_hidden, HiddenView};
#[cfg(all(debug_assertions, target_os = "macos"))]
pub use {browser::native_test_loads, page_history::native_test_history};

use super::code_server::CodeServer;

#[derive(Clone, Copy, Debug, Default, Deserialize)]
pub struct Bounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Bounds {
    fn valid(self) -> bool {
        [self.x, self.y, self.width, self.height]
            .iter()
            .all(|value| value.is_finite())
            && self.x >= 0.0
            && self.y >= 0.0
            && self.width >= 1.0
            && self.height >= 1.0
    }
}

/// The surface a task pane shows; each runs its own session for the task.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum SurfaceKind {
    Editor,
}

#[derive(Default)]
struct Presentation {
    revision: u64,
    task_id: Option<String>,
    surface: Option<SurfaceKind>,
    bounds: Bounds,
    suppressed: bool,
}

impl Presentation {
    fn update(
        &mut self,
        revision: u64,
        task_id: Option<String>,
        surface: Option<SurfaceKind>,
        bounds: Bounds,
        suppressed: bool,
    ) -> bool {
        if revision <= self.revision {
            return false;
        }
        self.revision = revision;
        self.task_id = task_id;
        self.surface = surface;
        self.bounds = bounds;
        self.suppressed = suppressed;
        true
    }
}

#[derive(Default)]
pub struct EditorRegistry {
    watching_idle: AtomicBool,
    presentation: Mutex<Presentation>,
    pub(crate) editor: Surfaces<CodeServer>,
}

impl EditorRegistry {
    pub fn shutdown_all(&self) {
        self.editor.shutdown_all();
    }

    fn running_label(&self, task_id: &str, surface: SurfaceKind) -> Option<String> {
        match surface {
            SurfaceKind::Editor => self.editor.running_label(task_id),
        }
    }

    /// Re-applies the current presentation, e.g. once a surface finished opening.
    pub fn present_current(&self, app: &AppHandle, focus: bool) -> Result<(), String> {
        if !self.watching_idle.swap(true, Ordering::SeqCst) {
            tauri::async_runtime::spawn(watch_idle(app.clone()));
        }
        self.present(app, &self.presentation.lock().unwrap(), focus)
    }

    /// Every surface shares one presentation: only the selected task's selected surface is shown,
    /// over the task pane, and nothing is shown while a modal covers it.
    fn present(&self, app: &AppHandle, state: &Presentation, focus: bool) -> Result<(), String> {
        let now = Instant::now();
        self.editor.select(
            state
                .task_id
                .as_deref()
                .filter(|_| state.surface == Some(SurfaceKind::Editor)),
            now,
        );
        let label = state
            .task_id
            .as_deref()
            .zip(state.surface)
            .and_then(|(task_id, surface)| self.running_label(task_id, surface));
        let visible = !state.suppressed && state.bounds.valid();
        for (name, webview) in app.webviews() {
            if name.starts_with(registry::LABEL_ROOT) && (!visible || label.as_ref() != Some(&name))
            {
                webview.hide().map_err(|error| error.to_string())?;
            }
        }
        if visible {
            if let Some(webview) = label.and_then(|label| app.get_webview(&label)) {
                view::show(&webview, state.bounds, focus)?;
            }
        }
        Ok(())
    }
}

async fn watch_idle(app: AppHandle) {
    while sweep_idle(&app).await {
        tokio::time::sleep(idle::CHECK_INTERVAL).await;
    }
}

async fn sweep_idle(app: &AppHandle) -> bool {
    let registry = app.state::<EditorRegistry>();
    if registry.editor.shutting_down() {
        return false;
    }
    registry.editor.suspend_idle(app, Instant::now()).await;
    true
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn vscode_present(
    app: AppHandle,
    surfaces: State<'_, EditorRegistry>,
    revision: u64,
    task_id: Option<String>,
    surface: Option<SurfaceKind>,
    bounds: Bounds,
    suppressed: bool,
    focus: bool,
) -> Result<(), String> {
    let mut state = surfaces.presentation.lock().unwrap();
    if state.update(revision, task_id, surface, bounds, suppressed) {
        surfaces.present(&app, &state, focus)?;
    }
    Ok(())
}

/// Runs code-server through the app's commands against a stand-in server.
#[cfg(all(debug_assertions, target_os = "macos"))]
pub fn native_test_lifecycle(app: &AppHandle) {
    app.manage(EditorRegistry::default());
    super::code_server::native::lifecycle(app);
    app.state::<EditorRegistry>().shutdown_all();
    assert!(!tauri::async_runtime::block_on(sweep_idle(app)));
    tauri::async_runtime::block_on(watch_idle(app.clone()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_navigation_cannot_show_a_previous_task_or_cover_a_modal() {
        let mut state = Presentation::default();
        let editor = Some(SurfaceKind::Editor);
        assert!(state.update(1, Some("a".into()), editor, Bounds::default(), false));
        assert!(state.update(3, Some("b".into()), editor, Bounds::default(), true));
        assert!(!state.update(2, Some("a".into()), None, Bounds::default(), false));
        assert_eq!(state.task_id.as_deref(), Some("b"));
        assert_eq!(state.surface, editor);
        assert!(state.suppressed);
    }

    #[test]
    fn a_task_shows_only_its_own_running_editor() {
        let root =
            std::env::temp_dir().join(super::super::code_server::runtime::random_id().unwrap());
        let registry = EditorRegistry::default();
        let request = super::super::code_server::test_request(&root, "workspace", "/a");
        let editor = registry.editor.reserve("a", request).unwrap();
        editor.mark_running();
        assert_eq!(
            registry.running_label("a", SurfaceKind::Editor),
            Some(editor.label.clone())
        );
        assert_eq!(registry.running_label("b", SurfaceKind::Editor), None);
        registry.shutdown_all();
        std::fs::remove_dir_all(root).unwrap();
    }
}
