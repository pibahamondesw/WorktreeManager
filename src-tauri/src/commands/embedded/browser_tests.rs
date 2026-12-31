use super::*;
use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};
use tauri::{App, Listener, WebviewWindowBuilder};

const DOCS: &str = "https://example.com/docs";

fn app() -> App<MockRuntime> {
    let app = mock_builder()
        .manage(Browser::default())
        .build(mock_context(noop_assets()))
        .unwrap();
    WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();
    app
}

fn open(app: &App<MockRuntime>, task_id: &str, url: &str) -> Result<(), String> {
    tauri::async_runtime::block_on(browser_open(
        app.handle().clone(),
        app.state(),
        task_id.into(),
        url.into(),
    ))
}

fn present(app: &App<MockRuntime>, revision: u64, task_id: Option<&str>, suppressed: bool) {
    let bounds = Bounds {
        x: 10.0,
        y: 10.0,
        width: 400.0,
        height: 300.0,
    };
    tauri::async_runtime::block_on(browser_present(
        app.handle().clone(),
        app.state(),
        revision,
        task_id.map(str::to_owned),
        bounds,
        suppressed,
    ))
    .unwrap();
}

fn act(app: &App<MockRuntime>, task_id: &str, action: BrowserAction) {
    let (handle, state) = (app.handle().clone(), app.state());
    tauri::async_runtime::block_on(browser_act(handle, state, task_id.into(), action)).unwrap();
}

fn url(app: &App<MockRuntime>, task_id: &str) -> Option<String> {
    let (handle, state) = (app.handle().clone(), app.state());
    tauri::async_runtime::block_on(browser_url(handle, state, task_id.into())).unwrap()
}

fn close(app: &App<MockRuntime>, task_id: &str) {
    let (handle, state) = (app.handle().clone(), app.state());
    tauri::async_runtime::block_on(browser_close(handle, state, task_id.into())).unwrap();
}

fn label(app: &App<MockRuntime>, task_id: &str) -> Option<String> {
    let state = app.state::<Browser>();
    let pages = state.0.lock().unwrap();
    let view = pages.by_task.get(task_id)?.view.as_ref()?;
    Some(view.label.clone())
}

fn shown(app: &App<MockRuntime>) -> Option<String> {
    app.state::<Browser>().0.lock().unwrap().shown.clone()
}

fn loads(app: &App<MockRuntime>, task_id: &str) -> Arc<Loads> {
    let state = app.state::<Browser>();
    let pages = state.0.lock().unwrap();
    let view = pages.by_task[task_id].view.as_ref().unwrap();
    view.loads.clone()
}

