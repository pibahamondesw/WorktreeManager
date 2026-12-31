//! Serves chat HTML previews from their own origin so their scripts run under the preview CSP
//! instead of the app's. Tauri treats every registered scheme as a local origin for IPC, so the
//! isolation from the app relies on the frame never getting `allow-same-origin` and on the main
//! window never navigating here: only the main frame receives Tauri's invoke key. Tauri runs its
//! initialization scripts in every webview, web pages included, and WebView2 in every frame, so
//! [`main_frame_bridge`] replaces the one that holds the key and does nothing outside the app.

use tauri::http::{header, Method, Request, Response, StatusCode};
use tauri::Url;

pub const SCHEME: &str = "wtm-preview";

const MAIN_FRAME_BRIDGE: &str = include_str!("main_frame_bridge.js");

#[cfg(windows)]
const INSTALLED_ORIGIN: &str = "http://tauri.localhost";
#[cfg(not(windows))]
const INSTALLED_ORIGIN: &str = "tauri://localhost";

/// Tauri's bridge, for the pages at the address the app itself loads from.
pub fn main_frame_bridge(dev_url: Option<&Url>) -> String {
    let dev_origin = dev_url.map(|url| url.origin().ascii_serialization());
    let origin = dev_origin.as_deref().unwrap_or(INSTALLED_ORIGIN);
    MAIN_FRAME_BRIDGE.replace("__APP_ORIGIN__", &format!("{origin:?}"))
}

const PREVIEW_CSP: &str = "sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline' https://cdn.jsdelivr.net; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src data: blob:; form-action 'none'; base-uri 'none'";

/// The page asks the app for its content, which has no size limit there: wry rejects URLs over
/// 64 KB. `document.open` drops the listeners, so the Escape one is added after it, but keeps the
/// globals, so the block hides these from the page, which may also redeclare `parent`. Escape keys
/// the page leaves unhandled, checked once every page listener ran, go to the app, which only
/// accepts them from its own frame, so full screen closes while the page has focus.
const BOOTSTRAP: &str = r#"<!doctype html><meta charset="utf-8"><script>
{
  const app = parent;
  const forwardEscape = (event) => {
    if (event.key !== "Escape" || event.isComposing) return;
    setTimeout(() => event.defaultPrevented || app.postMessage("wtm-preview:escape", "*"));
  };
  const showPage = (event) => {
    if (event.source !== app) return;
    removeEventListener("message", showPage);
    document.open();
    addEventListener("keydown", forwardEscape);
    document.write(event.data);
    document.close();
  };
  addEventListener("message", showPage);
  app.postMessage("wtm-preview:ready", "*");
}
</script>"#;

