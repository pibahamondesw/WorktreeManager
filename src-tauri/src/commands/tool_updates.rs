//! Whether the CLIs the app runs have a newer release, and updating them in place.
//!
//! How a tool updates depends on how it was installed, which its resolved executable path tells:
//! a Homebrew formula or cask, a global npm, pnpm or Bun package, or Claude Code's own installer.
//! The newest release comes from the same source the update installs from, so the app never
//! offers an update the command can't deliver. A tool installed any other way is reported
//! without a latest version.

use std::io;
use std::path::Path;
use std::process::{Output, Stdio};
use std::time::Duration;

use serde_json::Value;

use crate::commands::doctor::{outside_projects, probe_clis, CliProbe};
use crate::commands::login_shell::LoginShell;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq)]
enum InstallSource {
    BrewFormula(String),
    BrewCask(String),
    Package { manager: &'static str, name: String },
    ClaudeInstaller,
}

#[derive(serde::Serialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ToolUpdate {
    pub name: String,
    pub installed: Option<String>,
    pub latest: Option<String>,
    /// The command that updates the tool, when the app knows how it was installed.
    pub command: Option<String>,
    pub available: bool,
}

struct Registries {
    brew: String,
    npm: String,
}

impl Registries {
    fn public() -> Self {
        Self {
            brew: "https://formulae.brew.sh/api".to_string(),
            npm: "https://registry.npmjs.org".to_string(),
        }
    }
}

#[tauri::command]
pub async fn tool_updates_check(clis: Vec<String>) -> Result<Vec<ToolUpdate>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        check_updates(
            &probe_clis(&clis),
            &Registries::public(),
            &outside_projects(),
        )
    })
    .await
    .map_err(|e| format!("Update check failed: {e}"))
}

#[tauri::command]
pub async fn tool_update(name: String) -> Result<ToolUpdate, String> {
    tauri::async_runtime::spawn_blocking(move || {
        update_tool(
            &name,
            probe_clis,
            &Registries::public(),
            &outside_projects(),
            run_in_login_shell,
        )
    })
    .await
    .map_err(|e| format!("Update failed: {e}"))?
}

fn check_updates(probes: &[CliProbe], registries: &Registries, home: &Path) -> Vec<ToolUpdate> {
    let client = reqwest::blocking::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .user_agent("WorktreeManager")
        .build()
        .unwrap_or_default();
    std::thread::scope(|scope| {
        let checks: Vec<_> = probes
            .iter()
            .map(|probe| scope.spawn(|| check_one(probe, &client, registries, home)))
            .collect();
        checks
            .into_iter()
            .map(|check| check.join().unwrap())
            .collect()
    })
}

fn check_one(
    probe: &CliProbe,
    client: &reqwest::blocking::Client,
    registries: &Registries,
    home: &Path,
) -> ToolUpdate {
    let installed = probe.version.as_deref().and_then(version_number);
    let source = source_of(probe);
    let latest = source
        .as_ref()
        .and_then(|source| latest_version(source, client, registries, home));
    let available = matches!((&installed, &latest), (Some(i), Some(l)) if is_newer(l, i));
    ToolUpdate {
        name: probe.name.clone(),
        installed,
        latest,
        command: source.map(|source| update_args(&source).join(" ")),
        available,
    }
}

fn source_of(probe: &CliProbe) -> Option<InstallSource> {
    let path = probe.path.as_deref()?;
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.into());
    install_source(&probe.name, &resolved.to_string_lossy())
}

fn install_source(name: &str, resolved: &str) -> Option<InstallSource> {
    let path = resolved.replace('\\', "/");
    if let Some((keg, formula)) = brew_install(&path, "/Cellar/", 2) {
        let receipt = format!("{keg}/INSTALL_RECEIPT.json");
        return installed_from(&receipt, "homebrew/core")
            .then_some(InstallSource::BrewFormula(formula));
    }
    if let Some((root, cask)) = brew_install(&path, "/Caskroom/", 1) {
        let receipt = format!("{root}/.metadata/INSTALL_RECEIPT.json");
        return installed_from(&receipt, "homebrew/cask").then_some(InstallSource::BrewCask(cask));
    }
    if let Some((prefix, package)) = global_package(&path) {
        // A Corepack shim runs the version each project pins; there is no global copy to update.
        if package == "corepack" && name != "corepack" {
            return None;
        }
        return Some(InstallSource::Package {
            manager: package_manager(prefix),
            name: package,
        });
    }
    (name == "claude" && path.contains("/claude/versions/"))
        .then_some(InstallSource::ClaudeInstaller)
}

