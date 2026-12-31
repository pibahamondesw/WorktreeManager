use tauri::Manager;

use std::sync::Arc;

use commands::agents::Agents;
use commands::automations::actions::{circleci, slack, tokens};
use commands::automations::agent_catalog::AgentCatalog;
use wtm_base::platform;
#[cfg(test)]
use wtm_base::test_support;

pub mod cli;
mod cli_bridge;
mod commands;
mod html_preview;
mod lease;
mod lifecycle;
mod logging;
mod menu;
#[doc(hidden)]
pub mod native_tests;
mod navigation_guard;

fn context() -> tauri::Context {
    tauri::generate_context!()
}

fn builder(context: &tauri::Context) -> tauri::Builder<tauri::Wry> {
    let dev_url = context.config().build.dev_url.as_ref();
    tauri::Builder::default()
        .plugin(navigation_guard::plugin())
        .register_uri_scheme_protocol(html_preview::SCHEME, |_context, request| {
            html_preview::respond(&request)
        })
        .invoke_system(html_preview::main_frame_bridge(
            dev_url.filter(|_| tauri::is_dev()),
        ))
}

pub fn run() {
    commands::chat::set_app_version(env!("CARGO_PKG_VERSION"));
    let context = context();
    builder(&context)
        .plugin(tauri_plugin_store::Builder::default().build())
        .plugin(
            tauri_plugin_opener::Builder::new()
                .open_js_links_on_click(false)
                .build(),
        )
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_process::init())
        .manage(commands::terminal::TerminalRegistry::default())
        .manage(commands::chat::ChatRegistry::default())
        .manage(AgentCatalog::new(|| Agents::default().catalog()))
        .manage(commands::code_server::EditorRegistry::default())
        .manage(commands::code_server::EditorTheme::default())
        .manage(commands::embedded::browser::Browser::default())
        .manage(lifecycle::Background::default())
        .manage(commands::git_watch::GitWatchRegistry::default())
        .setup(|app| {
            logging::start(
                app.handle(),
                tauri_plugin_log::TargetKind::LogDir { file_name: None },
            );
            if let Ok(app_data) = app.path().app_data_dir() {
                commands::chat::sent_images::set_root(&app_data);
            }
            std::thread::spawn(commands::chat::sent_images::purge_stale);
            let handle = app.handle().clone();
            std::thread::spawn(move || commands::chat::purge_stale_chat_pastes(handle));
            commands::chat::resume::start_resume_timer(app.handle().clone());
            let tokens = shared_tokens(&app.config().identifier);
            app.manage(commands::keychain::LinearKeys(tokens.clone()));
            app.manage(circleci::CircleciToken(
                tokens.token(CIRCLECI_TOKEN_ACCOUNT),
            ));
            app.manage(slack::SlackToken::new(tokens.token(SLACK_TOKEN_ACCOUNT)));
            app.manage(slack::SlackAppToken::new(
                tokens.token(SLACK_APP_TOKEN_ACCOUNT),
                std::sync::Arc::default(),
            ));
            app.manage(
                cli_bridge::CliBridge::start(cli_bridge::socket_path(&app.config().identifier))
                    .map_err(std::io::Error::other)?,
            );
            let handle = app.handle().clone();
            std::thread::spawn(move || commands::task_data::remove_leftovers(handle));
            if let Err(error) = start_automations(app.handle()) {
                log::warn!("Automations are off for this session: {error}");
            }
            menu::setup(app)?;
            app.handle()
                .plugin(tauri_plugin_updater::Builder::new().build())?;
            Ok(())
        })
        .invoke_handler({
            let handler: fn(tauri::ipc::Invoke<tauri::Wry>) -> bool = tauri::generate_handler![
                menu::set_shortcut_menu,
                menu::set_shortcut_capture,
                menu::set_shortcut_context,
                cli_bridge::cli_bridge_register,
                cli_bridge::cli_bridge_unregister,
                cli_bridge::cli_bridge_progress,
                cli_bridge::cli_bridge_complete,
                commands::validation::validate_workspace_repos,
                commands::validation::validate_task_worktrees,
                commands::git::git_worktree_add,
                commands::git::resolve_manual_worktree,
                commands::git::git_user_slug,
                commands::git::copy_local_configs,
                commands::git::git_worktree_remove,
                commands::git::git_worktree_list,
                commands::git::git_worktree_status,
                commands::git::git_worktree_status_batch,
                commands::git_watch::git_status_watch,
                commands::git::git_remote_url,
                commands::doctor::doctor_probe,
                commands::tool_updates::tool_updates_check,
                commands::tool_updates::tool_update,
                commands::github::github_pr_status_batch,
                commands::github::github_pr_checks,
                commands::github::github_pr_ready,
                commands::vault_agents::sync_vault_agent,
                commands::vault_agents::probe_vault_agent,
                commands::task_data::forget_task_data,
                commands::worktree_cleanup::cleanup_removed_worktrees,
                commands::detected_setup::prepare_detected_setup,
                commands::detected_setup::run_detected_setup,
                commands::editor::open_editor,
                commands::editor::open_editor_file,
                commands::editor::check_app_installed,
                commands::export::save_png,
                commands::workspace::remove_task_workspace,
                commands::notes::ensure_task_note,
                commands::notes::archive_task_note,
                commands::notes::append_task_note,
                commands::vault::scaffold_vault,
                commands::vault::ensure_vault,
                commands::claude_config::cleanup_claude_json_stale,
                commands::agents::agents_catalog,
                commands::automations::definition::automations_list,
                commands::automations::definition::automations_get,
                commands::automations::definition::edit::automation_steps_source,
                commands::automations::definition::edit::automation_steps_save,
                commands::automations::definition::migrate::automation_migration_preview,
                commands::automations::definition::migrate::automation_migration_apply,
                commands::automations::definition::migrate::automation_migration_undo,
                commands::automations::store::automation_runs_list,
                commands::automations::inbox::automation_inbox_runs,
                commands::automations::store::automation_run_get,
                commands::automations::store::automation_state,
                commands::automations::actions::automation_run,
                commands::automations::actions::automation_pause,
                commands::automations::actions::automation_resume,
                commands::automations::store::automation_items_list,
                commands::automations::operator::automation_next,
                commands::automations::operator::automation_continuous,
                commands::automations::operator::automation_set_limit,
                commands::automations::variables::automation_variables,
                commands::automations::variables::automation_set_variable,
                commands::automations::decisions::automation_decide,
                commands::automations::decisions::automation_revoke_decision,
                commands::automations::actions::fire::automation_fire,
                commands::automations::actions::events::automation_app_event,
                commands::automations::actions::automation_signal,
                commands::automations::actions::intervene::automation_take_over,
                commands::automations::actions::intervene::automation_hand_back,
                commands::automations::actions::intervene::automation_retry,
                commands::automations::actions::cancel::automation_cancel,
                commands::automations::actions::archive::automation_references,
                commands::automations::actions::archive::automation_archive,
                commands::automations::actions::archive::automation_unarchive,
                commands::automations::command::view::automation_step_receipt,
                commands::automations::outages::automation_outages,
                commands::agent_alerts::agent_hooks_status,
                commands::agent_alerts::agent_hooks_install,
                commands::agent_alerts::agent_hooks_remove,
                commands::agent_alerts::agent_attention,
                commands::agent_alerts::agent_badge,
                commands::agent_alerts::agent_dismiss_notifications,
                commands::agent_notifications::agent_test_notification,
                commands::agent_notifications::agent_open_notification_settings,
                commands::keychain::keychain_get,
                commands::keychain::keychain_set,
                circleci::token::circleci_token_saved,
                circleci::token::circleci_token_save,
                slack::token::slack_account,
                slack::token::slack_token_save,
                slack::token::slack_token_remove,
                slack::token::slack_app_token_saved,
                slack::token::slack_app_token_save,
                slack::token::slack_app_token_remove,
                slack::token::slack_events_off,
                commands::terminal::terminal_open,
                commands::terminal::terminal_write,
                commands::terminal::terminal_resize,
                commands::terminal::terminal_detach,
                commands::terminal::terminal_close,
                commands::terminal::terminal_list,
                commands::terminal::terminal_stop,
                commands::terminal::terminal_attach,
                commands::terminal::run_task_script,
                commands::terminal::script_cancel,
                commands::scripts::resolve_repo_scripts,
                commands::scripts::suggest_repo_setup,
                commands::scripts::write_repo_setup,
                commands::chat::chat_stop,
                commands::chat::chat_open,
                commands::chat::hand_over::chat_hand_over,
                commands::chat::hand_over::chat_await_reply,
                commands::chat::chat_send,
                commands::chat::pastes::chat_save_paste,
                commands::chat::shell::chat_shell,
                commands::chat::shell::chat_shell_stop,
                commands::chat::history::chat_rewind_preview,
                commands::chat::history::chat_user_messages,
                commands::chat::history::chat_history,
                commands::chat::changes::chat_changes,
                commands::chat::changes::chat_file_diff,
                commands::chat::changes::chat_reviewed_files,
                commands::chat::changes::chat_set_file_reviewed,
                commands::chat::chat_interrupt,
                commands::chat::chat_steer_queued,
                commands::chat::chat_unqueue,
                commands::chat::chat_hold_queued,
                commands::chat::chat_release_queued,
                commands::chat::chat_configure,
                commands::chat::chat_compact,
                commands::chat::chat_review,
                commands::chat::chat_refresh_usage,
                commands::agent_usage::agent_cached_usage,
                commands::token_usage::token_usage_task,
                commands::token_usage::token_usage_issue,
                commands::automation_usage::token_usage_run,
                commands::resources::resource_snapshot,
                commands::chat::chat_file_search,
                commands::chat::chat_read_image,
                commands::chat::chat_clipboard_text,
                commands::chat::chat_read_file,
                commands::chat::chat_write_file,
                commands::chat::chat_read_markdown,
                commands::chat::chat_respond,
                commands::chat::chat_detach,
                commands::chat::chat_expand_detail,
                commands::chat::chat_load_earlier,
                commands::chat::chat_close,
                commands::chat::chat_list,
                commands::chat::tabs::chat_tabs,
                commands::chat::tabs::chat_tab_has_messages,
                commands::chat::tabs::chat_tab_open,
                commands::chat::tabs::chat_tab_set_agent,
                commands::chat::tabs::chat_tab_close,
                commands::chat::chat_sessions,
                commands::chat::chat_sign_in,
                commands::chat::chat_conversation_digest,
                commands::chat::chat_session_rename,
                commands::chat::chat_session_archive,
                commands::chat::interrupted::chat_interrupted_list,
                commands::chat::interrupted::chat_interrupted_clear,
                commands::chat::resume::chat_resume_schedule,
                commands::chat::resume::chat_resume_scheduled,
                commands::chat::resume::chat_resume_cancel,
                lifecycle::set_surface_turn_in_progress,
                commands::code_server::vscode_probe,
                commands::code_server::vscode_install,
                commands::code_server::vscode_install_status,
                commands::code_server::vscode_open,
                commands::embedded::vscode_present,
                commands::embedded::browser::browser_open,
                commands::embedded::browser::browser_present,
                commands::embedded::browser::browser_act,
                commands::embedded::browser::browser_url,
                commands::embedded::browser::browser_close,
                commands::code_server::vscode_close,
                commands::code_server::vscode_list,
                commands::code_server::theme::vscode_set_theme,
            ];
            move |invoke| {
                if invoke.message.webview_ref().label() != "main" {
                    invoke
                        .resolver
                        .reject("WTM commands are available only to its main interface");
                    true
                } else {
                    handler(invoke)
                }
            }
        })
        .build(context)
        .expect("error while building tauri application")
        .run(lifecycle::on_run_event);
}