pub fn respond(request: &Request<Vec<u8>>) -> Response<Vec<u8>> {
    let response = Response::builder()
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::REFERRER_POLICY, "no-referrer");
    let response = if request.method() == Method::GET {
        response
            .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
            .header(header::CONTENT_SECURITY_POLICY, PREVIEW_CSP)
            .body(BOOTSTRAP.as_bytes().to_vec())
    } else {
        response
            .status(StatusCode::METHOD_NOT_ALLOWED)
            .body(Vec::new())
    };
    response.expect("static response parts are valid")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(method: Method, uri: &str) -> Request<Vec<u8>> {
        Request::builder()
            .method(method)
            .uri(uri)
            .body(Vec::new())
            .unwrap()
    }

    fn header_value(response: &Response<Vec<u8>>, name: header::HeaderName) -> &str {
        response.headers()[name].to_str().unwrap()
    }

    #[test]
    fn serves_the_bootstrap_with_the_preview_policy_for_any_path() {
        for uri in [
            "wtm-preview://localhost/",
            "http://wtm-preview.localhost/anything?query=1",
        ] {
            let response = respond(&request(Method::GET, uri));

            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.body(), BOOTSTRAP.as_bytes());
            assert_eq!(
                header_value(&response, header::CONTENT_TYPE),
                "text/html; charset=utf-8"
            );
            assert_eq!(header_value(&response, header::CACHE_CONTROL), "no-store");
            assert_eq!(
                header_value(&response, header::X_CONTENT_TYPE_OPTIONS),
                "nosniff"
            );
        }
    }

    #[test]
    fn preview_policy_keeps_the_page_opaque_and_offline() {
        let response = respond(&request(Method::GET, "wtm-preview://localhost/"));

        let directives: Vec<&str> = header_value(&response, header::CONTENT_SECURITY_POLICY)
            .split("; ")
            .collect();
        assert_eq!(
            directives,
            [
                "sandbox allow-scripts",
                "default-src 'none'",
                "script-src 'unsafe-inline' https://cdn.jsdelivr.net",
                "style-src 'unsafe-inline'",
                "img-src data: blob:",
                "font-src data:",
                "media-src data: blob:",
                "form-action 'none'",
                "base-uri 'none'",
            ]
        );
    }

    #[test]
    fn bootstrap_forwards_unhandled_escape_keys_to_the_app() {
        assert!(BOOTSTRAP.contains(
            r#"setTimeout(() => event.defaultPrevented || app.postMessage("wtm-preview:escape", "*"))"#
        ));
    }

    #[test]
    fn bootstrap_shows_only_the_page_the_app_sends() {
        assert!(BOOTSTRAP.contains(r#"app.postMessage("wtm-preview:ready", "*")"#));
        assert!(BOOTSTRAP.contains("if (event.source !== app) return;"));
    }

    #[test]
    fn rejects_methods_other_than_get() {
        let response = respond(&request(Method::POST, "wtm-preview://localhost/"));

        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert!(response.body().is_empty());
        assert!(!response
            .headers()
            .contains_key(header::CONTENT_SECURITY_POLICY));
    }

    #[test]
    fn bridge_keeps_the_invoke_key_out_of_subframes() {
        let guard = MAIN_FRAME_BRIDGE
            .find("if (window !== window.top) return")
            .unwrap();
        let key = MAIN_FRAME_BRIDGE.find("__INVOKE_KEY__").unwrap();

        assert!(guard < key);
        assert_eq!(MAIN_FRAME_BRIDGE.matches("__INVOKE_KEY__").count(), 1);
    }

    #[test]
    fn bridge_runs_only_where_the_app_loads_from() {
        let dev_url = "http://localhost:5173/index.html".parse().unwrap();
        assert!(
            main_frame_bridge(Some(&dev_url)).contains(r#"!== "http://localhost:5173") return"#)
        );
        assert!(main_frame_bridge(None).contains(&format!("!== {INSTALLED_ORIGIN:?}) return")));
    }

    #[test]
    fn bridge_matches_the_tauri_version_it_was_copied_from() {
        let source = format!("scripts/ipc-protocol.js of tauri {} ", tauri::VERSION);

        assert!(
            MAIN_FRAME_BRIDGE.contains(&source),
            "Port the changes of tauri's scripts/ipc-protocol.js to main_frame_bridge.js, check that no other initialization script holds the invoke key and update the version it names"
        );
    }

    fn app_csp_directives() -> Vec<String> {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        config["app"]["security"]["csp"]
            .as_str()
            .unwrap()
            .split("; ")
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn app_policy_frames_only_the_preview_protocol_and_adds_no_scripts() {
        let directives = app_csp_directives();

        assert!(
            directives.contains(&"frame-src wtm-preview: http://wtm-preview.localhost".to_owned())
        );
        assert!(!directives.iter().any(|d| d.starts_with("script-src")));
    }

    #[test]
    fn capabilities_stay_on_the_main_webview_without_remote_origins() {
        let capability: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/default.json")).unwrap();

        assert_eq!(capability["webviews"], serde_json::json!(["main"]));
        assert!(capability.get("remote").is_none());
    }
}