/// The directory `depth` segments past `marker` (a formula's keg, a cask's root) and the name
/// that follows the marker.
fn brew_install(path: &str, marker: &str, depth: usize) -> Option<(String, String)> {
    let start = path.find(marker)? + marker.len();
    let segments: Vec<&str> = path[start..].split('/').take(depth).collect();
    if segments.len() < depth || segments.iter().any(|segment| segment.is_empty()) {
        return None;
    }
    Some((
        format!("{}{}", &path[..start], segments.join("/")),
        segments[0].to_string(),
    ))
}

/// Taps can reuse a name from Homebrew's official taps, whose API would then report another
/// tool's releases.
fn installed_from(receipt: &str, tap: &str) -> bool {
    std::fs::read_to_string(receipt)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .is_some_and(|receipt| receipt.pointer("/source/tap").and_then(Value::as_str) == Some(tap))
}

/// The global directory and the outermost package, the one installed globally; its
/// dependencies nest further in.
fn global_package(path: &str) -> Option<(&str, String)> {
    let marker = "/node_modules/";
    let start = path.find(marker)?;
    let mut segments = path[start + marker.len()..].split('/');
    let first = segments
        .next()
        .filter(|segment| !segment.is_empty() && !segment.starts_with('.'))?;
    if !first.starts_with('@') {
        return Some((&path[..start], first.to_string()));
    }
    let scoped = segments.next().filter(|segment| !segment.is_empty())?;
    Some((&path[..start], format!("{first}/{scoped}")))
}

fn package_manager(global_dir: &str) -> &'static str {
    if global_dir.contains("/pnpm/global/") {
        "pnpm"
    } else if global_dir.contains("/.bun/install/global") {
        "bun"
    } else {
        "npm"
    }
}

fn update_args(source: &InstallSource) -> Vec<String> {
    let strings = |args: &[&str]| args.iter().map(|arg| arg.to_string()).collect();
    match source {
        InstallSource::BrewFormula(formula) => strings(&["brew", "upgrade", formula]),
        InstallSource::BrewCask(cask) => strings(&["brew", "upgrade", "--cask", cask]),
        InstallSource::Package { manager, name } => {
            let install = if *manager == "npm" { "install" } else { "add" };
            strings(&[manager, install, "-g", &format!("{name}@latest")])
        }
        InstallSource::ClaudeInstaller => strings(&["claude", "update"]),
    }
}

fn latest_version(
    source: &InstallSource,
    client: &reqwest::blocking::Client,
    registries: &Registries,
    home: &Path,
) -> Option<String> {
    let (url, pointer) = match source {
        InstallSource::BrewFormula(formula) => (
            format!("{}/formula/{formula}.json", registries.brew),
            "/versions/stable".to_string(),
        ),
        InstallSource::BrewCask(cask) => (
            format!("{}/cask/{cask}.json", registries.brew),
            "/version".to_string(),
        ),
        InstallSource::Package { name, .. } => (
            format!("{}/{name}/latest", registries.npm),
            "/version".to_string(),
        ),
        InstallSource::ClaudeInstaller => (
            format!(
                "{}/-/package/@anthropic-ai/claude-code/dist-tags",
                registries.npm
            ),
            format!("/{}", claude_channel(home)),
        ),
    };
    let body = client
        .get(url)
        .send()
        .ok()?
        .error_for_status()
        .ok()?
        .text()
        .ok()?;
    let release: Value = serde_json::from_str(&body).ok()?;
    version_number(release.pointer(&pointer)?.as_str()?)
}

/// Claude Code's installer updates to the release channel its settings choose.
fn claude_channel(home: &Path) -> &'static str {
    let settings = std::fs::read_to_string(home.join(".claude").join("settings.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    match settings
        .as_ref()
        .and_then(|s| s.get("autoUpdatesChannel")?.as_str())
    {
        Some("stable") => "stable",
        _ => "latest",
    }
}

/// The first dotted number in a `--version` line or a release name: `gh version 2.106.0 (…)`,
/// `v26.8.2`, a cask's `1.2.3,abcdef`.
fn version_number(text: &str) -> Option<String> {
    text.split(|c: char| c.is_whitespace() || c == ',')
        .find_map(|token| {
            let core = token.trim_start_matches('v').split(['-', '+']).next()?;
            let parts: Vec<&str> = core.split('.').collect();
            let numeric = parts
                .iter()
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()));
            (parts.len() >= 2 && numeric).then(|| core.to_string())
        })
}

