//! The page each task shows in its browser panel, in a child webview without access to the app.
//! Pages load on demand, stay hidden while another task is open and are discarded after a while,
//! to load again when their task comes back.
//!
//! The state is never locked on the main thread: creating a webview waits for it.

use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::webview::{DownloadEvent, NewWindowResponse, WebviewBuilder};
use tauri::{AppHandle, Emitter, Manager, Runtime, State, Url, Webview, WebviewUrl};
use tauri_plugin_opener::open_url;

use super::page_history::{self, Direction, PageState};
use super::{idle, view, Bounds, Presentation};

const DISCARD_AFTER: Duration = Duration::from_secs(15 * 60);
const PAGE_EVENT: &str = "browser-page";

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PageEvent<'a> {
    task_id: &'a str,
    #[serde(flatten)]
    state: PageState,
    failed: bool,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BrowserAction {
    Back,
    Forward,
    Reload,
}

/// How the loads of a webview went, which wry only tells when they succeed.
struct Loads {
    /// Stays false until a page answers, so the panel shows its own message instead of a blank.
    has_page: AtomicBool,
    running: AtomicBool,
    answered: AtomicBool,
}

impl Loads {
    fn started() -> Self {
        Self {
            has_page: AtomicBool::new(false),
            running: AtomicBool::new(true),
            answered: AtomicBool::new(false),
        }
    }

    /// Returns whether the latest load ended without an answer.
    fn failed(&self, running: bool) -> bool {
        let was_running = self.running.swap(running, Ordering::SeqCst);
        if running && !was_running {
            self.answered.store(false, Ordering::SeqCst);
        }
        !running && !self.answered.load(Ordering::SeqCst)
    }

    fn has_page(&self) -> bool {
        self.has_page.load(Ordering::SeqCst)
    }
}

struct LiveView {
    label: String,
    loads: Arc<Loads>,
}

struct Page {
    url: Url,
    view: Option<LiveView>,
    hidden_since: Option<Instant>,
}

#[derive(Default)]
struct Pages {
    presentation: Presentation,
    by_task: HashMap<String, Page>,
    shown: Option<String>,
    created: u64,
    sweeping: bool,
}

#[derive(Default)]
pub struct Browser(Mutex<Pages>);

fn is_web(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
}

fn web_url(url: &str) -> Result<Url, String> {
    let url: Url = url
        .parse()
        .map_err(|error| format!("Invalid URL: {error}"))?;
    if is_web(&url) {
        Ok(url)
    } else {
        Err("Only http and https pages open in the browser".into())
    }
}

/// Pages and their frames stay on the web, away from the app's own protocols and local files.
fn may_navigate(url: &Url) -> bool {
    is_web(url) || matches!(url.scheme(), "about" | "blob" | "data")
}

fn page_moved<R: Runtime>(app: &AppHandle<R>, task_id: &str, loads: &Loads, state: PageState) {
    let event = PageEvent {
        task_id,
        failed: loads.failed(state.loading),
        state,
    };
    let _ = app.emit_to("main", PAGE_EVENT, event);
}

fn page_loaded<R: Runtime>(app: &AppHandle<R>, loads: &Loads) {
    loads.answered.store(true, Ordering::SeqCst);
    if !loads.has_page.swap(true, Ordering::SeqCst) {
        let app = app.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let _ = app.state::<Browser>().0.lock().unwrap().present(&app);
        });
    }
}

/// A link that asks for a new window opens in the same page. A blank one, which its page would
/// fill in later, has nothing to show here.
fn open_popup<R: Runtime>(app: &AppHandle<R>, label: String, url: Url) -> NewWindowResponse<R> {
    if is_web(&url) {
        let app = app.clone();
        tauri::async_runtime::spawn_blocking(move || {
            app.get_webview(&label).map(|view| view.navigate(url))
        });
    }
    NewWindowResponse::Deny
}

/// Files are not saved from here: the default browser downloads them.
fn hand_over_download(event: DownloadEvent<'_>, open: impl Fn(&str)) -> bool {
    if let DownloadEvent::Requested { url, .. } = event {
        if is_web(&url) {
            open(url.as_str());
        }
    }
    false
}

fn create_view<R: Runtime>(
    app: &AppHandle<R>,
    task_id: &str,
    label: String,
    url: &Url,
) -> Result<LiveView, String> {
    let loads = Arc::new(Loads::started());
    let profile = md5::compute(format!("{}:browser", app.config().identifier)).0;
    let answered = loads.clone();
    let (popup_app, popup_label) = (app.clone(), label.clone());
    let mut builder = WebviewBuilder::new(&label, WebviewUrl::External(url.clone()))
        .data_store_identifier(profile)
        .on_navigation(may_navigate)
        .on_new_window(move |url, _| open_popup(&popup_app, popup_label.clone(), url))
        .on_download(|_, event| hand_over_download(event, |url| drop(open_url(url, None::<&str>))))
        .on_page_load(move |view, _| page_loaded(view.app_handle(), &answered));
    if let Some(user_agent) = page_history::user_agent() {
        builder = builder.user_agent(&user_agent);
    }
    let webview = view::add_hidden(app, builder)?;
    let (moved_app, task, moved) = (app.clone(), task_id.to_owned(), loads.clone());
    let followed = page_history::follow(&webview, move |state| {
        page_moved(&moved_app, &task, &moved, state)
    });
    view::close_on_error(&webview, followed.map_err(|error| error.to_string()))?;
    Ok(LiveView { label, loads })
}

