//! Follows where a page is and whether it can go back or forward, as the system webview reports
//! it, so moves a page makes without loading count too.

use serde::Serialize;

pub use system::{follow, go, unfollow, user_agent};

#[derive(Clone, Copy)]
pub enum Direction {
    Back,
    Forward,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PageState {
    /// Missing while no page has loaded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    /// Only macOS tells when a load ends. Windows shows its own page for the ones that fail.
    #[serde(skip)]
    pub loading: bool,
}

#[cfg(target_os = "macos")]
mod system {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::ffi::c_void;

    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, NSObject};
    use objc2::{define_class, msg_send, AllocAnyThread, DefinedClass};
    use objc2_foundation::{ns_string, NSString};
    use tauri::{Runtime, Webview};

    use super::{Direction, PageState};

    struct Followed {
        page: Retained<AnyObject>,
        changed: Box<dyn Fn(PageState)>,
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[name = "WTMPageObserver"]
        #[ivars = Followed]
        struct PageObserver;

        impl PageObserver {
            #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
            fn observe(
                &self,
                _key: *mut AnyObject,
                _object: *mut AnyObject,
                _change: *mut AnyObject,
                _context: *mut c_void,
            ) {
                self.report();
            }
        }
    );

    thread_local! {
        /// Only the main thread, where webviews live, adds and removes observers.
        static OBSERVERS: RefCell<HashMap<String, Retained<PageObserver>>> = RefCell::default();
    }

    fn observed_keys() -> [&'static NSString; 4] {
        [
            ns_string!("URL"),
            ns_string!("canGoBack"),
            ns_string!("canGoForward"),
            ns_string!("loading"),
        ]
    }

    impl PageObserver {
        fn new(page: Retained<AnyObject>, changed: Box<dyn Fn(PageState)>) -> Retained<Self> {
            let observer = Self::alloc().set_ivars(Followed { page, changed });
            let observer: Retained<Self> = unsafe { msg_send![super(observer), init] };
            for key in observed_keys() {
                let _: () = unsafe {
                    msg_send![
                        &*observer.ivars().page,
                        addObserver: &*observer,
                        forKeyPath: key,
                        options: 0usize,
                        context: std::ptr::null_mut::<c_void>()
                    ]
                };
            }
            observer
        }

        fn report(&self) {
            let Followed { page, changed } = self.ivars();
            let url: Option<Retained<AnyObject>> = unsafe { msg_send![&**page, URL] };
            let address = url.map(|url| {
                let address: Retained<NSString> = unsafe { msg_send![&*url, absoluteString] };
                address.to_string()
            });
            changed(PageState {
                url: address,
                can_go_back: unsafe { msg_send![&**page, canGoBack] },
                can_go_forward: unsafe { msg_send![&**page, canGoForward] },
                loading: unsafe { msg_send![&**page, isLoading] },
            });
        }

        fn stop(&self) {
            for key in observed_keys() {
                let _: () = unsafe {
                    msg_send![&*self.ivars().page, removeObserver: self, forKeyPath: key]
                };
            }
        }
    }

    pub fn follow<R: Runtime>(
        webview: &Webview<R>,
        changed: impl Fn(PageState) + Send + 'static,
    ) -> tauri::Result<()> {
        let label = webview.label().to_owned();
        webview.with_webview(move |platform| {
            let page = unsafe { Retained::retain(platform.inner().cast::<AnyObject>()) };
            let Some(page) = page else { return };
            let observer = PageObserver::new(page, Box::new(changed));
            observer.report();
            OBSERVERS.with_borrow_mut(|observers| observers.insert(label, observer));
        })
    }

    pub fn unfollow<R: Runtime>(webview: &Webview<R>) -> tauri::Result<()> {
        let label = webview.label().to_owned();
        webview.with_webview(move |_| {
            if let Some(observer) = OBSERVERS.with_borrow_mut(|all| all.remove(&label)) {
                observer.stop();
            }
        })
    }

    pub fn go<R: Runtime>(webview: &Webview<R>, direction: Direction) -> tauri::Result<()> {
        webview.with_webview(move |platform| unsafe {
            let page = &*platform.inner().cast::<AnyObject>();
            let _: Option<Retained<AnyObject>> = match direction {
                Direction::Back => msg_send![page, goBack],
                Direction::Forward => msg_send![page, goForward],
            };
        })
    }

    /// The system webview is Safari's engine but does not say which version, so sites take it for
    /// an old browser and serve reduced pages. This is what the installed Safari says.
    pub fn user_agent() -> Option<String> {
        let version = safari_version()?;
        Some(format!(
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/{version} Safari/605.1.15"
        ))
    }

    fn safari_version() -> Option<String> {
        let bundles = AnyClass::get(c"NSBundle")?;
        let path = ns_string!("/Applications/Safari.app");
        let key = ns_string!("CFBundleShortVersionString");
        let safari: Option<Retained<AnyObject>> =
            unsafe { msg_send![bundles, bundleWithPath: path] };
        let version: Option<Retained<NSString>> =
            unsafe { msg_send![&*safari?, objectForInfoDictionaryKey: key] };
        Some(version?.to_string())
    }
}