fn is_newer(latest: &str, installed: &str) -> bool {
    version_parts(latest) > version_parts(installed)
}

fn version_parts(version: &str) -> Vec<u64> {
    let mut parts: Vec<u64> = version
        .split('.')
        .map(|part| part.parse().unwrap_or(0))
        .collect();
    while parts.last() == Some(&0) {
        parts.pop();
    }
    parts
}

fn update_tool(
    name: &str,
    probe: impl Fn(&[String]) -> Vec<CliProbe>,
    registries: &Registries,
    home: &Path,
    run: impl Fn(&[String]) -> io::Result<Output>,
) -> Result<ToolUpdate, String> {
    let names = [name.to_string()];
    let before = probe(&names);
    let tool = before
        .iter()
        .find(|probe| probe.path.is_some())
        .ok_or_else(|| format!("{name} is not installed."))?;
    let source = source_of(tool).ok_or_else(|| {
        format!("Can't tell how {name} was installed. Update it the way you installed it.")
    })?;
    let output =
        run(&update_args(&source)).map_err(|e| format!("Could not run the update: {e}"))?;
    if !output.status.success() {
        return Err(failure_message(&output));
    }
    check_updates(&probe(&names), registries, home)
        .pop()
        .ok_or_else(|| format!("{name} is no longer installed."))
}

fn failure_message(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let text = if stderr.trim().is_empty() {
        String::from_utf8_lossy(&output.stdout)
    } else {
        stderr
    };
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let tail = lines[lines.len().saturating_sub(5)..].join("\n");
    if tail.is_empty() {
        format!("The update failed ({}).", output.status)
    } else {
        tail
    }
}