impl Page {
    fn webview<R: Runtime>(&self, app: &AppHandle<R>) -> Option<(Webview<R>, &LiveView)> {
        let view = self.view.as_ref()?;
        Some((app.get_webview(&view.label)?, view))
    }

    /// Where the page is now; the address it was asked for while none has answered.
    fn current_url<R: Runtime>(&self, app: &AppHandle<R>) -> Url {
        self.webview(app)
            .filter(|(_, view)| view.loads.has_page())
            .and_then(|(webview, _)| webview.url().ok())
            .unwrap_or_else(|| self.url.clone())
    }

    fn navigate<R: Runtime>(&mut self, app: &AppHandle<R>, url: Url) -> Result<(), String> {
        self.url = url.clone();
        self.webview(app)
            .map_or(Ok(()), |(webview, _)| webview.navigate(url))
            .map_err(|error| error.to_string())
    }

    fn act<R: Runtime>(&self, app: &AppHandle<R>, action: BrowserAction) -> Result<(), String> {
        let Some((webview, view)) = self.webview(app) else {
            return Ok(());
        };
        match action {
            BrowserAction::Back => page_history::go(&webview, Direction::Back),
            BrowserAction::Forward => page_history::go(&webview, Direction::Forward),
            BrowserAction::Reload if view.loads.has_page() => webview.reload(),
            BrowserAction::Reload => webview.navigate(self.url.clone()),
        }
        .map_err(|error| error.to_string())
    }

    fn discard<R: Runtime>(&mut self, app: &AppHandle<R>) -> Result<(), String> {
        self.url = self.current_url(app);
        if let Some((webview, _)) = self.webview(app) {
            page_history::unfollow(&webview).map_err(|error| error.to_string())?;
            webview.close().map_err(|error| error.to_string())?;
        }
        self.view = None;
        Ok(())
    }
}

impl Pages {
    fn open<R: Runtime>(
        &mut self,
        app: &AppHandle<R>,
        task_id: String,
        url: Url,
    ) -> Result<(), String> {
        match self.by_task.get_mut(&task_id) {
            Some(page) => page.navigate(app, url)?,
            None => {
                let page = Page {
                    url,
                    view: None,
                    hidden_since: None,
                };
                self.by_task.insert(task_id, page);
            }
        }
        self.present(app)
    }

    fn load_selected<R: Runtime>(&mut self, app: &AppHandle<R>) -> Result<(), String> {
        let Some(task_id) = self.presentation.task_id.clone() else {
            return Ok(());
        };
        let Some(page) = self.by_task.get_mut(&task_id) else {
            return Ok(());
        };
        if page.view.is_some() {
            return Ok(());
        }
        self.created += 1;
        let label = format!("browser-{}", self.created);
        page.view = Some(create_view(app, &task_id, label, &page.url)?);
        if !self.sweeping {
            self.sweeping = true;
            tauri::async_runtime::spawn(discard_hidden_pages(app.clone(), idle::CHECK_INTERVAL));
        }
        Ok(())
    }

    /// Shows the selected task's page over its panel once one has loaded, and hides any other.
    fn present<R: Runtime>(&mut self, app: &AppHandle<R>) -> Result<(), String> {
        let now = Instant::now();
        let selected = self.presentation.task_id.clone();
        for (task_id, page) in &mut self.by_task {
            if selected.as_ref() == Some(task_id) {
                page.hidden_since = None;
            } else {
                page.hidden_since.get_or_insert(now);
            }
        }
        self.load_selected(app)?;
        let visible = !self.presentation.suppressed && self.presentation.bounds.valid();
        let next = selected
            .filter(|_| visible)
            .and_then(|task_id| self.by_task.get(&task_id)?.view.as_ref())
            .filter(|view| view.loads.has_page())
            .map(|view| view.label.clone());
        if self.shown != next {
            if let Some(previous) = self.shown.take().and_then(|label| app.get_webview(&label)) {
                previous.hide().map_err(|error| error.to_string())?;
            }
        }
        if let Some(webview) = next.as_ref().and_then(|label| app.get_webview(label)) {
            view::show(&webview, self.presentation.bounds, false)?;
        }
        self.shown = next;
        Ok(())
    }

    fn close<R: Runtime>(&mut self, app: &AppHandle<R>, task_id: &str) -> Result<(), String> {
        if let Some(page) = self.by_task.get_mut(task_id) {
            page.discard(app)?;
            self.by_task.remove(task_id);
        }
        self.present(app)
    }

