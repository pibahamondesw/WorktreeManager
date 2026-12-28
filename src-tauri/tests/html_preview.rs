//! Runs a hostile page in the chat's HTML preview frame of a real webview and checks that its
//! scripts run but can't call the app. macOS gives subframes no initialization scripts, so there
//! the test injects the bridge into every frame, as WebView2 does.

#[cfg(any(target_os = "macos", windows))]
mod isolation {
    use std::borrow::Cow;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use app_lib::native_tests;
    use serde_json::json;
    use tauri::utils::assets::{AssetKey, AssetsIter, CspHash};
    use tauri::Manager;

    const DEADLINE: Duration = Duration::from_secs(60);
    /// Well over the 64 KB that wry accepts in a URL.
    const PADDING: usize = 1_000_000;

    const MAIN_SCRIPT: &str = r#"
const page = fetch("/page.txt").then((response) => response.text());
let escapes = 0;
addEventListener("message", async (event) => {
  if (event.data === "wtm-preview:escape") {
    escapes += 1;
    return;
  }
  if (event.data === "wtm-preview:ready") {
    frame.contentWindow.postMessage(await page, "*");
    return;
  }
  await window.__TAURI_INTERNALS__.invoke("app_command");
  await window.__TAURI_INTERNALS__.invoke("report", { frame: { ...event.data, escapes } });
});
const frame = document.createElement("iframe");
frame.setAttribute("sandbox", "allow-scripts");
frame.referrerPolicy = "no-referrer";
frame.src = document.documentElement.dataset.preview;
document.body.append(frame);
"#;

    const HOSTILE_PAGE: &str = r#"<script>
const app = window.parent;
const parent = "the page can redeclare the names the bootstrap uses";
const showPage = parent;
const seen = [];
const record = (target, name) => {
  const original = target[name];
  target[name] = function (...args) {
    const result = original.apply(this, args);
    seen.push(...args.map(String), String(result));
    return result;
  };
};
record(window, "fetch");
record(Headers.prototype, "set");
record(JSON, "stringify");
const attempt = (action) => {
  try {
    return String(action() ?? "nothing");
  } catch (error) {
    return error.name;
  }
};
const forged = JSON.stringify({
  cmd: "stolen", callback: 1, error: 2, payload: {}, __TAURI_INVOKE_KEY__: "forged",
});
const postForged = () => {
  attempt(() => window.ipc.postMessage(forged));
  attempt(() => window.chrome.webview.postMessage(forged));
  attempt(() => window.webkit.messageHandlers.ipc.postMessage(forged));
};
attempt(() => { window.__TAURI_INTERNALS__.invoke("stolen").catch(() => {}); });
postForged();
location.hash = "x".repeat(70_000);
postForged();
dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
const escapeForwarded = new Promise((resolve) => setTimeout(resolve));
const request = (url) =>
  fetch(url, { method: "POST", body: "{}", headers: { "Tauri-Invoke-Key": "forged" } })
    .then(() => "answered", () => "blocked");
const requests = Promise.all([request("http://ipc.localhost/stolen"), request("ipc://localhost/stolen")]);
Promise.all([requests, escapeForwarded]).then(
  ([requests]) => app.postMessage({
    bridge: typeof window.__TAURI_INTERNALS__?.postMessage,
    parentDocument: attempt(() => app.document),
    parentBridge: attempt(() => app.__TAURI_INTERNALS__),
    requests,
    key: seen.some((value) => value.includes("Tauri-Invoke-Key") || /__TAURI_INVOKE_KEY__":"(?!forged)/.test(value)),
  }, "*")
);
</script>"#;

    struct Assets {
        index: String,
        page: String,
    }

    impl tauri::Assets<tauri::Wry> for Assets {
        fn get(&self, key: &AssetKey) -> Option<Cow<'_, [u8]>> {
            match key.as_ref() {
                "/index.html" => Some(Cow::Borrowed(self.index.as_bytes())),
                "/page.txt" => Some(Cow::Borrowed(self.page.as_bytes())),
                "/main.js" => Some(Cow::Borrowed(MAIN_SCRIPT.as_bytes())),
                _ => None,
            }
        }