fn run_in_login_shell(args: &[String]) -> io::Result<Output> {
    LoginShell::program(&args[0], &args[1..])
        .current_dir(outside_projects())
        .command()
        .stdin(Stdio::null())
        .output()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::process::Command;

    fn serve(routes: &'static [(&'static str, &'static str)]) -> Registries {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut request = String::new();
                BufReader::new(&stream).read_line(&mut request).unwrap();
                let path = request.split_whitespace().nth(1).unwrap_or_default();
                let (status, body) = routes
                    .iter()
                    .find(|(route, _)| *route == path)
                    .map_or(("404 Not Found", ""), |(_, body)| ("200 OK", *body));
                let answer = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(answer.as_bytes()).unwrap();
            }
        });
        Registries {
            brew: format!("{url}/brew"),
            npm: format!("{url}/npm"),
        }
    }

    const ROUTES: &[(&str, &str)] = &[
        (
            "/brew/formula/gh.json",
            r#"{"versions":{"stable":"2.106.1"}}"#,
        ),
        ("/brew/cask/codex.json", r#"{"version":"0.174.0,abc123"}"#),
        ("/npm/@openai/codex/latest", r#"{"version":"0.174.0"}"#),
        (
            "/npm/-/package/@anthropic-ai/claude-code/dist-tags",
            r#"{"stable":"2.1.332","latest":"2.1.337"}"#,
        ),
        ("/npm/broken/latest", "not json"),
    ];

    /// A Homebrew prefix whose installs carry the receipts `brew` writes.
    fn homebrew() -> &'static str {
        static PREFIX: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        PREFIX.get_or_init(|| {
            let prefix =
                std::env::temp_dir().join(format!("wtm-updates-{}-brew", std::process::id()));
            let _ = std::fs::remove_dir_all(&prefix);
            let receipt = |dir: &str, tap: Option<&str>| {
                let dir = prefix.join(dir);
                std::fs::create_dir_all(&dir).unwrap();
                let source = tap.map_or("{}".to_string(), |tap| format!(r#"{{"tap":"{tap}"}}"#));
                std::fs::write(
                    dir.join("INSTALL_RECEIPT.json"),
                    format!(r#"{{"source":{source}}}"#),
                )
                .unwrap();
            };
            receipt("Cellar/gh/2.106.0", Some("homebrew/core"));
            receipt("Cellar/gh/1", Some("homebrew/core"));
            receipt("Cellar/opencode/1.18.31", Some("someone/tap"));
            receipt("Cellar/old/1.0", None);
            receipt("Caskroom/codex/.metadata", Some("homebrew/cask"));
            receipt("Caskroom/tool/.metadata", Some("someone/tap"));
            prefix.to_string_lossy().into_owned()
        })
    }

    fn brew(path: &str) -> String {
        format!("{}/{path}", homebrew())
    }

    fn home_with_claude_settings(name: &str, settings: Option<&str>) -> PathBuf {
        let home = std::env::temp_dir().join(format!("wtm-updates-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        if let Some(settings) = settings {
            std::fs::write(home.join(".claude").join("settings.json"), settings).unwrap();
        }
        home
    }

    fn probe(name: &str, path: Option<&str>, version: Option<&str>) -> CliProbe {
        CliProbe {
            name: name.to_string(),
            path: path.map(str::to_string),
            version: version.map(str::to_string),
        }
    }

    fn latest(source: InstallSource, registries: &Registries, home: &Path) -> Option<String> {
        latest_version(&source, &reqwest::blocking::Client::new(), registries, home)
    }

    fn shell(script: &'static str) -> impl Fn(&[String]) -> io::Result<Output> {
        move |_| Command::new("sh").arg("-c").arg(script).output()
    }

    #[test]
    fn reads_the_version_number_from_version_lines() {
        assert_eq!(
            version_number("gh version 2.106.0 (2026-11-25)").as_deref(),
            Some("2.106.0")
        );
        assert_eq!(
            version_number("2.1.337 (Claude Code)").as_deref(),
            Some("2.1.337")
        );
        assert_eq!(
            version_number("codex-cli 0.171.0").as_deref(),
            Some("0.171.0")
        );
        assert_eq!(version_number("v26.8.2").as_deref(), Some("26.8.2"));
        assert_eq!(version_number("1.2.3-beta.1").as_deref(), Some("1.2.3"));
        assert_eq!(version_number("0.174.0,abc").as_deref(), Some("0.174.0"));
        assert_eq!(version_number("version 7"), None);
        assert_eq!(version_number("1..2"), None);
    }

    #[test]
    fn compares_versions_numerically() {
        assert!(is_newer("2.1.10", "2.1.9"));
        assert!(!is_newer("2.1.0", "2.1"));
        assert!(!is_newer("2.1.332", "2.1.337"));
    }

    #[test]
    fn recognizes_homebrew_installs_from_its_official_taps() {
        assert_eq!(
            install_source("gh", &brew("Cellar/gh/2.106.0/bin/gh")),
            Some(InstallSource::BrewFormula("gh".into()))
        );
        assert_eq!(
            install_source("codex", &brew("Caskroom/codex/0.171.0/bin/codex")),
            Some(InstallSource::BrewCask("codex".into()))
        );
        assert_eq!(
            install_source("opencode", &brew("Cellar/opencode/1.18.31/bin/opencode")),
            None
        );
        assert_eq!(install_source("old", &brew("Cellar/old/1.0/bin/old")), None);
        assert_eq!(install_source("tool", &brew("Caskroom/tool/1/tool")), None);
        assert_eq!(
            install_source("gone", &brew("Cellar/gone/1/bin/gone")),
            None
        );
        assert_eq!(install_source("x", "/opt/homebrew/Cellar/x"), None);
        assert_eq!(install_source("x", "/opt/homebrew/Cellar/"), None);
    }

    #[test]
    fn recognizes_global_packages_by_manager() {
        assert_eq!(
            install_source(
                "codex",
                "/usr/local/lib/node_modules/@openai/codex/bin/codex.js"
            ),
            Some(InstallSource::Package {
                manager: "npm",
                name: "@openai/codex".into()
            })
        );
        assert_eq!(
            install_source(
                "opencode",
                "/Users/me/Library/pnpm/global/5/node_modules/opencode-ai/bin/opencode"
            ),
            Some(InstallSource::Package {
                manager: "pnpm",
                name: "opencode-ai".into()
            })
        );
        assert_eq!(
            install_source(
                "tool",
                r"C:\Users\me\.bun\install\global\node_modules\tool\cli.js"
            ),
            Some(InstallSource::Package {
                manager: "bun",
                name: "tool".into()
            })
        );
        assert_eq!(
            install_source("pnpm", "/usr/local/lib/node_modules/pnpm/bin/pnpm.cjs"),
            Some(InstallSource::Package {
                manager: "npm",
                name: "pnpm".into()
            })
        );
        assert_eq!(
            install_source(
                "x",
                "/pnpm/global/5/node_modules/.pnpm/x@1/node_modules/x/x.js"
            ),
            None
        );
        assert_eq!(install_source("x", "/lib/node_modules/@scope"), None);
        assert_eq!(
            install_source("pnpm", "/usr/local/lib/node_modules/corepack/shims/pnpm"),
            None
        );
        assert_eq!(install_source("x", "/lib/node_modules/"), None);
    }

    #[test]
    fn recognizes_the_claude_installer_only_for_claude() {
        let path = "/Users/me/.local/share/claude/versions/2.1.337";
        assert_eq!(
            install_source("claude", path),
            Some(InstallSource::ClaudeInstaller)
        );
        assert_eq!(install_source("other", path), None);
        assert_eq!(install_source("git", "/usr/bin/git"), None);
    }

    #[test]
    fn builds_the_update_command_for_each_source() {
        let command = |source| update_args(&source).join(" ");
        assert_eq!(
            command(InstallSource::BrewFormula("gh".into())),
            "brew upgrade gh"
        );
        assert_eq!(
            command(InstallSource::BrewCask("codex".into())),
            "brew upgrade --cask codex"
        );
        assert_eq!(
            command(InstallSource::Package {
                manager: "npm",
                name: "@openai/codex".into()
            }),
            "npm install -g @openai/codex@latest"
        );
        assert_eq!(
            command(InstallSource::Package {
                manager: "pnpm",
                name: "opencode-ai".into()
            }),
            "pnpm add -g opencode-ai@latest"
        );
        assert_eq!(command(InstallSource::ClaudeInstaller), "claude update");
    }

    #[test]
    fn claude_follows_its_configured_release_channel() {
        let stable =
            home_with_claude_settings("stable", Some(r#"{"autoUpdatesChannel":"stable"}"#));
        let other = home_with_claude_settings("other", Some(r#"{"autoUpdatesChannel":"beta"}"#));
        let malformed = home_with_claude_settings("malformed", Some("{"));
        let none = home_with_claude_settings("none", None);
        assert_eq!(claude_channel(&stable), "stable");
        assert_eq!(claude_channel(&other), "latest");
        assert_eq!(claude_channel(&malformed), "latest");
        assert_eq!(claude_channel(&none), "latest");

        let registries = serve(ROUTES);
        assert_eq!(
            latest(InstallSource::ClaudeInstaller, &registries, &stable).as_deref(),
            Some("2.1.332")
        );
        assert_eq!(
            latest(InstallSource::ClaudeInstaller, &registries, &none).as_deref(),
            Some("2.1.337")
        );
    }

    #[test]
    fn reads_the_latest_release_from_each_registry() {
        let registries = serve(ROUTES);
        let home = Path::new("/");
        assert_eq!(
            latest(InstallSource::BrewFormula("gh".into()), &registries, home).as_deref(),
            Some("2.106.1")
        );
        assert_eq!(
            latest(InstallSource::BrewCask("codex".into()), &registries, home).as_deref(),
            Some("0.174.0")
        );
        let package = |name: &str| InstallSource::Package {
            manager: "npm",
            name: name.into(),
        };
        assert_eq!(
            latest(package("@openai/codex"), &registries, home).as_deref(),
            Some("0.174.0")
        );
        assert_eq!(latest(package("missing"), &registries, home), None);
        assert_eq!(latest(package("broken"), &registries, home), None);
    }

    #[test]
    fn reports_available_updates_only_for_known_installs() {
        let registries = serve(ROUTES);
        let updates = check_updates(
            &[
                probe(
                    "gh",
                    Some(&brew("Cellar/gh/2.106.0/bin/gh")),
                    Some("gh version 2.106.0"),
                ),
                probe(
                    "codex",
                    Some(&brew("Caskroom/codex/0.174.0/codex")),
                    Some("codex-cli 0.174.0"),
                ),
                probe("git", Some("/usr/bin/git"), Some("git version 2.50.1")),
                probe("doppler", None, None),
            ],
            &registries,
            Path::new("/"),
        );
        assert_eq!(
            updates[0],
            ToolUpdate {
                name: "gh".into(),
                installed: Some("2.106.0".into()),
                latest: Some("2.106.1".into()),
                command: Some("brew upgrade gh".into()),
                available: true,
            }
        );
        assert!(!updates[1].available);
        assert_eq!(updates[1].latest.as_deref(), Some("0.174.0"));
        assert_eq!(updates[2].command, None);
        assert_eq!(updates[2].latest, None);
        assert_eq!(updates[3].installed, None);
    }

    #[test]
    fn updating_runs_the_command_and_reports_the_new_version() {
        let registries = serve(ROUTES);
        let probes = Cell::new(0);
        let probed = |names: &[String]| {
            probes.set(probes.get() + 1);
            let version = if probes.get() == 1 {
                "gh version 2.106.0"
            } else {
                "gh version 2.106.1"
            };
            vec![probe(
                &names[0],
                Some(&brew("Cellar/gh/2.106.0/bin/gh")),
                Some(version),
            )]
        };
        let ran = std::sync::Mutex::new(Vec::new());
        let run = |args: &[String]| {
            ran.lock().unwrap().push(args.join(" "));
            Command::new("sh").arg("-c").arg("exit 0").output()
        };
        let update = update_tool("gh", probed, &registries, Path::new("/"), run).unwrap();
        assert_eq!(ran.into_inner().unwrap(), vec!["brew upgrade gh"]);
        assert_eq!(update.installed.as_deref(), Some("2.106.1"));
        assert!(!update.available);
    }

    #[test]
    fn updating_reports_the_end_of_the_failure_output() {
        let registries = serve(ROUTES);
        let probed =
            |names: &[String]| vec![probe(&names[0], Some(&brew("Cellar/gh/1/gh")), Some("1.0"))];
        let home = Path::new("/");
        let error = update_tool(
            "gh",
            probed,
            &registries,
            home,
            shell("echo nope >&2; exit 1"),
        );
        assert_eq!(error, Err("nope".to_string()));
        let error = update_tool("gh", probed, &registries, home, shell("echo out; exit 1"));
        assert_eq!(error, Err("out".to_string()));
        let error = update_tool("gh", probed, &registries, home, shell("exit 1")).unwrap_err();
        assert!(error.starts_with("The update failed"), "{error}");
        let error = update_tool("gh", probed, &registries, home, |_| {
            Err(io::Error::other("no shell"))
        });
        assert_eq!(error, Err("Could not run the update: no shell".to_string()));
    }

    #[test]
    fn updating_refuses_tools_it_cannot_update() {
        let registries = serve(ROUTES);
        let home = Path::new("/");
        let missing = |names: &[String]| vec![probe(&names[0], None, None)];
        assert_eq!(
            update_tool("doppler", missing, &registries, home, shell("exit 0")),
            Err("doppler is not installed.".to_string())
        );
        let unknown = |names: &[String]| vec![probe(&names[0], Some("/usr/bin/git"), Some("2.0"))];
        assert!(
            update_tool("git", unknown, &registries, home, shell("exit 0"))
                .unwrap_err()
                .starts_with("Can't tell how git was installed")
        );
        let probes = Cell::new(0);
        let vanishing = |names: &[String]| {
            probes.set(probes.get() + 1);
            if probes.get() == 1 {
                vec![probe(&names[0], Some(&brew("Cellar/gh/1/gh")), Some("1.0"))]
            } else {
                Vec::new()
            }
        };
        assert_eq!(
            update_tool("gh", vanishing, &registries, home, shell("exit 0")),
            Err("gh is no longer installed.".to_string())
        );
    }

    #[test]
    fn commands_report_tools_that_are_not_installed() {
        let name = "wtm-updates-not-a-real-binary".to_string();
        let updates =
            tauri::async_runtime::block_on(tool_updates_check(vec![name.clone()])).unwrap();
        assert_eq!(updates[0].installed, None);
        assert_eq!(updates[0].command, None);
        let error = tauri::async_runtime::block_on(tool_update(name.clone())).unwrap_err();
        assert_eq!(error, format!("{name} is not installed."));
    }

    #[test]
    fn runs_the_update_through_the_login_shell() {
        let output = run_in_login_shell(&["sh".into(), "-c".into(), "exit 3".into()]).unwrap();
        assert_eq!(output.status.code(), Some(3));
    }
}