fn wait_until(condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition() {
        assert!(Instant::now() < deadline, "the condition never held");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn answer(app: &App<MockRuntime>, task_id: &str) {
    page_loaded(app.handle(), &loads(app, task_id));
    wait_until(|| shown(app).is_some());
}

fn webview(app: &App<MockRuntime>, task_id: &str) -> Webview<MockRuntime> {
    app.get_webview(&label(app, task_id).unwrap()).unwrap()
}

#[test]
fn a_page_shows_over_its_panel_once_it_answers() {
    let app = app();
    present(&app, 1, Some("a"), false);
    open(&app, "a", DOCS).unwrap();
    assert!(label(&app, "a").is_some());
    assert_eq!(shown(&app), None);

    answer(&app, "a");

    assert_eq!(shown(&app), label(&app, "a"));
}

#[test]
fn a_page_reports_where_it_is_and_whether_it_can_go_back_or_forward() {
    let app = app();
    let (sender, events) = std::sync::mpsc::channel();
    app.listen_any(PAGE_EVENT, move |event| {
        sender.send(event.payload().to_owned()).unwrap();
    });
    let state = PageState {
        url: Some(DOCS.into()),
        can_go_back: true,
        can_go_forward: false,
        loading: false,
    };
    page_moved(app.handle(), "a", &Loads::started(), state);
    let event: serde_json::Value = serde_json::from_str(&events.recv().unwrap()).unwrap();
    assert_eq!(
        event,
        serde_json::json!({
            "taskId": "a", "url": DOCS, "canGoBack": true, "canGoForward": false, "failed": true
        })
    );
}

#[test]
fn a_page_loads_only_when_its_task_is_open() {
    let app = app();
    open(&app, "a", DOCS).unwrap();
    assert_eq!(label(&app, "a"), None);
    assert_eq!(url(&app, "a").as_deref(), Some(DOCS));
    act(&app, "a", BrowserAction::Reload);
    open(&app, "a", "https://example.com/other").unwrap();
    present(&app, 1, Some("a"), false);
    assert!(label(&app, "a").is_some());
    assert_eq!(url(&app, "a").as_deref(), Some("https://example.com/other"));
}

#[test]
fn modals_and_other_tasks_hide_the_page_without_closing_it() {
    let app = app();
    present(&app, 1, Some("a"), false);
    open(&app, "a", DOCS).unwrap();
    answer(&app, "a");
    let page = label(&app, "a");
    present(&app, 2, Some("a"), true);
    assert_eq!(shown(&app), None);
    present(&app, 3, Some("b"), false);
    assert_eq!(shown(&app), None);
    present(&app, 2, Some("a"), false);
    assert_eq!(shown(&app), None);
    present(&app, 4, Some("a"), false);
    assert_eq!(shown(&app), page);
}

#[test]
fn a_load_fails_when_it_ends_without_an_answer() {
    let app = app();
    let loads = Loads::started();
    assert!(!loads.failed(true));
    page_loaded(app.handle(), &loads);
    assert!(!loads.failed(true));
    assert!(!loads.failed(false));
    assert!(!loads.failed(true));
    assert!(loads.failed(false));
    page_loaded(app.handle(), &loads);
    assert!(!loads.failed(false));
}

#[test]
fn downloads_go_to_the_default_browser() {
    let opened = std::cell::RefCell::new(Vec::new());
    let mut destination = "file.zip".into();
    for url in ["https://example.com/file.zip", "blob:https://example.com/1"] {
        let event = DownloadEvent::Requested {
            url: url.parse().unwrap(),
            destination: &mut destination,
        };
        assert!(!hand_over_download(event, |url| opened
            .borrow_mut()
            .push(url.to_owned())));
    }
    let finished = DownloadEvent::Finished {
        url: DOCS.parse().unwrap(),
        path: None,
        success: false,
    };
    assert!(!hand_over_download(finished, |_| unreachable!()));
    assert_eq!(*opened.borrow(), ["https://example.com/file.zip"]);
}

#[test]
fn another_link_reuses_the_page_and_keeps_it_until_the_new_one_answers() {
    let app = app();
    present(&app, 1, Some("a"), false);
    open(&app, "a", DOCS).unwrap();
    answer(&app, "a");
    let page = label(&app, "a");
    open(&app, "a", "https://example.com/other").unwrap();
    assert_eq!(label(&app, "a"), page);
    assert_eq!(shown(&app), page);
    assert_eq!(
        webview(&app, "a").url().unwrap().as_str(),
        "https://example.com/other"
    );
}

#[test]
fn a_page_hidden_for_long_is_discarded_and_comes_back_where_it_was() {
    let app = app();
    present(&app, 1, Some("a"), false);
    open(&app, "a", DOCS).unwrap();
    answer(&app, "a");
    let moved = "https://example.com/moved";
    webview(&app, "a").navigate(moved.parse().unwrap()).unwrap();
    present(&app, 2, None, false);
    let sweep = |now| {
        let state = app.state::<Browser>();
        let mut pages = state.0.lock().unwrap();
        pages.discard_expired(app.handle(), now)
    };
    assert!(sweep(Instant::now()));
    assert!(!sweep(Instant::now() + DISCARD_AFTER));
    assert!(!sweep(Instant::now() + DISCARD_AFTER));
    assert_eq!(label(&app, "a"), None);
    present(&app, 3, Some("a"), false);
    assert!(label(&app, "a").is_some());
    assert_eq!(url(&app, "a").as_deref(), Some(moved));
}

#[test]
fn the_sweep_goes_on_until_no_page_is_loaded() {
    let app = app();
    let sweeping = || app.state::<Browser>().0.lock().unwrap().sweeping;
    present(&app, 1, Some("a"), false);
    open(&app, "a", DOCS).unwrap();
    app.state::<Browser>().0.lock().unwrap().sweeping = false;
    let sweep = discard_hidden_pages(app.handle().clone(), Duration::from_millis(1));
    let sweep = tauri::async_runtime::spawn(sweep);
    wait_until(sweeping);
    close(&app, "a");
    tauri::async_runtime::block_on(sweep).unwrap();
    assert!(!sweeping());
}

#[test]
fn toolbar_actions_reach_the_page() {
    let app = app();
    act(&app, "a", BrowserAction::Back);
    present(&app, 1, Some("a"), false);
    open(&app, "a", DOCS).unwrap();
    act(&app, "a", BrowserAction::Reload);
    assert_eq!(webview(&app, "a").url().unwrap().as_str(), DOCS);
    answer(&app, "a");
    act(&app, "a", BrowserAction::Back);
    act(&app, "a", BrowserAction::Forward);
    act(&app, "a", BrowserAction::Reload);
}

#[test]
fn closing_forgets_the_page() {
    let app = app();
    present(&app, 1, Some("a"), false);
    open(&app, "a", DOCS).unwrap();
    answer(&app, "a");
    close(&app, "a");
    close(&app, "a");
    assert_eq!(url(&app, "a"), None);
    assert_eq!(shown(&app), None);
}

#[test]
fn popups_open_in_the_same_page() {
    let app = app();
    present(&app, 1, Some("a"), false);
    open(&app, "a", DOCS).unwrap();
    let page = label(&app, "a").unwrap();
    let popup = "https://example.com/popup";
    for url in ["file:///etc/passwd", "about:blank", popup] {
        let response = open_popup(app.handle(), page.clone(), url.parse().unwrap());
        assert!(matches!(response, NewWindowResponse::Deny));
    }
    wait_until(|| webview(&app, "a").url().unwrap().as_str() == popup);
}

#[test]
fn only_web_pages_open() {
    let app = app();
    for url in ["file:///etc/passwd", "tauri://localhost/", "not a url"] {
        assert!(open(&app, "a", url).is_err(), "{url}");
    }
    assert!(!may_navigate(&"tauri://localhost/".parse().unwrap()));
    assert!(may_navigate(&"about:srcdoc".parse().unwrap()));
}
