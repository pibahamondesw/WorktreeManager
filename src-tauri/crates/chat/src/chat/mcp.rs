//! MCP server lists from Claude's `mcp_status` and Codex's `mcpServerStatus/list`, shaped for
//! the `/mcp` dialog.

use serde_json::{json, Value};

#[cfg(test)]
use super::model::McpSignIn;
use super::model::{McpControls, McpServer, McpServerStatus};

pub fn loading(mcp: &mut Option<Box<McpControls>>, reconnects_all: bool) -> &mut McpControls {
    let mcp = mcp.get_or_insert_with(|| {
        Box::new(McpControls {
            reconnects_all,
            ..Default::default()
        })
    });
    mcp.loading = true;
    mcp.error = None;
    mcp
}

pub fn failed(mcp: &mut Option<Box<McpControls>>, error: String) {
    let mcp = mcp.get_or_insert_with(Default::default);
    mcp.loading = false;
    mcp.error = Some(error);
    mcp.sign_in = None;
}

pub fn listed(mcp: &mut Option<Box<McpControls>>, servers: Vec<McpServer>) {
    let mcp = mcp.get_or_insert_with(Default::default);
    mcp.loading = false;
    let still_needs_sign_in = |server: &str| {
        servers
            .iter()
            .any(|s| s.name == server && s.status == McpServerStatus::NeedsAuth)
    };
    if mcp
        .sign_in
        .as_ref()
        .is_some_and(|sign_in| !still_needs_sign_in(&sign_in.server))
    {
        mcp.sign_in = None;
    }
    mcp.servers = servers;
}