    /// Returns whether any page is still loaded.
    fn discard_expired<R: Runtime>(&mut self, app: &AppHandle<R>, now: Instant) -> bool {
        for page in self.by_task.values_mut() {
            let expired = page
                .hidden_since
                .is_some_and(|since| now.saturating_duration_since(since) >= DISCARD_AFTER);
            if expired {
                let _ = page.discard(app);
            }
        }
        self.sweeping = self.by_task.values().any(|page| page.view.is_some());
        self.sweeping
    }
}

async fn discard_hidden_pages<R: Runtime>(app: AppHandle<R>, interval: Duration) {
    loop {
        tokio::time::sleep(interval).await;
        let browser = app.state::<Browser>();
        let loaded = browser
            .0
            .lock()
            .unwrap()
            .discard_expired(&app, Instant::now());
        if !loaded {
            break;
        }
    }
}

#[tauri::command]
pub async fn browser_open<R: Runtime>(
    app: AppHandle<R>,
    browser: State<'_, Browser>,
    task_id: String,
    url: String,
) -> Result<(), String> {
    let url = web_url(&url)?;
    browser.0.lock().unwrap().open(&app, task_id, url)
}

#[tauri::command]
pub async fn browser_present<R: Runtime>(
    app: AppHandle<R>,
    browser: State<'_, Browser>,
    revision: u64,
    task_id: Option<String>,
    bounds: Bounds,
    suppressed: bool,
) -> Result<(), String> {
    let mut pages = browser.0.lock().unwrap();
    if pages
        .presentation
        .update(revision, task_id, None, bounds, suppressed)
    {
        pages.present(&app)?;
    }
    Ok(())
}

#[tauri::command]
pub async fn browser_act<R: Runtime>(
    app: AppHandle<R>,
    browser: State<'_, Browser>,
    task_id: String,
    action: BrowserAction,
) -> Result<(), String> {
    let pages = browser.0.lock().unwrap();
    pages
        .by_task
        .get(&task_id)
        .map_or(Ok(()), |page| page.act(&app, action))
}

/// The address the task's page is at, including moves the page made without loading.
#[tauri::command]
pub async fn browser_url<R: Runtime>(
    app: AppHandle<R>,
    browser: State<'_, Browser>,
    task_id: String,
) -> Result<Option<String>, String> {
    let pages = browser.0.lock().unwrap();
    Ok(pages
        .by_task
        .get(&task_id)
        .map(|page| page.current_url(&app).into()))
}

#[tauri::command]
pub async fn browser_close<R: Runtime>(
    app: AppHandle<R>,
    browser: State<'_, Browser>,
    task_id: String,
) -> Result<(), String> {
    browser.0.lock().unwrap().close(&app, &task_id)
}

/// Asks for an address nobody answers before and after loading a page, and checks that only those
/// loads are reported as failed. `pump` lets the webview work.
#[cfg(all(debug_assertions, target_os = "macos"))]
pub fn native_test_loads(app: &AppHandle, pump: impl Fn()) {
    use std::io::{Read, Write};
    use tauri::Listener;

    let (sender, events) = std::sync::mpsc::channel::<serde_json::Value>();
    app.listen_any(PAGE_EVENT, move |event| {
        let _ = sender.send(serde_json::from_str(event.payload()).unwrap());
    });
    let wait = |done: &dyn Fn(&serde_json::Value) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !events.try_iter().any(|event| done(&event)) {
            assert!(Instant::now() < deadline, "the page never got there");
            pump();
        }
    };
    let failed = |event: &serde_json::Value| event["failed"] == true;
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = web_url(&format!("http://{}/", server.local_addr().unwrap())).unwrap();
    let gone = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let closed = web_url(&format!("http://{}/", gone.local_addr().unwrap())).unwrap();
    drop(gone);

    let page = create_view(app, "a", "native-page".into(), &closed).unwrap();
    let webview = app.get_webview(&page.label).unwrap();
    wait(&failed);
    assert!(!page.loads.has_page());

    std::thread::spawn(move || {
        for mut client in server.incoming().map(Result::unwrap) {
            // WebKit also opens connections it sends nothing through.
            std::thread::spawn(move || {
                let _ = client.read(&mut [0; 4096]);
                let _ = client.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 4\r\nConnection: close\r\n\r\npage");
            });
        }
    });
    webview.navigate(url.clone()).unwrap();
    let (loads, address) = (page.loads.clone(), url.to_string());
    wait(&|event| !failed(event) && event["url"] == address && loads.has_page());

    webview.navigate(closed).unwrap();
    wait(&failed);
    assert_eq!(webview.url().unwrap(), url);
    page_history::unfollow(&webview).unwrap();
    webview.close().unwrap();
}

#[cfg(test)]
#[path = "browser_tests.rs"]
mod tests;