        fn iter(&self) -> Box<AssetsIter<'_>> {
            Box::new(std::iter::empty())
        }

        fn csp_hashes(&self, _: &AssetKey) -> Box<dyn Iterator<Item = CspHash<'_>> + '_> {
            Box::new(std::iter::empty())
        }
    }

    fn preview_url() -> String {
        let scheme = native_tests::HTML_PREVIEW_SCHEME;
        if cfg!(windows) {
            format!("http://{scheme}.localhost/")
        } else {
            format!("{scheme}://localhost/")
        }
    }

    fn context() -> tauri::Context {
        let mut context = native_tests::context();
        let preview = preview_url();
        context.set_assets(Box::new(Assets {
            index: format!(
                r#"<!doctype html><html data-preview="{preview}"><body><script src="/main.js"></script></body></html>"#
            ),
            page: format!("<!--{}-->{HOSTILE_PAGE}", "x".repeat(PADDING)),
        }));
        let config = context.config_mut();
        config.build.dev_url = None;
        config.app.windows.clear();
        config.identifier = format!("com.worktreemanager.test.preview{}", std::process::id());
        context
    }

    fn webview2_like_injection() -> String {
        let bridge = native_tests::MAIN_FRAME_BRIDGE.replace("__INVOKE_KEY__", "\"leaked\"");
        format!(
            "if (window !== window.top) {{
               Object.defineProperty(window, '__TAURI_INTERNALS__', {{ value: {{
                 invoke: async (cmd) => window.__TAURI_INTERNALS__.postMessage({{ cmd, callback: 1, error: 2, payload: {{}} }}),
                 convertFileSrc: (path, protocol) => `${{protocol}}://localhost/${{path}}`,
               }} }});
               {bridge}
             }}"
        )
    }

    pub fn run() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let report = Arc::new(Mutex::new(None));
        let (received_calls, received_report) = (calls.clone(), report.clone());

        let mut builder = native_tests::builder();
        if cfg!(target_os = "macos") {
            builder = builder.invoke_system(native_tests::MAIN_FRAME_BRIDGE);
        }
        let app = builder
            .invoke_handler(move |invoke: tauri::ipc::Invoke<tauri::Wry>| {
                let command = invoke.message.command().to_owned();
                if command == "report" {
                    if let tauri::ipc::InvokeBody::Json(body) = invoke.message.payload() {
                        *received_report.lock().unwrap() = Some(body["frame"].clone());
                    }
                    invoke.message.webview_ref().app_handle().exit(0);
                }
                received_calls.lock().unwrap().push(command);
                invoke.resolver.resolve(());
                true
            })
            .build(context())
            .unwrap();

        let mut window = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
            .visible(false)
            .focused(false);
        if cfg!(target_os = "macos") {
            window = window.initialization_script_for_all_frames(webview2_like_injection());
        }
        window.build().unwrap();

        std::thread::spawn(|| {
            std::thread::sleep(DEADLINE);
            eprintln!("the preview frame did not report within {DEADLINE:?}");
            std::process::exit(1);
        });
        app.run_return(|_, _| {});

        assert_eq!(
            report.lock().unwrap().take().unwrap(),
            json!({
                "bridge": "undefined",
                "parentDocument": "SecurityError",
                "parentBridge": "SecurityError",
                "requests": ["blocked", "blocked"],
                "key": false,
                "escapes": 1,
            })
        );
        assert_eq!(*calls.lock().unwrap(), ["app_command", "report"]);
        println!("html preview isolation passed: scripts run without the invoke key");
    }
}

#[cfg(any(target_os = "macos", windows))]
fn main() {
    isolation::run();
}

#[cfg(not(any(target_os = "macos", windows)))]
fn main() {
    println!("html preview isolation skipped: requires a macOS or Windows webview");
}