/// Runs started by the scheduler and by the owner share one executor.
fn start_automations(app: &tauri::AppHandle) -> Result<(), String> {
    use commands::automations::{actions, routine, scheduler, selector};
    let operations = Arc::new(cli_bridge::AppOperations(app.clone()));
    let sessions = Arc::new(commands::automation_chat::ChatSessions(app.clone()));
    let spending = Arc::new(commands::automation_usage::AgentSpending(app.clone()));
    let leases = app.state::<cli_bridge::CliBridge>().leases();
    let secrets = app.state::<commands::keychain::LinearKeys>().reader();
    let executor: Arc<dyn scheduler::Executor> = Arc::new(
        routine::RoutineExecutor::of(app, operations, sessions)?
            .with_lease_pools(Arc::new(leases))
            .with_spending(spending)
            .with_item_sources(selector::sources::ItemSources::new(secrets)),
    );
    app.manage(actions::AutomationEngine(executor.clone()));
    start_linear_triggers(app, executor.clone())?;
    start_github_triggers(app, executor.clone())?;
    start_circleci_triggers(app, executor.clone())?;
    start_slack_triggers(app, executor.clone())?;
    scheduler::start_scheduler(app.clone(), executor)
}

/// Polls GitHub once a minute for the automations with GitHub event triggers.
fn start_github_triggers(
    app: &tauri::AppHandle,
    executor: Arc<dyn commands::automations::scheduler::Executor>,
) -> Result<(), String> {
    use commands::automations::{actions::github, definition, store::RunStore};
    let store = RunStore::of(app)?;
    let mut triggers = github::GithubTriggers::new(Arc::new(github::CliGithub::default()));
    let app = app.clone();
    std::thread::spawn(move || {
        log::info!("GitHub triggers poll every minute");
        loop {
            match definition::load_current(&app) {
                Ok(entries) => {
                    let definitions: Vec<_> = entries
                        .iter()
                        .filter_map(|e| e.definition.as_ref())
                        .collect();
                    let now = jiff::Timestamp::now();
                    triggers.poll(&store, executor.as_ref(), &definitions, now);
                }
                Err(error) => log::warn!("GitHub triggers could not load the automations: {error}"),
            }
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
    });
    Ok(())
}

/// Polls Linear once a minute for the automations with Linear event triggers.
fn start_linear_triggers(
    app: &tauri::AppHandle,
    executor: Arc<dyn commands::automations::scheduler::Executor>,
) -> Result<(), String> {
    use commands::automations::{actions::linear, definition, store::RunStore};
    let store = RunStore::of(app)?;
    let secrets = app.state::<commands::keychain::LinearKeys>().reader();
    let mut triggers = linear::LinearTriggers::new(Arc::new(linear::GraphqlLinear::new(secrets)));
    let app = app.clone();
    std::thread::spawn(move || {
        log::info!("Linear triggers poll every minute");
        loop {
            match definition::load_current(&app) {
                Ok(entries) => {
                    let definitions: Vec<_> = entries
                        .iter()
                        .filter_map(|e| e.definition.as_ref())
                        .collect();
                    let now = jiff::Timestamp::now();
                    triggers.poll(&store, executor.as_ref(), &definitions, now);
                }
                Err(error) => log::warn!("Linear triggers could not load the automations: {error}"),
            }
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
    });
    Ok(())
}

const SHARED_ACCOUNT: &str = "automation-tokens";
const CIRCLECI_TOKEN_ACCOUNT: &str = "circleci-token";
const SLACK_TOKEN_ACCOUNT: &str = "slack-token";
const SLACK_APP_TOKEN_ACCOUNT: &str = "slack-app-token";
const SLACK_EVENTS_OFF_EVENT: &str = "slack-events-off";

/// The Keychain item every credential shares. The account keeps the name it had when it only held
/// the automation tokens, which older versions of the app still read from it.
fn shared_tokens(service: &str) -> Arc<tokens::SharedTokens> {
    use commands::keychain::LINEAR_KEYS_ACCOUNT;
    let item = |account| -> Arc<dyn circleci::SecretItem> {
        Arc::new(KeychainItem {
            service: service.into(),
            account,
        })
    };
    let previous = [
        CIRCLECI_TOKEN_ACCOUNT,
        SLACK_TOKEN_ACCOUNT,
        SLACK_APP_TOKEN_ACCOUNT,
        LINEAR_KEYS_ACCOUNT,
    ]
    .into_iter()
    .map(|account| tokens::PreviousItem {
        key: account,
        item: item(account),
        kept: account == LINEAR_KEYS_ACCOUNT,
    })
    .collect();
    tokens::SharedTokens::new(item(SHARED_ACCOUNT), previous)
}

/// A Keychain item of the app's own service.
struct KeychainItem {
    service: String,
    account: &'static str,
}

impl circleci::SecretItem for KeychainItem {
    fn read(&self) -> Result<Option<String>, String> {
        let entry = keyring::Entry::new(&self.service, self.account)
            .map_err(|e| format!("Failed to open keychain entry: {e}"))?;
        match entry.get_password() {
            Ok(value) => Ok(Some(value)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(format!("Failed to read from keychain: {e}")),
        }
    }

    fn write(&self, value: Option<&str>) -> Result<(), String> {
        let entry = keyring::Entry::new(&self.service, self.account)
            .map_err(|e| format!("Failed to open keychain entry: {e}"))?;
        let written = match value {
            Some(value) => entry.set_password(value),
            None => match entry.delete_credential() {
                Err(keyring::Error::NoEntry) => Ok(()),
                deleted => deleted,
            },
        };
        written.map_err(|e| format!("Failed to write to keychain: {e}"))
    }
}

/// Polls CircleCI once a minute for the automations with CircleCI event triggers.
fn start_circleci_triggers(
    app: &tauri::AppHandle,
    executor: Arc<dyn commands::automations::scheduler::Executor>,
) -> Result<(), String> {
    use commands::automations::{definition, store::RunStore};
    let store = RunStore::of(app)?;
    let saved = app.state::<circleci::CircleciToken>().inner().clone();
    let token: circleci::TokenReader = Arc::new(move || saved.read());
    let mut triggers =
        circleci::CircleciTriggers::new(Arc::new(circleci::RestCircleci::new(token)));
    let app = app.clone();
    std::thread::spawn(move || {
        log::info!("CircleCI triggers poll every minute");
        loop {
            match definition::load_current(&app) {
                Ok(entries) => {
                    let definitions: Vec<_> = entries
                        .iter()
                        .filter_map(|e| e.definition.as_ref())
                        .collect();
                    let now = jiff::Timestamp::now();
                    triggers.poll(&store, executor.as_ref(), &definitions, now);
                }
                Err(error) => {
                    log::warn!("CircleCI triggers could not load the automations: {error}")
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
    });
    Ok(())
}

/// Polls Slack for the automations with Slack event triggers, and fires them on the events its
/// socket brings.
fn start_slack_triggers(
    app: &tauri::AppHandle,
    executor: Arc<dyn commands::automations::scheduler::Executor>,
) -> Result<(), String> {
    use commands::automations::{definition, store::RunStore};
    use std::sync::PoisonError;
    use tauri::Emitter;
    let store = RunStore::of(app)?;
    let saved = app.state::<slack::SlackToken>().inner().clone();
    let token: slack::TokenReader = Arc::new(move || saved.read());
    let app_token = app.state::<slack::SlackAppToken>().inner().clone();
    let socket_state = app_token.state();
    let events_off_app = app.clone();
    socket_state.on_events_off(move |off| {
        let _ = events_off_app.emit_to("main", SLACK_EVENTS_OFF_EVENT, off);
    });
    let triggers = Arc::new(std::sync::Mutex::new(slack::SlackTriggers::new(
        Arc::new(slack::RestSlack::new(token)),
        socket_state.clone(),
    )));
    let (pushed, received) = std::sync::mpsc::channel::<serde_json::Value>();
    let app_token: slack::TokenReader = Arc::new(move || app_token.read());
    let mut socket = slack::socket::SlackSocket::new(
        Arc::new(slack::socket::WssSocket::new(
            app_token,
            Arc::new(slack_tls),
        )),
        socket_state,
    );
    std::thread::spawn(move || loop {
        let wait = socket.step(&|callback| {
            let _ = pushed.send(callback);
        });
        std::thread::sleep(wait);
    });
    let (polled, poll_app, poll_store, poll_executor) = (
        triggers.clone(),
        app.clone(),
        RunStore::of(app)?,
        executor.clone(),
    );
    std::thread::spawn(move || {
        log::info!(
            "Slack triggers poll every minute, reactions every 15 while the socket brings events"
        );
        loop {
            match definition::load_current(&poll_app) {
                Ok(entries) => {
                    let definitions: Vec<_> = entries
                        .iter()
                        .filter_map(|e| e.definition.as_ref())
                        .collect();
                    let now = jiff::Timestamp::now();
                    let mut triggers = polled.lock().unwrap_or_else(PoisonError::into_inner);
                    triggers.poll(&poll_store, poll_executor.as_ref(), &definitions, now);
                }
                Err(error) => log::warn!("Slack triggers could not load the automations: {error}"),
            }
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
    });
    let app = app.clone();
    std::thread::spawn(move || {
        let mut loaded: Option<(std::time::Instant, Vec<definition::AutomationEntry>)> = None;
        for callback in received {
            let stale = loaded.as_ref().map_or(true, |(at, _)| {
                at.elapsed() > std::time::Duration::from_secs(5)
            });
            if stale {
                match definition::load_current(&app) {
                    Ok(entries) => loaded = Some((std::time::Instant::now(), entries)),
                    Err(error) => {
                        log::warn!("Slack triggers could not load the automations: {error}");
                        continue;
                    }
                }
            }
            let Some((_, entries)) = &loaded else {
                continue;
            };
            let definitions: Vec<_> = entries
                .iter()
                .filter_map(|e| e.definition.as_ref())
                .collect();
            let now = jiff::Timestamp::now();
            let mut triggers = triggers.lock().unwrap_or_else(PoisonError::into_inner);
            triggers.receive(&store, executor.as_ref(), &definitions, &callback, now);
        }
    });
    Ok(())
}

/// TLS for Slack's socket, trusting what the operating system trusts.
fn slack_tls(
    host: &str,
    tcp: std::net::TcpStream,
) -> Result<Box<dyn slack::socket::Stream>, String> {
    use rustls_platform_verifier::BuilderVerifierExt;
    let failed =
        |error: &dyn std::fmt::Display| format!("Slack's socket could not be secured: {error}");
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .and_then(|builder| builder.with_platform_verifier())
        .map_err(|error| failed(&error))?
        .with_no_client_auth();
    let name = rustls::pki_types::ServerName::try_from(host.to_string())
        .map_err(|error| failed(&error))?;
    let connection =
        rustls::ClientConnection::new(Arc::new(config), name).map_err(|error| failed(&error))?;
    Ok(Box::new(rustls::StreamOwned::new(connection, tcp)))
}