pub fn claude_servers(body: &Value) -> Vec<McpServer> {
    body["mcpServers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|server| server["source"] != "sdk")
        .filter_map(|server| {
            let status = match server["status"].as_str()? {
                "connected" => McpServerStatus::Connected,
                "needs-auth" => McpServerStatus::NeedsAuth,
                "failed" => McpServerStatus::Failed,
                "disabled" => McpServerStatus::Disabled,
                _ => McpServerStatus::Pending,
            };
            Some(McpServer {
                name: server["name"].as_str()?.to_string(),
                status,
                error: text(&server["error"]),
                source: text(&server["scope"]).or_else(|| text(&server["source"])),
                tools: count(&server["tools"]),
                toggleable: true,
            })
        })
        .collect()
}

/// Servers the status list reports, plus configured ones it leaves out because they are
/// disabled. Only servers in the user's config can be toggled: the app writes only there.
pub fn codex_servers(statuses: &[Value], config: &Value) -> Vec<McpServer> {
    let user_servers = user_layer_servers(config);
    let effective = &config["config"]["mcp_servers"];
    let mut servers: Vec<McpServer> = statuses
        .iter()
        .filter_map(|server| {
            let name = server["name"].as_str()?.to_string();
            let status = match server["runtimeStatus"].as_str() {
                Some("connected") => McpServerStatus::Connected,
                Some("authenticationRequired") => McpServerStatus::NeedsAuth,
                Some("failed" | "cancelled") => McpServerStatus::Failed,
                Some("disabled") => McpServerStatus::Disabled,
                _ if server["authStatus"] == "notLoggedIn" => McpServerStatus::NeedsAuth,
                _ => McpServerStatus::Pending,
            };
            Some(McpServer {
                toggleable: user_servers.contains(&name),
                status,
                error: text(&server["toolsError"]),
                source: text(&server["pluginId"]).map(|plugin| format!("plugin {plugin}")),
                tools: server["tools"].as_object().map_or(0, |tools| tools.len()),
                name,
            })
        })
        .collect();
    for (name, server) in effective.as_object().into_iter().flatten() {
        if server["enabled"] == false && !servers.iter().any(|s| &s.name == name) {
            servers.push(McpServer {
                name: name.clone(),
                status: McpServerStatus::Disabled,
                error: None,
                source: None,
                tools: 0,
                toggleable: user_servers.contains(name),
            });
        }
    }
    servers
}

fn user_layer_servers(config: &Value) -> Vec<String> {
    config["layers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|layer| layer["name"]["type"] == "user")
        .flat_map(|layer| {
            layer["config"]["mcp_servers"]
                .as_object()
                .into_iter()
                .flatten()
        })
        .map(|(name, _)| name.clone())
        .collect()
}

/// The quoted key keeps names with dots or spaces as one segment of the path.
pub fn codex_toggle_params(server: &str, enabled: bool) -> Value {
    let key = serde_json::to_string(server).unwrap_or_default();
    json!({
        "edits": [{
            "keyPath": format!("mcp_servers.{key}.enabled"),
            "value": enabled,
            "mergeStrategy": "replace",
        }],
        "reloadUserConfig": true,
    })
}

/// Applies a `mcpServer/startupStatus/updated` notification to a listed server.
pub fn codex_startup_status(mcp: &mut McpControls, params: &Value) -> bool {
    let Some(server) = mcp
        .servers
        .iter_mut()
        .find(|server| params["name"].as_str() == Some(server.name.as_str()))
    else {
        return false;
    };
    let (status, error) = match params["status"].as_str() {
        Some("ready") => (McpServerStatus::Connected, None),
        Some("failed") if params["failureReason"] == "reauthenticationRequired" => {
            (McpServerStatus::NeedsAuth, text(&params["error"]))
        }
        Some("failed" | "cancelled") => (McpServerStatus::Failed, text(&params["error"])),
        _ => (McpServerStatus::Pending, None),
    };
    server.status = status;
    server.error = error;
    true
}

fn text(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|text| !text.is_empty())
        .map(String::from)
}

fn count(value: &Value) -> usize {
    value.as_array().map_or(0, Vec::len)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_servers_map_statuses_and_leave_out_host_servers() {
        let body = json!({ "mcpServers": [
            { "name": "linear", "status": "connected", "scope": "user", "tools": [{}, {}] },
            { "name": "docs", "status": "needs-auth", "scope": "claudeai" },
            { "name": "local", "status": "failed", "error": "ECONNREFUSED", "source": "project" },
            { "name": "off", "status": "disabled" },
            { "name": "slow", "status": "pending" },
            { "name": "host", "status": "connected", "source": "sdk" },
            { "status": "connected" }
        ]});
        let servers = claude_servers(&body);
        let statuses: Vec<_> = servers
            .iter()
            .map(|s| (s.name.as_str(), s.status))
            .collect();
        assert_eq!(
            statuses,
            [
                ("linear", McpServerStatus::Connected),
                ("docs", McpServerStatus::NeedsAuth),
                ("local", McpServerStatus::Failed),
                ("off", McpServerStatus::Disabled),
                ("slow", McpServerStatus::Pending),
            ]
        );
        assert_eq!(servers[0].tools, 2);
        assert_eq!(servers[0].source.as_deref(), Some("user"));
        assert_eq!(servers[2].error.as_deref(), Some("ECONNREFUSED"));
        assert_eq!(servers[2].source.as_deref(), Some("project"));
        assert!(servers.iter().all(|s| s.toggleable));
    }

    fn codex_config() -> Value {
        json!({
            "config": { "mcp_servers": {
                "linear": { "enabled": true },
                "paused": { "enabled": false },
                "project": { "enabled": false },
            }},
            "layers": [
                { "name": { "type": "user" }, "config": { "mcp_servers": { "linear": {}, "paused": {}, "remote": {} } } },
                { "name": { "type": "project" }, "config": { "mcp_servers": { "project": {} } } },
            ]
        })
    }

    #[test]
    fn codex_servers_add_disabled_ones_and_toggle_only_user_servers() {
        let statuses = [
            json!({ "name": "linear", "runtimeStatus": "connected", "authStatus": "unsupported", "tools": { "a": {}, "b": {} } }),
            json!({ "name": "remote", "runtimeStatus": "authenticationRequired", "authStatus": "notLoggedIn", "tools": {} }),
            json!({ "name": "apps", "runtimeStatus": null, "authStatus": "notLoggedIn", "tools": {}, "pluginId": "github" }),
            json!({ "name": "broken", "runtimeStatus": "failed", "authStatus": "unsupported", "tools": {}, "toolsError": "spawn failed" }),
            json!({ "name": "stopped", "runtimeStatus": "cancelled", "authStatus": "unsupported", "tools": {} }),
            json!({ "name": "off", "runtimeStatus": "disabled", "authStatus": "unsupported", "tools": {} }),
            json!({ "name": "starting", "runtimeStatus": "starting", "authStatus": "unsupported", "tools": {} }),
            json!({ "runtimeStatus": "connected" }),
        ];
        let servers = codex_servers(&statuses, &codex_config());
        let summary: Vec<_> = servers
            .iter()
            .map(|s| (s.name.as_str(), s.status, s.toggleable))
            .collect();
        assert_eq!(
            summary,
            [
                ("linear", McpServerStatus::Connected, true),
                ("remote", McpServerStatus::NeedsAuth, true),
                ("apps", McpServerStatus::NeedsAuth, false),
                ("broken", McpServerStatus::Failed, false),
                ("stopped", McpServerStatus::Failed, false),
                ("off", McpServerStatus::Disabled, false),
                ("starting", McpServerStatus::Pending, false),
                ("paused", McpServerStatus::Disabled, true),
                ("project", McpServerStatus::Disabled, false),
            ]
        );
        assert_eq!(servers[0].tools, 2);
        assert_eq!(servers[2].source.as_deref(), Some("plugin github"));
        assert_eq!(servers[3].error.as_deref(), Some("spawn failed"));
    }

    #[test]
    fn codex_toggle_quotes_the_server_name() {
        assert_eq!(
            codex_toggle_params("my.server", false),
            json!({
                "edits": [{ "keyPath": "mcp_servers.\"my.server\".enabled", "value": false, "mergeStrategy": "replace" }],
                "reloadUserConfig": true,
            })
        );
    }

    #[test]
    fn codex_startup_status_updates_listed_servers_only() {
        let server = |name: &str| McpServer {
            name: name.into(),
            status: McpServerStatus::Pending,
            error: None,
            source: None,
            tools: 0,
            toggleable: true,
        };
        let mut mcp = McpControls {
            servers: vec![server("linear")],
            ..Default::default()
        };
        assert!(codex_startup_status(
            &mut mcp,
            &json!({ "name": "linear", "status": "ready" })
        ));
        assert_eq!(mcp.servers[0].status, McpServerStatus::Connected);
        assert!(codex_startup_status(
            &mut mcp,
            &json!({ "name": "linear", "status": "failed", "error": "boom" })
        ));
        assert_eq!(mcp.servers[0].status, McpServerStatus::Failed);
        assert_eq!(mcp.servers[0].error.as_deref(), Some("boom"));
        assert!(codex_startup_status(
            &mut mcp,
            &json!({ "name": "linear", "status": "starting" })
        ));
        assert_eq!(mcp.servers[0].status, McpServerStatus::Pending);
        assert!(codex_startup_status(
            &mut mcp,
            &json!({ "name": "linear", "status": "failed", "failureReason": "reauthenticationRequired" })
        ));
        assert_eq!(mcp.servers[0].status, McpServerStatus::NeedsAuth);
        assert!(!codex_startup_status(
            &mut mcp,
            &json!({ "name": "other", "status": "ready" })
        ));
    }

    #[test]
    fn controls_track_loading_errors_and_lists() {
        let mut mcp = None;
        assert!(loading(&mut mcp, true).reconnects_all);
        failed(&mut mcp, "nope".into());
        assert_eq!(mcp.as_ref().unwrap().error.as_deref(), Some("nope"));
        assert!(!mcp.as_ref().unwrap().loading);
        loading(&mut mcp, true);
        assert!(mcp.as_ref().unwrap().error.is_none());
        listed(&mut mcp, Vec::new());
        assert!(!mcp.as_ref().unwrap().loading);
        let sign_in = |server: &str| {
            Some(McpSignIn {
                server: server.into(),
                url: "https://auth.example".into(),
            })
        };
        let needs_auth = |name: &str| McpServer {
            name: name.into(),
            status: McpServerStatus::NeedsAuth,
            error: None,
            source: None,
            tools: 0,
            toggleable: true,
        };
        mcp.as_mut().unwrap().sign_in = sign_in("docs");
        listed(&mut mcp, vec![needs_auth("docs")]);
        assert!(mcp.as_ref().unwrap().sign_in.is_some());
        listed(&mut mcp, vec![needs_auth("other")]);
        assert!(mcp.as_ref().unwrap().sign_in.is_none());
        mcp.as_mut().unwrap().sign_in = sign_in("docs");
        failed(&mut mcp, "denied".into());
        assert!(mcp.as_ref().unwrap().sign_in.is_none());
        let mut fresh = None;
        failed(&mut fresh, "x".into());
        let mut fresh_list = None;
        listed(&mut fresh_list, Vec::new());
        assert!(fresh_list.is_some());
    }
}