#[cfg(windows)]
mod system {
    use tauri::{Runtime, Webview};
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2;
    use webview2_com::{take_pwstr, HistoryChangedEventHandler, SourceChangedEventHandler};
    use windows::core::{BOOL, PWSTR};

    use super::{Direction, PageState};

    fn state(page: &ICoreWebView2) -> windows::core::Result<PageState> {
        let mut url = PWSTR::null();
        let (mut back, mut forward) = (BOOL::default(), BOOL::default());
        unsafe {
            page.Source(&mut url)?;
            page.CanGoBack(&mut back)?;
            page.CanGoForward(&mut forward)?;
        }
        Ok(PageState {
            url: Some(take_pwstr(url)),
            can_go_back: back.as_bool(),
            can_go_forward: forward.as_bool(),
            loading: true,
        })
    }

    pub fn follow<R: Runtime>(
        webview: &Webview<R>,
        changed: impl Fn(PageState) + Send + 'static,
    ) -> tauri::Result<()> {
        webview.with_webview(move |platform| {
            let changed = std::rc::Rc::new(changed);
            let moved = changed.clone();
            let history = HistoryChangedEventHandler::create(Box::new(move |page, _| {
                page.map_or(Ok(()), |page| state(&page).map(|state| changed(state)))
            }));
            let source = SourceChangedEventHandler::create(Box::new(move |page, _| {
                page.map_or(Ok(()), |page| state(&page).map(|state| moved(state)))
            }));
            let mut token = 0;
            unsafe {
                if let Ok(page) = platform.controller().CoreWebView2() {
                    let _ = page.add_HistoryChanged(&history, &mut token);
                    let _ = page.add_SourceChanged(&source, &mut token);
                }
            }
        })
    }

    /// The handlers belong to the webview and go away with it.
    pub fn unfollow<R: Runtime>(_: &Webview<R>) -> tauri::Result<()> {
        Ok(())
    }

    pub fn go<R: Runtime>(webview: &Webview<R>, direction: Direction) -> tauri::Result<()> {
        webview.with_webview(move |platform| unsafe {
            if let Ok(page) = platform.controller().CoreWebView2() {
                let _ = match direction {
                    Direction::Back => page.GoBack(),
                    Direction::Forward => page.GoForward(),
                };
            }
        })
    }

    pub fn user_agent() -> Option<String> {
        None
    }
}

/// The app does not ship for other systems; this only lets it build there.
#[cfg(not(any(target_os = "macos", windows)))]
mod system {
    use tauri::{Runtime, Webview};

    use super::{Direction, PageState};

    pub fn follow<R: Runtime>(
        _: &Webview<R>,
        _: impl Fn(PageState) + Send + 'static,
    ) -> tauri::Result<()> {
        Ok(())
    }

    pub fn unfollow<R: Runtime>(_: &Webview<R>) -> tauri::Result<()> {
        Ok(())
    }

    pub fn go<R: Runtime>(webview: &Webview<R>, direction: Direction) -> tauri::Result<()> {
        webview.eval(match direction {
            Direction::Back => "history.back()",
            Direction::Forward => "history.forward()",
        })
    }

    pub fn user_agent() -> Option<String> {
        None
    }
}

/// Goes through two pages of the real webview and checks what is reported at each. `wait_title`
/// returns once the page with that title has loaded.
#[cfg(all(debug_assertions, target_os = "macos"))]
pub fn native_test_history(webview: &tauri::Webview, wait_title: impl Fn(&tauri::Webview, &str)) {
    use std::sync::{Arc, Mutex};

    assert!(user_agent().unwrap().contains(" Safari/"));
    let last = Arc::new(Mutex::new(None::<PageState>));
    let reported = last.clone();
    follow(webview, move |state| {
        reported.lock().unwrap().replace(state);
    })
    .unwrap();
    let visit = |title: &str| {
        let page = format!("data:text/html,<title>{title}</title>");
        webview.navigate(page.parse().unwrap()).unwrap();
        wait_title(webview, title);
    };
    let assert_at = |title: &str, back: bool, forward: bool| {
        wait_title(webview, title);
        let state = last.lock().unwrap().take().unwrap();
        assert!(state.url.as_ref().unwrap().contains(title), "{state:?}");
        assert_eq!((state.can_go_back, state.can_go_forward), (back, forward));
    };
    visit("one");
    assert_at("one", false, false);
    visit("two");
    assert_at("two", true, false);
    go(webview, Direction::Back).unwrap();
    assert_at("one", false, true);
    go(webview, Direction::Forward).unwrap();
    assert_at("two", true, false);
    unfollow(webview).unwrap();
    go(webview, Direction::Back).unwrap();
    wait_title(webview, "one");
    assert!(last.lock().unwrap().is_none());
}
