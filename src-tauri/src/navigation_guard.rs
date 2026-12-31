//! Keeps the main webview on the app: a link that nothing handles would replace the whole
//! interface with its page.

use tauri::plugin::{Builder, TauriPlugin};
use tauri::{Manager, Runtime, Url, Webview};

const APP_HOSTS: [&str; 2] = ["tauri.localhost", "wtm-preview.localhost"];

fn stays_in_app(url: &Url, dev_url: Option<&Url>) -> bool {
    !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_some_and(|host| APP_HOSTS.contains(&host))
        || dev_url.is_some_and(|dev_url| dev_url.origin() == url.origin())
}

fn may_navigate<R: Runtime>(webview: &Webview<R>, url: &Url) -> bool {
    let dev_url = webview.config().build.dev_url.as_ref();
    webview.label() != "main" || stays_in_app(url, dev_url.filter(|_| tauri::is_dev()))
}

pub fn plugin<R: Runtime>() -> TauriPlugin<R> {
    Builder::new("navigation-guard")
        .on_navigation(may_navigate)
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stays(url: &str, dev_url: Option<&str>) -> bool {
        let dev_url = dev_url.map(|url| url.parse().unwrap());
        stays_in_app(&url.parse().unwrap(), dev_url.as_ref())
    }

    #[test]
    fn only_the_main_webview_is_kept_on_the_app() {
        let app = tauri::test::mock_builder()
            .plugin(plugin())
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        let url = "https://example.com/".parse().unwrap();
        for (label, expected) in [("main", false), ("browser-1", true)] {
            let window = tauri::WebviewWindowBuilder::new(&app, label, Default::default())
                .build()
                .unwrap();
            assert_eq!(may_navigate(window.as_ref(), &url), expected);
        }
    }

    #[test]
    fn the_app_and_its_previews_load() {
        for url in [
            "tauri://localhost/",
            "http://tauri.localhost/",
            "wtm-preview://localhost/",
            "http://wtm-preview.localhost/",
            "about:blank",
        ] {
            assert!(stays(url, None), "{url}");
        }
    }

    #[test]
    fn other_pages_never_replace_the_app() {
        assert!(!stays("https://example.com/", None));
        assert!(!stays("http://localhost:3000/", None));
        assert!(!stays("https://tauri.localhost.example.com/", None));
    }

    #[test]
    fn only_the_development_server_loads_besides_the_app() {
        let dev_url = Some("http://localhost:5173/");
        assert!(stays("http://localhost:5173/index.html", dev_url));
        assert!(!stays("http://localhost:3000/", dev_url));
    }
}
