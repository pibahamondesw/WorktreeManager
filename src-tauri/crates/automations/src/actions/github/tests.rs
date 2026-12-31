use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use wtm_base::test_support::write_executable;

use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};

use super::api::github_slug;
use super::*;
use crate::actions::polling::PolledTriggers;
use crate::agent_catalog::{fixtures::missing_agents, AgentCatalog};
use crate::definition::AutomationEntry;
use crate::store::AutomationState;
use wtm_base::github::repo_alias;
use wtm_base::service::ServiceError;

const T0: &str = "2026-11-10T12:00:00.000Z";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("wtm-github-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(dir.join("definitions")).unwrap();
        fs::write(
            dir.join("store.json"),
            json!({
                "automationsDir": dir.join("definitions"),
                "workspaces": [{ "id": "w1", "name": "Acme", "repos": [
                    { "id": "r1", "name": "api", "localPath": "/repos/api" },
                    { "id": "r2", "name": "web", "localPath": "/repos/web" },
                    { "id": "r3", "name": "docs" },
                    { "id": "r4", "name": "wiki", "localPath": "/repos/wiki" }
                ] }]
            })
            .to_string(),
        )
        .unwrap();
        Self(dir)
    }

    fn define(&self, name: &str, frontmatter: &str) {
        let folder = self.0.join("definitions").join(name);
        fs::create_dir_all(&folder).unwrap();
        fs::write(
            folder.join("AUTOMATION.md"),
            format!("---\nschema: 1\nname: {name}\nagent: {{ id: claude }}\n{frontmatter}---\nLook at it.\n"),
        )
        .unwrap();
    }

    fn entries(&self) -> Vec<AutomationEntry> {
        let mut context = mock_context(noop_assets());
        context.config_mut().identifier = self.0.to_string_lossy().into_owned();
        let app: tauri::App<MockRuntime> = mock_builder()
            .manage(AgentCatalog::new(missing_agents))
            .build(context)
            .unwrap();
        let entries = definition::load_current(app.handle()).unwrap();
        for entry in &entries {
            assert_eq!(entry.errors, Vec::new(), "{}", entry.name);
        }
        entries
    }

    fn store(&self) -> RunStore {
        RunStore::new(&self.0)
    }

    fn set_state(&self, name: &str, enabled: bool, cursors: &[(&str, GithubCursor)]) {
        let state = AutomationState {
            enabled,
            pause_reason: None,
            github_cursor: cursors
                .iter()
                .map(|(slug, cursor)| (slug.to_string(), cursor.clone()))
                .collect(),
            ..AutomationState::default()
        };
        self.store()
            .writer(name)
            .unwrap()
            .save_state(&state)
            .unwrap();
    }

    fn cursors(&self, name: &str) -> BTreeMap<String, GithubCursor> {
        self.store().state(name).unwrap().github_cursor
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn cursor(since: &str, heads: &[(u64, &str)]) -> GithubCursor {
    GithubCursor {
        since: since.into(),
        heads: heads
            .iter()
            .map(|(number, head)| (*number, head.to_string()))
            .collect(),
        runs_since: None,
    }
}

fn with_runs_since(runs_since: &str, cursor: GithubCursor) -> GithubCursor {
    GithubCursor {
        runs_since: Some(runs_since.into()),
        ..cursor
    }
}

#[derive(Default)]
struct FakeExecutor(Mutex<Vec<(RunRequest, Option<Value>)>>, Mutex<Vec<String>>);

impl Executor for FakeExecutor {
    fn execute(&self, request: RunRequest, payload: Option<Value>) {
        self.0.lock().unwrap().push((request, payload));
    }

    fn inbox_changed(&self, automation: &str) {
        self.1.lock().unwrap().push(automation.into());
    }
}

/// GitHub answering from queues per repository; an empty queue is a repository that did not
/// change since its last answer. Snapshots show the next answer without taking it.
#[derive(Default)]
struct FakeGithub {
    graphql: Mutex<HashMap<String, VecDeque<Result<Value, String>>>>,
    last: Mutex<HashMap<String, Value>>,
    runs: Mutex<HashMap<String, VecDeque<Value>>>,
    unreachable: Mutex<Vec<String>>,
    snapshots_fail: Mutex<bool>,
    snapshots_panic: Mutex<bool>,
    runs_panic: Mutex<bool>,
    spent: Mutex<bool>,
    asked: Mutex<Vec<String>>,
    selections: Mutex<Vec<Value>>,
    asked_snapshots: Mutex<Vec<Vec<String>>>,
    asked_runs: Mutex<Vec<String>>,
    run_filters: Mutex<Vec<String>>,
    runs_asked_after_snapshots: Mutex<bool>,
    resolved: Mutex<Vec<String>>,
    /// The current name of each renamed repository, by its former one.
    renamed: Mutex<HashMap<String, String>>,
}

impl FakeGithub {
    fn answer(&self, slug: &str, answer: Result<Value, String>) {
        let mut graphql = self.graphql.lock().unwrap();
        graphql.entry(slug.into()).or_default().push_back(answer);
    }

    fn answer_runs(&self, slug: &str, runs: Value) {
        let mut queued = self.runs.lock().unwrap();
        queued.entry(slug.into()).or_default().push_back(runs);
    }

    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut self.asked.lock().unwrap())
    }

    fn asked_snapshots(&self) -> Vec<Vec<String>> {
        std::mem::take(&mut self.asked_snapshots.lock().unwrap())
    }

    fn asked_runs(&self) -> Vec<String> {
        std::mem::take(&mut self.asked_runs.lock().unwrap())
    }

    fn snapshots(&self, variables: &Value) -> Result<Value, ServiceError> {
        let slugs: Vec<String> = (0..variables.as_object().unwrap().len() / 2)
            .map(|index| {
                let part = |name: &str| variables[format!("{name}{index}")].as_str().unwrap();
                format!("{}/{}", part("owner"), part("name"))
            })
            .collect();
        self.asked_snapshots.lock().unwrap().push(slugs.clone());
        let panics = *self.snapshots_panic.lock().unwrap();
        assert!(!panics, "unexpected snapshot");
        if *self.snapshots_fail.lock().unwrap() {
            return Err("GitHub command timed out".into());
        }
        let remaining = if *self.spent.lock().unwrap() {
            50
        } else {
            4000
        };
        let mut data = json!({
            "rateLimit": { "remaining": remaining, "resetAt": "2026-11-10T12:10:00Z" },
            "viewer": { "login": "ada" }
        });
        for (index, slug) in slugs.iter().enumerate() {
            data[repo_alias(index)] = self.snapshot(slug);
        }
        Ok(json!({ "data": data }))
    }

    fn snapshot(&self, slug: &String) -> Value {
        if self.unreachable.lock().unwrap().contains(slug) {
            return Value::Null;
        }
        let graphql = self.graphql.lock().unwrap();
        match graphql.get(slug).and_then(VecDeque::front) {
            Some(Ok(next)) => next["data"]["repository"].clone(),
            Some(Err(_)) => {
                answer(vec![ada(99, T0, "h99", "feat/z")])["data"]["repository"].clone()
            }
            None => self.last.lock().unwrap()[slug]["data"]["repository"].clone(),
        }
    }
}

/// `answer` without what the query's `@include` leaves out.
fn only_included(mut answer: Value, variables: &Value) -> Value {
    let pull_requests = answer
        .pointer_mut("/data/repository/pullRequests/nodes")
        .and_then(Value::as_array_mut);
    for pr in pull_requests.into_iter().flatten() {
        for (field, variable) in [
            ("reviews", "reviews"),
            ("comments", "comments"),
            ("timelineItems", "timeline"),
        ] {
            if variables[variable] == false {
                pr.as_object_mut().unwrap().remove(field);
            }
        }
    }
    let data = answer.get_mut("data").and_then(Value::as_object_mut);
    if let Some(data) = data.filter(|_| variables["awaitingReview"] == false) {
        data.remove("search");
    }
    answer
}

impl GithubActivity for FakeGithub {
    fn repository(&self, checkout: &str) -> Result<String, String> {
        self.resolved.lock().unwrap().push(checkout.into());
        match checkout {
            "/repos/api" => Ok("acme/api".into()),
            "/repos/web" => Ok("acme/web".into()),
            _ => Err(format!("{checkout} has no GitHub origin")),
        }
    }

    fn graphql(&self, query: &str, variables: Value) -> Result<Value, ServiceError> {
        assert!(query.contains("rateLimit"));
        if query.contains("AutomationTriggerSnapshots") {
            return self.snapshots(&variables);
        }
        self.selections.lock().unwrap().push(variables.clone());
        let slug = format!("{}/{}", variables["owner"], variables["name"]).replace('"', "");
        self.asked.lock().unwrap().push(slug.clone());
        let mut graphql = self.graphql.lock().unwrap();
        let queued = graphql.entry(slug.clone()).or_default().pop_front();
        let mut last = self.last.lock().unwrap();
        let answer = match queued {
            Some(queued) => queued?,
            None => last
                .get(&slug)
                .cloned()
                .unwrap_or_else(|| answer(Vec::new())),
        };
        last.insert(slug.clone(), answer.clone());
        let mut answer = only_included(answer, &variables);
        if let Some(repository) = answer
            .pointer_mut("/data/repository")
            .and_then(Value::as_object_mut)
        {
            let renamed = self.renamed.lock().unwrap();
            let current_name = renamed.get(&slug).unwrap_or(&slug);
            repository.insert("nameWithOwner".into(), json!(current_name));
            let search = variables["awaitingReviewSearch"].as_str().unwrap();
            if !search.contains(&format!("repo:{current_name} ")) {
                answer["data"]["search"] = json!({ "nodes": [] });
            }
        }
        Ok(answer)
    }

    fn rest(&self, path: &str) -> Result<Value, ServiceError> {
        let slug = path
            .strip_prefix("repos/")
            .and_then(|rest| rest.split_once("/actions/runs?status=failure&"))
            .map(|(slug, filter)| {
                self.run_filters.lock().unwrap().push(filter.into());
                slug
            })
            .unwrap();
        self.asked_runs.lock().unwrap().push(slug.into());
        let panics = *self.runs_panic.lock().unwrap();
        assert!(!panics, "unexpected run");
        *self.runs_asked_after_snapshots.lock().unwrap() =
            !self.asked_snapshots.lock().unwrap().is_empty();
        let mut runs = self.runs.lock().unwrap();
        let queued = runs.entry(slug.into()).or_default().pop_front();
        Ok(queued.unwrap_or_else(|| json!({ "workflow_runs": [] })))
    }
}

fn answer(pull_requests: Vec<Value>) -> Value {
    json!({ "data": {
        "rateLimit": { "remaining": 4000, "resetAt": T0 },
        "viewer": { "login": "ada" },
        "repository": { "pullRequests": {
            "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": pull_requests
        } },
        "search": { "nodes": [] }
    }})
}

fn answer_awaiting_review(pull_requests: Vec<Value>, awaiting_review: Vec<Value>) -> Value {
    let mut answer = answer(pull_requests);
    answer["data"]["search"]["nodes"] = json!(awaiting_review);
    answer
}

struct Pr {
    number: u64,
    created_at: &'static str,
    head: &'static str,
    branch: &'static str,
    author: Option<&'static str>,
}

fn pr(pr: Pr) -> Value {
    json!({
        "number": pr.number, "title": "Fix login", "url": format!("https://github.com/acme/api/pull/{}", pr.number),
        "isDraft": false, "createdAt": pr.created_at, "updatedAt": pr.created_at,
        "headRefName": pr.branch, "baseRefName": "main", "headRefOid": pr.head,
        "author": pr.author.map(|login| json!({ "login": login })),
        "labels": { "nodes": [{ "name": "Bug" }] },
        "commits": { "nodes": [{ "commit": { "committedDate": "2026-11-10T10:00:00Z" } }] },
        "reviews": { "nodes": [] },
        "comments": { "nodes": [] }
    })
}

fn ada(number: u64, created_at: &'static str, head: &'static str, branch: &'static str) -> Value {
    pr(Pr {
        number,
        created_at,
        head,
        branch,
        author: Some("ada"),
    })
}

fn review(id: u64, state: &str, author: Option<&str>, submitted_at: &str) -> Value {
    json!({
        "databaseId": id, "state": state, "submittedAt": submitted_at,
        "url": format!("https://github.com/acme/api/pull/2#pullrequestreview-{id}"),
        "body": "Looks good", "author": author.map(|login| json!({ "login": login }))
    })
}

fn comment(id: u64, author: &str, body: &str, created_at: &str) -> Value {
    json!({
        "databaseId": id, "createdAt": created_at,
        "url": format!("https://github.com/acme/api/pull/2#issuecomment-{id}"),
        "body": body, "author": { "login": author }
    })
}

fn run(id: u64, attempt: u64, updated_at: &str, prs: &[u64], head: &str) -> Value {
    json!({
        "id": id, "run_attempt": attempt, "name": "CI", "head_sha": head,
        "html_url": format!("https://github.com/acme/api/actions/runs/{id}"),
        "created_at": updated_at, "updated_at": updated_at, "event": "pull_request", "conclusion": "failure",
        "pull_requests": prs.iter().map(|number| json!({ "number": number })).collect::<Vec<_>>()
    })
}

struct Harness {
    scratch: Scratch,
    executor: FakeExecutor,
    github: Arc<FakeGithub>,
    triggers: PolledTriggers<GithubTriggers>,
}

impl Harness {
    fn new() -> Self {
        let github = Arc::new(FakeGithub::default());
        Self {
            scratch: Scratch::new(),
            executor: FakeExecutor::default(),
            triggers: PolledTriggers::new(GithubTriggers::new(github.clone())),
            github,
        }
    }

    fn poll(&mut self, seconds: i64) -> Vec<(String, String, bool, Option<SkipReason>)> {
        let entries = self.scratch.entries();
        let definitions: Vec<_> = entries
            .iter()
            .filter_map(|entry| entry.definition.as_ref())
            .collect();
        let now = instant(T0).unwrap() + jiff::SignedDuration::from_secs(seconds);
        let store = self.scratch.store();
        self.triggers
            .poll(&store, &self.executor, &definitions, now)
            .into_iter()
            .map(|run| {
                let state = store.run(&run.automation, &run.fired.run.run_id).unwrap();
                let key = state.trigger.unwrap().trigger_key;
                (run.automation, key, run.fired.deduped, state.skip_reason)
            })
            .collect()
    }

    fn executed(&self) -> Vec<Value> {
        std::mem::take(&mut *self.executor.0.lock().unwrap())
            .into_iter()
            .filter_map(|(_, payload)| payload)
            .collect()
    }
}

fn fired(name: &str, key: &str) -> (String, String, bool, Option<SkipReason>) {
    (name.into(), key.into(), false, None)
}

const WATCH: &str = "target: { workspace: Acme, repos: [api, web] }
concurrency: { max_runs: 9 }
pools: { active: 9 }
trigger:
  manual: false
  event:
    - { source: github, type: pr.opened, where: { repo: api, label: bug } }
    - { source: github, type: pr.updated, where: { branch: \"feat/*\" } }
    - { source: github, type: pr.ci_failed }
    - { source: github, type: pr.review_received, where: { author: any } }
    - { source: github, type: pr.mentioned }
";

fn active_api() -> Value {
    let mut pushed = ada(2, "2026-11-10T11:00:00Z", "h2b", "feat/cache");
    pushed["updatedAt"] = json!("2026-11-10T12:00:48Z");
    pushed["reviews"]["nodes"] = json!([
        review(21, "APPROVED", Some("bob"), "2026-11-10T12:00:40Z"),
        review(22, "PENDING", Some("bob"), "2026-11-10T12:00:41Z"),
        review(23, "COMMENTED", Some("ada"), "2026-11-10T12:00:42Z"),
        review(24, "COMMENTED", Some("bob"), "2026-11-10T11:59:00Z"),
        review(25, "COMMENTED", None, "2026-11-10T12:00:43Z"),
    ]);
    pushed["comments"]["nodes"] = json!([
        comment(31, "bob", "ping @Ada, please", "2026-11-10T12:00:45Z"),
        comment(32, "bob", "@adam hi", "2026-11-10T12:00:45Z"),
        comment(33, "ada", "@ada note to self", "2026-11-10T12:00:45Z"),
        comment(
            34,
            "bob",
            "@ada fixed <!-- wtm:watch:i:s:h -->",
            "2026-11-10T12:00:45Z"
        ),
        comment(35, "bob", "write to bob@ada", "2026-11-10T12:00:45Z"),
    ]);
    let mut other = pr(Pr {
        number: 3,
        created_at: "2026-11-10T11:00:00Z",
        head: "h3",
        branch: "feat/other",
        author: Some("bob"),
    });
    other["commits"]["nodes"][0]["commit"]["committedDate"] = json!("2026-11-10T12:00:20Z");
    let mut unseen = ada(6, "2026-11-10T11:00:00Z", "h6", "feat/unseen");
    unseen["commits"]["nodes"][0]["commit"]["committedDate"] = json!("2026-11-10T12:00:20Z");
    answer(vec![
        ada(1, "2026-11-10T12:00:30Z", "h1", "feat/login"),
        pushed,
        other,
        ada(4, "2026-11-10T12:00:35Z", "h4", "wtm/watch/abc"),
        ada(5, "2026-11-10T11:00:00Z", "h5", "feat/old"),
        unseen,
    ])
}

fn failed_api_runs() -> Value {
    json!({ "workflow_runs": [
        run(900, 2, "2026-11-10T12:00:50Z", &[2], "h2b"),
        run(901, 1, "2026-11-10T11:00:00Z", &[2], "h2a"),
        run(902, 1, "2026-11-10T12:00:51Z", &[], "h4"),
        run(903, 1, "2026-11-10T12:00:51Z", &[], "zzz"),
    ]})
}

#[test]
fn matching_activity_fires_once_per_trigger_key_and_advances_the_cursor() {
    let mut harness = Harness::new();
    harness.scratch.define("watch", WATCH);
    harness.scratch.set_state("watch", true, &[]);
    harness.github.answer(
        "acme/api",
        Ok(answer(vec![
            ada(2, "2026-11-10T11:00:00Z", "h2a", "feat/cache"),
            ada(5, "2026-11-10T11:00:00Z", "h5", "feat/old"),
        ])),
    );

    assert_eq!(harness.poll(0), Vec::new());
    assert_eq!(harness.github.asked(), ["acme/api", "acme/web"]);
    let baseline = with_runs_since(T0, cursor(T0, &[(2, "h2a"), (5, "h5")]));
    assert_eq!(
        harness.scratch.cursors("watch"),
        BTreeMap::from([
            ("acme/api".to_string(), baseline.clone()),
            ("acme/web".to_string(), with_runs_since(T0, cursor(T0, &[]))),
        ])
    );

    harness.github.answer("acme/api", Ok(active_api()));
    harness.github.answer_runs("acme/api", failed_api_runs());
    harness.github.answer(
        "acme/web",
        Ok(answer(vec![ada(
            1,
            "2026-11-10T12:00:30Z",
            "w1",
            "feat/web",
        )])),
    );
    assert_eq!(harness.poll(30), Vec::new());
    assert_eq!(harness.github.asked(), Vec::<String>::new());
    let fired_now = harness.poll(60);

    assert_eq!(
        fired_now,
        vec![
            fired("watch", "pr:1:opened:h1"),
            fired("watch", "pr:2:updated:h2b"),
            fired("watch", "pr:2:review_received:21"),
            fired("watch", "pr:2:mentioned:31"),
            fired("watch", "pr:6:updated:h6"),
            fired("watch", "workflow_run:900:2"),
        ]
    );
    let payloads = harness.executed();
    assert_eq!(
        payloads[2],
        json!({
            "source": "github",
            "type": "pr.review_received",
            "repo": "acme/api",
            "concurrencyKey": "pr:2",
            "pr": {
                "number": 2,
                "title": "Fix login",
                "url": "https://github.com/acme/api/pull/2",
                "author": "ada",
                "headRefName": "feat/cache",
                "baseRefName": "main",
                "headSha": "h2b",
                "isDraft": false,
                "labels": ["Bug"],
                "assignees": [],
                "reviewRequests": [],
                "createdAt": "2026-11-10T11:00:00Z",
                "updatedAt": "2026-11-10T12:00:48Z"
            },
            "review": {
                "id": 21,
                "state": "APPROVED",
                "author": "bob",
                "body": "Looks good",
                "url": "https://github.com/acme/api/pull/2#pullrequestreview-21",
                "submittedAt": "2026-11-10T12:00:40Z"
            },
            "comment": null,
            "workflowRun": null,
            "timelineEvent": null
        })
    );
    assert_eq!(payloads[3]["comment"]["body"], "ping @Ada, please");
    assert_eq!(
        payloads[5]["workflowRun"],
        json!({
            "id": 900, "attempt": 2, "name": "CI", "url": "https://github.com/acme/api/actions/runs/900",
            "headSha": "h2b", "event": "pull_request", "updatedAt": "2026-11-10T12:00:50Z"
        })
    );
    let cursors = harness.scratch.cursors("watch");
    assert_eq!(
        cursors["acme/api"],
        with_runs_since(
            "2026-11-10T12:00:51.000Z",
            cursor(
                "2026-11-10T12:00:48.000Z",
                &[
                    (1, "h1"),
                    (2, "h2b"),
                    (3, "h3"),
                    (4, "h4"),
                    (5, "h5"),
                    (6, "h6")
                ]
            )
        )
    );
    assert_eq!(
        cursors["acme/web"],
        with_runs_since(T0, cursor("2026-11-10T12:00:30.000Z", &[(1, "w1")]))
    );

    harness.github.answer("acme/api", Ok(active_api()));
    harness.github.answer_runs("acme/api", failed_api_runs());
    assert_eq!(harness.poll(120), Vec::new());

    harness
        .scratch
        .set_state("watch", true, &[("acme/api", baseline)]);
    harness.github.answer("acme/api", Ok(active_api()));
    harness.github.answer_runs("acme/api", failed_api_runs());
    let again = harness.poll(180);
    assert_eq!(again.len(), 6);
    assert!(again.iter().all(|(_, _, deduped, _)| *deduped));
    assert!(harness.executed().is_empty());
}

#[test]
fn runs_for_one_pull_request_serialize() {
    let mut harness = Harness::new();
    harness.scratch.define(
        "reviews",
        "target: { workspace: Acme, repos: [api] }\npools: { active: 9 }\ntrigger:\n  event:\n    - { source: github, type: pr.review_received, where: { author: me } }\n    - { source: github, type: pr.review_received, where: { author: Carol, branch: feat/c } }\n",
    );
    harness
        .scratch
        .set_state("reviews", true, &[("acme/api", cursor(T0, &[]))]);
    let mut first = ada(7, "2026-11-10T11:00:00Z", "h7", "feat/a");
    first["reviews"]["nodes"] = json!([
        review(71, "APPROVED", Some("bob"), "2026-11-10T12:00:10Z"),
        review(72, "CHANGES_REQUESTED", Some("eve"), "2026-11-10T12:00:20Z"),
    ]);
    let mut second = ada(8, "2026-11-10T11:00:00Z", "h8", "feat/b");
    second["reviews"]["nodes"] =
        json!([review(81, "APPROVED", Some("bob"), "2026-11-10T12:00:10Z")]);
    let mut theirs = pr(Pr {
        number: 9,
        created_at: "2026-11-10T11:00:00Z",
        head: "h9",
        branch: "feat/c",
        author: None,
    });
    theirs["reviews"]["nodes"] =
        json!([review(91, "APPROVED", Some("bob"), "2026-11-10T12:00:10Z")]);
    let mut carols = pr(Pr {
        number: 10,
        created_at: "2026-11-10T11:00:00Z",
        head: "h10",
        branch: "feat/c",
        author: Some("carol"),
    });
    carols["reviews"]["nodes"] =
        json!([review(101, "APPROVED", Some("bob"), "2026-11-10T12:00:10Z")]);
    let mut elsewhere = carols.clone();
    elsewhere["number"] = json!(11);
    elsewhere["headRefName"] = json!("feat/c2");
    harness.github.answer(
        "acme/api",
        Ok(answer(vec![first, second, theirs, carols, elsewhere])),
    );

    assert_eq!(
        harness.poll(0),
        vec![
            fired("reviews", "pr:7:review_received:71"),
            (
                "reviews".into(),
                "pr:7:review_received:72".into(),
                false,
                Some(SkipReason::AlreadyRunning)
            ),
            fired("reviews", "pr:8:review_received:81"),
            fired("reviews", "pr:10:review_received:101"),
        ]
    );
}

fn timeline(typename: &str, id: &str, created_at: &str, subject: Value) -> Value {
    let mut event = json!({
        "__typename": typename, "id": id, "createdAt": created_at, "actor": { "login": "bob" }
    });
    if let Value::Object(fields) = subject {
        event.as_object_mut().unwrap().extend(fields);
    }
    event
}

fn requested(id: &str, created_at: &str, reviewer: Value) -> Value {
    timeline(
        "ReviewRequestedEvent",
        id,
        created_at,
        json!({ "requestedReviewer": reviewer }),
    )
}

fn assigned(id: &str, created_at: &str, login: &str) -> Value {
    let assignee = json!({ "assignee": { "login": login } });
    timeline("AssignedEvent", id, created_at, assignee)
}

fn labeled(id: &str, created_at: &str, name: &str) -> Value {
    let label = json!({ "label": { "name": name } });
    timeline("LabeledEvent", id, created_at, label)
}

const ASKS: &str = "target: { workspace: Acme, repos: [api] }
concurrency: { max_runs: 9 }
pools: { active: 9 }
trigger:
  manual: false
  event:
    - { source: github, type: pr.review_requested }
    - { source: github, type: pr.review_requested, where: { reviewer: core } }
    - { source: github, type: pr.assigned, where: { author: me } }
    - { source: github, type: pr.labeled, where: { label: ship } }
";

#[test]
fn review_requests_assignments_and_labels_still_in_place_fire_matching_triggers() {
    let mut harness = Harness::new();
    harness.scratch.define("asks", ASKS);
    harness.scratch.set_state(
        "asks",
        true,
        &[("acme/api", cursor(T0, &[(2, "h2"), (3, "h3")]))],
    );
    let mut theirs = pr(Pr {
        number: 2,
        created_at: "2026-11-10T11:00:00Z",
        head: "h2",
        branch: "feat/x",
        author: Some("bob"),
    });
    theirs["assignees"] = json!({ "nodes": [{ "login": "ada" }] });
    theirs["reviewRequests"] = json!({ "nodes": [
        { "requestedReviewer": { "login": "Ada" } },
        { "requestedReviewer": { "combinedSlug": "acme/core" } },
        { "requestedReviewer": null }
    ] });
    theirs["timelineItems"] = json!({ "nodes": [
        requested("RRE0", "2026-11-10T11:00:00Z", json!({ "login": "ada" })),
        requested("RRE1", "2026-11-10T12:00:10Z", json!({ "login": "ada" })),
        requested("RRE2", "2026-11-10T12:00:11Z", json!({ "combinedSlug": "acme/core" })),
        requested("RRE3", "2026-11-10T12:00:12Z", json!({ "login": "carol" })),
        requested("RRE4", "2026-11-10T12:00:12Z", Value::Null),
        assigned("AE1", "2026-11-10T12:00:13Z", "ada"),
        timeline("ClosedEvent", "CE1", "2026-11-10T12:00:14Z", Value::Null),
    ] });
    let mut mine = ada(3, "2026-11-10T11:00:00Z", "h3", "feat/y");
    mine["labels"] = json!({ "nodes": [{ "name": "Bug" }, { "name": "Ship" }] });
    mine["assignees"] = json!({ "nodes": [{ "login": "ada" }] });
    mine["timelineItems"] = json!({ "nodes": [
        assigned("AE2", "2026-11-10T12:00:20Z", "ada"),
        assigned("AE3", "2026-11-10T12:00:21Z", "bob"),
        labeled("LE2", "2026-11-10T12:00:22Z", "ship"),
        labeled("LE3", "2026-11-10T12:00:23Z", "Bug"),
        labeled("LE4", "2026-11-10T12:00:24Z", "gone"),
    ] });
    harness
        .github
        .answer("acme/api", Ok(answer(vec![theirs, mine])));

    assert_eq!(
        harness.poll(0),
        vec![
            fired("asks", "pr:2:review_requested:RRE1"),
            fired("asks", "pr:2:review_requested:RRE2"),
            fired("asks", "pr:3:assigned:AE2"),
            fired("asks", "pr:3:labeled:LE2"),
        ]
    );
    let payloads = harness.executed();
    assert_eq!(payloads[1]["type"], "pr.review_requested");
    assert_eq!(payloads[1]["pr"]["author"], "bob");
    assert_eq!(payloads[1]["pr"]["assignees"], json!(["ada"]));
    assert_eq!(
        payloads[1]["pr"]["reviewRequests"],
        json!(["Ada", "acme/core"])
    );
    assert_eq!(
        payloads[1]["timelineEvent"],
        json!({
            "id": "RRE2", "actor": "bob", "createdAt": "2026-11-10T12:00:11Z",
            "requestedReviewer": "acme/core", "assignee": null, "label": null
        })
    );
    assert_eq!(payloads[2]["timelineEvent"]["assignee"], "ada");
    assert_eq!(payloads[3]["timelineEvent"]["label"], "ship");
    assert_eq!(
        harness.scratch.cursors("asks")["acme/api"].since,
        "2026-11-10T12:00:24.000Z"
    );
}

const REVIEWS_FOR_ME: &str = "target: { workspace: Acme, repos: [api] }
concurrency: { max_runs: 9 }
pools: { active: 9 }
trigger:
  manual: false
  event: [{ source: github, type: pr.review_requested }, { source: github, type: pr.updated, where: { author: any } }]
";

fn awaiting(number: u64, reviewer: &str, requests: Vec<Value>) -> Value {
    let mut pr = pr(Pr {
        number,
        created_at: "2026-11-10T11:00:00Z",
        head: "h",
        branch: "feat/x",
        author: Some("bob"),
    });
    pr["reviewRequests"] = json!({ "nodes": [{ "requestedReviewer": { "login": reviewer } }] });
    pr["timelineItems"] = json!({ "nodes": requests });
    pr
}

fn asks_ada(id: &str, created_at: &str) -> Value {
    requested(id, created_at, json!({ "login": "ada" }))
}

fn reopened_after(since: &str) -> Harness {
    let harness = Harness::new();
    harness.scratch.define("asks", REVIEWS_FOR_ME);
    harness
        .scratch
        .set_state("asks", true, &[("acme/api", cursor(since, &[]))]);
    harness
}

#[test]
fn requests_made_while_closed_fire_once_outside_the_latest_updated_pull_requests() {
    let mut harness = reopened_after("2026-11-10T09:00:00Z");
    let mut latest = ada(50, "2026-11-10T08:00:00Z", "h50", "feat/y");
    latest["commits"] = json!({ "nodes": [] });
    latest["updatedAt"] = json!("2026-11-10T11:30:00Z");
    let asked = awaiting(
        2,
        "ada",
        vec![
            asks_ada("RRE1", "2026-11-10T09:10:00Z"),
            asks_ada("RRE2", "2026-11-10T09:20:00Z"),
            requested("RRE3", "2026-11-10T09:30:00Z", json!({ "login": "carol" })),
        ],
    );
    let asked_before = awaiting(3, "ada", vec![asks_ada("RRE4", "2026-11-10T08:00:00Z")]);
    let withdrawn = awaiting(4, "carol", vec![asks_ada("RRE5", "2026-11-10T09:20:00Z")]);
    harness.github.answer(
        "acme/api",
        Ok(answer_awaiting_review(
            vec![latest],
            vec![asked, asked_before, withdrawn],
        )),
    );

    assert_eq!(
        harness.poll(0),
        vec![fired("asks", "pr:2:review_requested:RRE2")]
    );
    let saved = &harness.scratch.cursors("asks")["acme/api"];
    assert_eq!(saved.since, "2026-11-10T11:30:00.000Z");
    assert_eq!(saved.heads.keys().collect::<Vec<_>>(), [&50]);
    assert_eq!(harness.poll(60), Vec::new());
}

#[test]
fn a_request_found_both_ways_fires_once() {
    let mut harness = reopened_after(T0);
    let asked = awaiting(2, "ada", vec![asks_ada("RRE1", "2026-11-10T12:00:10Z")]);
    harness.github.answer(
        "acme/api",
        Ok(answer_awaiting_review(vec![asked.clone()], vec![asked])),
    );

    let requests: Vec<_> = harness
        .poll(0)
        .into_iter()
        .filter(|(_, key, ..)| key.contains("review_requested"))
        .collect();
    assert_eq!(requests, vec![fired("asks", "pr:2:review_requested:RRE1")]);
}

#[test]
fn requests_of_a_renamed_repository_are_searched_under_its_current_name() {
    let mut harness = reopened_after("2026-11-10T09:00:00Z");
    let renamed = ("acme/api".to_string(), "acme/core-api".to_string());
    harness.github.renamed.lock().unwrap().extend([renamed]);
    let asked = awaiting(2, "ada", vec![asks_ada("RRE1", "2026-11-10T09:10:00Z")]);
    harness.github.answer(
        "acme/api",
        Ok(answer_awaiting_review(Vec::new(), vec![asked])),
    );

    assert_eq!(
        harness.poll(0),
        vec![fired("asks", "pr:2:review_requested:RRE1")]
    );
}

#[test]
fn a_failed_search_keeps_the_cursor_for_the_next_poll() {
    let mut harness = reopened_after("2026-11-10T09:00:00Z");
    let mut failed = answer(vec![ada(50, "2026-11-10T11:30:00Z", "h50", "feat/y")]);
    failed["data"]["search"] = Value::Null;
    harness.github.answer("acme/api", Ok(failed));

    assert_eq!(harness.poll(0), Vec::new());
    assert_eq!(
        harness.scratch.cursors("asks")["acme/api"].since,
        "2026-11-10T09:00:00Z"
    );
}

#[test]
fn only_triggers_for_the_owners_reviews_search_for_them() {
    let mut harness = Harness::new();
    harness.scratch.define(
        "team",
        "target: { workspace: Acme, repos: [api] }
trigger:
  event: [{ source: github, type: pr.review_requested, where: { reviewer: core } }]
",
    );
    harness.scratch.set_state("team", true, &[]);
    harness.poll(0);
    assert!(
        !harness.triggers.service.polls["acme/api"]
            .fields
            .awaiting_review
    );
}

const LISTENER: &str = "target: { workspace: Acme, repos: [api] }
trigger:
  event: [{ source: github, type: pr.opened }]
";

#[test]
fn repositories_are_polled_once_due_and_back_off_after_failures_and_a_spent_rate_limit() {
    let mut harness = Harness::new();
    harness.scratch.define("listener", LISTENER);
    harness.scratch.define(
        "scheduled",
        "target: { workspace: Acme, repos: [api] }\ntrigger: { cli: true }\n",
    );
    harness.scratch.define(
        "elsewhere",
        "target: { workspace: Acme, repos: [api, web] }\ntrigger:\n  event: [{ source: github, type: pr.opened, where: { repo: web } }]\n",
    );
    harness.scratch.define("paused", LISTENER);
    harness.scratch.define("broken", LISTENER);
    harness
        .scratch
        .set_state("listener", true, &[("acme/api", cursor("not a date", &[]))]);
    harness.scratch.set_state("elsewhere", true, &[]);
    harness
        .scratch
        .set_state("paused", false, &[("acme/api", cursor(T0, &[]))]);
    harness.scratch.set_state("broken", true, &[]);
    fs::write(harness.scratch.0.join("automations/broken/state.json"), "{").unwrap();
    let mut spent = answer(Vec::new());
    spent["data"]["rateLimit"] = json!({ "remaining": 50, "resetAt": "2026-11-10T12:10:00Z" });
    harness.github.answer("acme/api", Ok(spent));

    harness.poll(0);
    assert_eq!(harness.github.asked(), ["acme/api"]);
    assert_eq!(
        harness.scratch.cursors("listener")["acme/api"],
        with_runs_since(T0, cursor(T0, &[]))
    );
    assert!(harness.scratch.cursors("paused").is_empty());
    assert!(harness.scratch.cursors("scheduled").is_empty());
    assert!(harness.scratch.cursors("elsewhere").is_empty());

    for seconds in [60, 180, 420] {
        harness.poll(seconds);
        assert_eq!(harness.github.asked(), Vec::<String>::new());
    }
    harness.poll(900);
    assert_eq!(harness.github.asked(), ["acme/api", "acme/web"]);
    assert_eq!(
        harness
            .scratch
            .cursors("elsewhere")
            .keys()
            .collect::<Vec<_>>(),
        ["acme/web"]
    );

    harness
        .github
        .answer("acme/api", Err("GitHub command failed".into()));
    harness.poll(960);
    assert_eq!(harness.github.asked(), ["acme/api", "acme/web"]);
    assert_eq!(harness.github.asked_snapshots(), [["acme/api"]]);
    harness.poll(1020);
    assert!(harness.github.asked().is_empty());
    assert_eq!(harness.github.asked_snapshots(), [["acme/web"]]);
    harness.github.answer(
        "acme/api",
        Ok(answer(vec![ada(1, "2026-11-10T12:17:00Z", "h1", "feat/a")])),
    );
    assert_eq!(
        harness.poll(1080),
        vec![fired("listener", "pr:1:opened:h1")]
    );
}

const BOTH: &str = "target: { workspace: Acme, repos: [api, web] }
concurrency: { max_runs: 9 }
pools: { active: 9 }
trigger:
  manual: false
  event:
    - { source: github, type: pr.opened }
    - { source: github, type: pr.review_received }
";

const BOTH_WITH_API_RUNS: &str = "target: { workspace: Acme, repos: [api, web] }
concurrency: { max_runs: 9 }
pools: { active: 9 }
trigger:
  manual: false
  event:
    - { source: github, type: pr.opened }
    - { source: github, type: pr.ci_failed, where: { repo: api } }
";

/// Listens to both repositories, each with one old pull request, and reads them until a snapshot
/// is enough to know they did not change.
fn settled(frontmatter: &str) -> Harness {
    let mut harness = Harness::new();
    harness.scratch.define("both", frontmatter);
    harness.scratch.set_state("both", true, &[]);
    for slug in ["acme/api", "acme/web"] {
        harness.github.answer(slug, Ok(answer(vec![old_pr()])));
    }
    harness.poll(0);
    harness.poll(60);
    assert_eq!(
        harness.github.asked(),
        ["acme/api", "acme/web", "acme/api", "acme/web"]
    );
    assert!(harness.github.asked_snapshots().is_empty());
    harness.github.asked_runs();
    harness
}

fn old_pr() -> Value {
    ada(1, "2026-11-10T11:00:00Z", "h1", "feat/a")
}

fn opened_pr() -> Value {
    ada(2, "2026-11-10T12:01:30Z", "h2", "feat/b")
}

#[test]
fn a_pass_without_changes_asks_for_one_snapshot_of_every_repository() {
    let mut harness = settled(BOTH);

    assert_eq!(harness.poll(120), Vec::new());

    assert_eq!(harness.github.asked_snapshots(), [["acme/api", "acme/web"]]);
    assert!(harness.github.asked().is_empty());
    assert!(harness.github.asked_runs().is_empty());
}

#[test]
fn only_the_repository_that_changed_is_read_and_once_more_for_late_reviews() {
    let mut harness = settled(BOTH);
    let mut reviewed = old_pr();
    reviewed["updatedAt"] = json!("2026-11-10T12:01:30Z");
    harness
        .github
        .answer("acme/api", Ok(answer(vec![reviewed.clone()])));
    assert_eq!(harness.poll(120), Vec::new());
    assert_eq!(harness.github.asked(), ["acme/api"]);
    harness.github.asked_snapshots();

    reviewed["reviews"]["nodes"] =
        json!([review(11, "APPROVED", Some("bob"), "2026-11-10T12:01:37Z")]);
    harness
        .github
        .answer("acme/api", Ok(answer(vec![reviewed])));
    assert_eq!(
        harness.poll(180),
        vec![fired("both", "pr:1:review_received:11")]
    );
    assert_eq!(harness.github.asked(), ["acme/api"]);
    assert_eq!(harness.github.asked_snapshots(), [["acme/web"]]);

    assert_eq!(harness.poll(240), Vec::new());
    assert!(harness.github.asked().is_empty());
    assert_eq!(harness.github.asked_snapshots(), [["acme/api", "acme/web"]]);
}

#[test]
fn a_change_whose_read_fails_stays_pending() {
    let mut harness = settled(BOTH);
    harness
        .github
        .answer("acme/api", Err("GitHub command failed".into()));
    assert_eq!(harness.poll(120), Vec::new());
    assert_eq!(harness.github.asked(), ["acme/api"]);

    harness
        .github
        .answer("acme/api", Ok(answer(vec![opened_pr(), old_pr()])));
    assert_eq!(harness.poll(180), Vec::new());
    assert!(harness.github.asked().is_empty());
    assert_eq!(harness.poll(240), vec![fired("both", "pr:2:opened:h2")]);
}

#[test]
fn an_unreachable_repository_backs_off_alone() {
    let mut harness = settled(BOTH);
    harness
        .github
        .unreachable
        .lock()
        .unwrap()
        .push("acme/api".into());
    harness
        .github
        .answer("acme/web", Ok(answer(vec![opened_pr(), old_pr()])));

    assert_eq!(harness.poll(120), vec![fired("both", "pr:2:opened:h2")]);
    assert_eq!(harness.github.asked(), ["acme/web"]);
    harness.github.asked_snapshots();

    harness.poll(180);
    harness.poll(240);
    assert_eq!(harness.github.asked(), ["acme/web", "acme/api"]);
    assert_eq!(harness.github.asked_snapshots(), [["acme/web"]]);
}

#[test]
fn a_failed_snapshot_query_backs_off_and_then_reads_each_repository() {
    let mut harness = settled(BOTH);
    *harness.github.snapshots_fail.lock().unwrap() = true;
    harness
        .github
        .answer("acme/api", Ok(answer(vec![opened_pr(), old_pr()])));

    assert_eq!(harness.poll(120), Vec::new());
    assert_eq!(harness.poll(180), Vec::new());
    assert!(harness.github.asked().is_empty());
    assert_eq!(harness.github.asked_snapshots().len(), 1);

    assert_eq!(harness.poll(240), vec![fired("both", "pr:2:opened:h2")]);
    assert_eq!(harness.github.asked(), ["acme/api", "acme/web"]);
}

#[test]
fn failed_runs_are_only_asked_for_where_listened_to_and_fire_without_other_changes() {
    let mut harness = settled(BOTH_WITH_API_RUNS);
    let failed = run(900, 1, "2026-11-10T12:01:30Z", &[1], "h1");
    harness
        .github
        .answer_runs("acme/api", json!({ "workflow_runs": [failed] }));

    assert_eq!(harness.poll(120), vec![fired("both", "workflow_run:900:1")]);

    assert!(!*harness.github.runs_asked_after_snapshots.lock().unwrap());
    assert_eq!(harness.github.asked_snapshots().len(), 1);
    assert!(harness.github.asked().is_empty());
    assert_eq!(harness.github.asked_runs(), ["acme/api"]);
}

#[test]
fn a_failed_run_query_keeps_the_changes_read_with_it_pending() {
    let mut harness = settled(BOTH_WITH_API_RUNS);
    harness
        .github
        .answer("acme/api", Ok(answer(vec![opened_pr(), old_pr()])));
    harness
        .github
        .answer_runs("acme/api", json!({ "message": "Bad gateway" }));

    assert_eq!(harness.poll(120), Vec::new());
    assert_eq!(harness.poll(240), vec![fired("both", "pr:2:opened:h2")]);
}

#[test]
fn a_panic_reading_the_failed_runs_of_a_repository_does_not_stop_the_others() {
    let mut harness = settled(BOTH_WITH_API_RUNS);
    *harness.github.runs_panic.lock().unwrap() = true;
    let in_api = ada(3, "2026-11-10T12:01:30Z", "h3", "feat/c");
    harness
        .github
        .answer("acme/api", Ok(answer(vec![in_api, old_pr()])));
    harness
        .github
        .answer("acme/web", Ok(answer(vec![opened_pr(), old_pr()])));

    assert_eq!(harness.poll(120), vec![fired("both", "pr:2:opened:h2")]);

    *harness.github.runs_panic.lock().unwrap() = false;
    assert_eq!(harness.poll(240), vec![fired("both", "pr:3:opened:h3")]);
}

#[test]
fn a_panic_reading_the_snapshots_only_delays_the_changes() {
    let mut harness = settled(BOTH);
    *harness.github.snapshots_panic.lock().unwrap() = true;
    harness
        .github
        .answer("acme/api", Ok(answer(vec![opened_pr(), old_pr()])));

    let during = harness.poll(120);
    *harness.github.snapshots_panic.lock().unwrap() = false;
    let after = harness.poll(240);

    assert_eq!(
        [during, after].concat(),
        vec![fired("both", "pr:2:opened:h2")]
    );
}

#[test]
fn listening_to_failed_runs_later_does_not_fire_the_earlier_ones() {
    let mut harness = settled(BOTH);
    harness.scratch.define("both", BOTH_WITH_API_RUNS);
    let earlier = run(900, 1, "2026-11-10T12:00:30Z", &[1], "h1");
    let later = run(901, 1, "2026-11-10T12:02:30Z", &[1], "h1");
    harness
        .github
        .answer_runs("acme/api", json!({ "workflow_runs": [earlier.clone()] }));
    harness
        .github
        .answer_runs("acme/api", json!({ "workflow_runs": [later, earlier] }));

    assert_eq!(harness.poll(120), Vec::new());
    assert_eq!(harness.poll(180), vec![fired("both", "workflow_run:901:1")]);
}

#[test]
fn cursors_without_an_instant_for_runs_fire_only_the_runs_after_since() {
    let mut harness = Harness::new();
    harness.scratch.define("both", BOTH_WITH_API_RUNS);
    let saved = cursor(T0, &[(1, "h1")]);
    harness
        .scratch
        .set_state("both", true, &[("acme/api", saved)]);
    harness
        .github
        .answer("acme/api", Ok(answer(vec![old_pr()])));
    let earlier = run(900, 1, "2026-11-10T11:59:00Z", &[1], "h1");
    let later = run(901, 1, "2026-11-10T12:00:30Z", &[1], "h1");
    harness
        .github
        .answer_runs("acme/api", json!({ "workflow_runs": [later, earlier] }));

    assert_eq!(harness.poll(60), vec![fired("both", "workflow_run:901:1")]);
}

#[test]
fn a_failed_run_does_not_hide_an_earlier_change_seen_after_it() {
    let mut harness = settled(BOTH_WITH_API_RUNS);
    let failed = run(900, 1, "2026-11-10T12:01:55Z", &[], "elsewhere");
    harness
        .github
        .answer_runs("acme/api", json!({ "workflow_runs": [failed] }));
    assert_eq!(harness.poll(120), Vec::new());

    harness
        .github
        .answer("acme/api", Ok(answer(vec![opened_pr(), old_pr()])));
    assert_eq!(harness.poll(180), vec![fired("both", "pr:2:opened:h2")]);
}

#[test]
fn a_spent_rate_limit_seen_in_a_snapshot_pauses_every_query() {
    let mut harness = settled(BOTH_WITH_API_RUNS);
    *harness.github.spent.lock().unwrap() = true;
    harness.poll(120);
    harness.github.asked_snapshots();
    harness.github.asked_runs();

    for seconds in [180, 300, 540] {
        harness.poll(seconds);
    }
    assert!(harness.github.asked().is_empty());
    assert!(harness.github.asked_snapshots().is_empty());
    assert!(harness.github.asked_runs().is_empty());

    harness.poll(1020);
    assert_eq!(harness.github.asked(), ["acme/api", "acme/web"]);
}

#[test]
fn activity_while_paused_never_fires_once_enabled_again() {
    let mut harness = settled(BOTH);
    harness.scratch.set_state("both", false, &[]);
    harness.poll(120);
    harness
        .github
        .answer("acme/api", Ok(answer(vec![opened_pr(), old_pr()])));
    harness.scratch.set_state("both", true, &[]);

    assert_eq!(harness.poll(180), Vec::new());
    assert_eq!(harness.poll(240), Vec::new());
    assert_eq!(
        harness.scratch.cursors("both")["acme/api"].heads,
        BTreeMap::from([(1, "h1".into()), (2, "h2".into())])
    );
}

#[test]
fn many_repositories_are_asked_for_in_batches() {
    let github = Arc::new(FakeGithub::default());
    let slugs: Vec<String> = (0..51).map(|index| format!("acme/r{index}")).collect();
    for slug in &slugs {
        github.answer(slug, Ok(answer(Vec::new())));
    }
    let slugs: Vec<&str> = slugs.iter().map(String::as_str).collect();

    let snapshots = ActivityReader::new(github.clone()).snapshots(&slugs, 0);

    assert_eq!(snapshots.len(), 51);
    assert!(snapshots.iter().all(Result::is_ok));
    let batches = github.asked_snapshots();
    assert_eq!((batches[0].len(), batches[1].len()), (50, 1));
}

#[test]
fn repositories_without_a_github_origin_are_resolved_once_and_skipped() {
    let mut harness = Harness::new();
    harness.scratch.define(
        "docs",
        "target: { workspace: Acme, repos: [docs, wiki] }\ntrigger:\n  event: [{ source: github, type: pr.opened }]\n",
    );
    harness.scratch.set_state("docs", true, &[]);

    harness.poll(0);
    harness.poll(60);

    assert_eq!(harness.github.asked(), Vec::<String>::new());
    assert_eq!(*harness.github.resolved.lock().unwrap(), ["/repos/wiki"]);
    assert!(harness.scratch.cursors("docs").is_empty());
}

#[test]
fn activity_that_cannot_fire_still_moves_the_cursor_and_unsaved_cursors_are_logged() {
    let mut harness = Harness::new();
    harness.scratch.define("listener", LISTENER);
    harness
        .scratch
        .set_state("listener", true, &[("acme/api", cursor(T0, &[]))]);
    let mut huge = ada(1, "2026-11-10T12:00:30Z", "h1", "feat/a");
    huge["title"] = json!("x".repeat(70 * 1024));
    harness.github.answer("acme/api", Ok(answer(vec![huge])));

    assert_eq!(harness.poll(0), Vec::new());
    assert!(harness.executed().is_empty());
    assert_eq!(
        harness.scratch.cursors("listener")["acme/api"],
        with_runs_since(T0, cursor("2026-11-10T12:00:30.000Z", &[(1, "h1")]))
    );

    harness.scratch.define("paused", LISTENER);
    harness
        .scratch
        .set_state("paused", false, &[("acme/api", cursor(T0, &[]))]);
    let lock = harness.scratch.0.join("automations/paused/.lock");
    fs::remove_file(&lock).unwrap();
    fs::create_dir(&lock).unwrap();
    harness.poll(60);
    assert_eq!(
        harness.scratch.cursors("paused")["acme/api"],
        cursor(T0, &[])
    );
}

#[test]
fn bodies_are_cut_and_mentions_follow_github_logins() {
    let long = "y".repeat(MAX_BODY_CHARS + 10);
    assert_eq!(cut(&long).chars().count(), MAX_BODY_CHARS);
    assert!(mentions("@ada", "ada"));
    assert!(mentions("cc (@ADA)", "ada"));
    assert!(!mentions("@ada-bot", "ada"));
    assert!(!mentions("me@ada", "ada"));
    assert!(!mentions("@ada", ""));
}

#[test]
fn own_branches_are_those_naming_the_automation() {
    let entries = {
        let scratch = Scratch::new();
        for (name, branch) in [
            ("named", "bots/{automation}/{run.short_id}"),
            ("generic", "fix/{run.short_id}"),
        ] {
            scratch.define(
                name,
                &format!("target: {{ workspace: Acme, repos: [api], branch: \"{branch}\" }}\n"),
            );
        }
        scratch.entries()
    };
    let own = |name: &str| {
        let definition = entries
            .iter()
            .find(|entry| entry.name == name)
            .and_then(|entry| entry.definition.as_ref())
            .unwrap();
        Own::of(definition).branch_prefix
    };
    assert_eq!(own("named").as_deref(), Some("bots/named/"));
    assert_eq!(own("generic"), None);
}

#[test]
fn the_reader_reports_unexpected_answers() {
    let github = Arc::new(FakeGithub::default());
    let reader = ActivityReader::new(github.clone());
    assert_eq!(
        reader
            .activity("acme", 0, ActivityFields::default(), None)
            .unwrap_err(),
        "acme is not owner/name".into()
    );
    github.answer(
        "acme/api",
        Ok(json!({ "data": { "viewer": { "login": "ada" }, "repository": null } })),
    );
    assert_eq!(
        reader
            .activity("acme/api", 0, ActivityFields::default(), None)
            .unwrap_err(),
        "GitHub has no repository acme/api".into()
    );
    github.answer("acme/api", Ok(json!({ "errors": [{ "message": "Bad" }] })));
    assert!(reader
        .activity("acme/api", 0, ActivityFields::default(), None)
        .unwrap_err()
        .to_string()
        .starts_with("Unexpected GitHub answer"));
    github.answer_runs("acme/api", json!({ "message": "Not Found" }));
    assert!(reader
        .failed_runs("acme/api", 0, None)
        .unwrap_err()
        .to_string()
        .starts_with("Unexpected GitHub answer"));
    github.answer_runs(
        "acme/api",
        json!({ "workflow_runs": [{ "id": 1, "run_attempt": 1, "head_sha": "h", "html_url": "u", "created_at": T0, "updated_at": T0, "pull_requests": [{ "number": 4 }] }] }),
    );
    let bare = answer(vec![json!({
        "number": 4, "title": "T", "url": "u", "createdAt": T0, "updatedAt": T0,
        "headRefName": "b", "baseRefName": "main", "headRefOid": "h", "author": null,
        "commits": { "nodes": [] }
    })]);
    github.answer("acme/api", Ok(bare));
    let activity = reader
        .activity("acme/api", 0, ActivityFields::default(), None)
        .unwrap();
    assert_eq!(activity.viewer, "ada");
    let parsed = &activity.pull_requests[0];
    assert_eq!(
        (parsed.author.as_str(), parsed.committed_at.as_deref()),
        ("", None)
    );
    assert!(parsed.labels.is_empty() && parsed.reviews.is_empty() && !parsed.is_draft);
    let failed_runs = reader.failed_runs("acme/api", 0, None).unwrap().runs;
    assert_eq!(failed_runs[0].pull_requests, [4]);
    assert_eq!(failed_runs[0].name, None);
}

#[test]
fn github_remotes_name_their_repository() {
    for (url, slug) in [
        ("git@github.com:acme/api.git\n", Some("acme/api")),
        ("ssh://git@github.com/acme/api.git", Some("acme/api")),
        ("https://github.com/acme/api/", Some("acme/api")),
        ("https://gitlab.com/acme/api.git", None),
        ("https://github.com/acme", None),
        ("https://github.com//api", None),
        ("https://github.com/acme/api/pulls", None),
    ] {
        assert_eq!(github_slug(url).as_deref(), slug, "{url}");
    }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("wtm-gh-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn script(dir: &Path, body: &str) -> String {
    let path = dir.join("gh");
    write_executable(&path, &format!("#!/bin/sh\n{body}\n"));
    path.to_string_lossy().into_owned()
}

#[test]
fn the_cli_asks_gh_for_graphql_and_rest() {
    let dir = TempDir::new();
    let d = dir.0.display();
    let gh = CliGithub::with(&script(
        &dir.0,
        &format!(
            r#"printf '%s\n' "$*" >> "{d}/calls"
case "$1 $2" in
  "api graphql") cat > "{d}/input"; printf '%s' '{{"data":{{"ok":true}}}}' ;;
  *) printf '%s' '{{"workflow_runs":[]}}' ;;
esac"#
        ),
    ));

    assert_eq!(
        gh.graphql("query { ok }", json!({ "owner": "acme" }))
            .unwrap(),
        json!({ "data": { "ok": true } })
    );
    assert_eq!(
        gh.rest("repos/acme/api/actions/runs").unwrap(),
        json!({ "workflow_runs": [] })
    );
    let input: Value =
        serde_json::from_str(&fs::read_to_string(dir.0.join("input")).unwrap()).unwrap();
    assert_eq!(
        input,
        json!({ "query": "query { ok }", "variables": { "owner": "acme" } })
    );
    assert_eq!(
        fs::read_to_string(dir.0.join("calls"))
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        [
            "api graphql --hostname github.com --input -",
            "api --hostname github.com repos/acme/api/actions/runs",
        ]
    );
}

#[test]
fn the_cli_keeps_the_repositories_found_when_gh_fails_for_another() {
    let dir = TempDir::new();
    let partial = r#"{"data":{"viewer":{"login":"ada"},"repo0":null,"repo1":{}}}"#;
    let gh = CliGithub::with(&script(
        &dir.0,
        &format!("cat > /dev/null; printf '%s' '{partial}'; exit 1"),
    ));
    let answer = gh.graphql("query { ok }", json!({})).unwrap();
    assert_eq!(answer["data"]["repo1"], json!({}));
}

#[test]
fn cli_failures_never_carry_credentials_gh_printed() {
    let dir = TempDir::new();
    let failing = CliGithub::with(&script(
        &dir.0,
        "echo 'token ghp_secret123'; echo 'token ghp_secret123' >&2; exit 1",
    ));
    let error = failing
        .rest("repos/acme/api/actions/runs")
        .unwrap_err()
        .to_string();
    assert!(!error.contains("ghp_"), "{error}");
    let garbled = CliGithub::with(&script(&dir.0, "echo 'not json'"));
    assert_eq!(
        garbled.rest("x").unwrap_err().to_string(),
        "Invalid GitHub response"
    );
}

#[test]
fn the_cli_reads_the_github_origin_of_a_checkout() {
    let dir = TempDir::new();
    let checkout = dir.0.to_string_lossy().into_owned();
    let git = |args: &[&str]| {
        assert!(Command::new("git")
            .arg("-C")
            .arg(&dir.0)
            .args(args)
            .output()
            .unwrap()
            .status
            .success());
    };
    git(&["init", "--quiet"]);
    let gh = CliGithub::default();
    assert_eq!(
        gh.repository(&checkout).unwrap_err(),
        format!("{checkout} has no GitHub origin")
    );
    git(&["remote", "add", "origin", "git@github.com:acme/api.git"]);
    assert_eq!(gh.repository(&checkout).unwrap(), "acme/api");
}

#[test]
fn a_new_subscription_refreshes_only_the_repository_needing_more_fields() {
    let mut harness = settled(BOTH);
    harness.scratch.define(
        "more",
        "target: { workspace: Acme, repos: [api, web] }
trigger:
  event:
    - { source: github, type: pr.mentioned, where: { repo: api } }
    - { source: github, type: pr.review_requested, where: { repo: api } }
",
    );
    harness.scratch.set_state("more", true, &[]);
    harness.poll(120);
    assert_eq!(harness.github.asked(), ["acme/api"]);
    let queries = harness.github.selections.lock().unwrap();
    assert_eq!(queries[0]["comments"], false);
    assert_eq!(queries[0]["timeline"], false);
    assert_eq!(
        queries.last().unwrap(),
        &json!({
            "owner":"acme", "name":"api", "reviews":true, "comments":true, "timeline":true,
            "awaitingReview":true, "after":null,
            "awaitingReviewSearch":"is:open is:pr user-review-requested:@me repo:acme/api sort:updated-desc"
        })
    );
}

#[test]
fn each_event_type_requests_only_the_activity_it_needs() {
    let mut harness = Harness::new();
    let mut requested = |kind: &str, seconds: i64| {
        harness.scratch.define(
            "one",
            &format!(
                "target: {{ workspace: Acme, repos: [api] }}
trigger:
  event: [{{ source: github, type: {kind} }}]
"
            ),
        );
        harness.scratch.set_state("one", true, &[]);
        harness.poll(seconds);
        let fields = harness.triggers.service.polls["acme/api"].fields;
        (fields.reviews, fields.comments, fields.timeline)
    };
    assert_eq!(requested("pr.opened", 0), (false, false, false));
    assert_eq!(requested("pr.review_received", 60), (true, false, false));
    assert_eq!(requested("pr.updated", 120), (false, false, false));
    assert_eq!(requested("pr.mentioned", 180), (false, true, false));
    assert_eq!(requested("pr.ci_failed", 240), (false, false, false));
    assert_eq!(requested("pr.review_requested", 300), (false, false, true));
    assert_eq!(requested("pr.assigned", 360), (false, false, true));
    assert_eq!(requested("pr.labeled", 420), (false, false, true));
}

const CLOSED_AT: &str = "2026-11-10T09:00:00Z";

/// A page of pull requests updated by a mention of the owner, with `more` after it or not.
fn page_of(numbers: std::ops::Range<u64>, updated_at: &str, more: bool) -> Value {
    let prs = numbers.map(|number| {
        let mut pr = ada(number, "2026-11-01T00:00:00Z", "same", "feat/x");
        pr["updatedAt"] = json!(updated_at);
        pr["comments"]["nodes"] = json!([comment(number, "bob", "@ada look", updated_at)]);
        pr
    });
    let mut page = answer(prs.collect());
    page["data"]["repository"]["pullRequests"]["pageInfo"] =
        json!({ "hasNextPage": more, "endCursor": format!("after {updated_at}") });
    page
}

fn closed_while_listening_to(event: &str) -> Harness {
    let harness = Harness::new();
    harness.scratch.define(
        "closed",
        &format!(
            "target: {{ workspace: Acme, repos: [api] }}
concurrency: {{ max_runs: 9 }}
pools: {{ active: 999 }}
trigger:
  event: [{{ source: github, type: {event} }}]
"
        ),
    );
    harness
        .scratch
        .set_state("closed", true, &[("acme/api", cursor(CLOSED_AT, &[]))]);
    harness
}

fn answer_pages(harness: &Harness, pages: Vec<Value>) {
    for page in pages {
        harness.github.answer("acme/api", Ok(page));
    }
}

fn pages_asked_after(harness: &Harness) -> Vec<Value> {
    let selections = std::mem::take(&mut *harness.github.selections.lock().unwrap());
    selections
        .iter()
        .map(|asked| asked["after"].clone())
        .collect()
}

fn missed(harness: &Harness) -> BTreeMap<String, MissedActivity> {
    harness
        .scratch
        .store()
        .state("closed")
        .unwrap()
        .github_missed
}

#[test]
fn pull_requests_past_the_first_page_changed_while_closed_fire() {
    let mut harness = closed_while_listening_to("pr.mentioned");
    answer_pages(
        &harness,
        vec![
            page_of(1..3, "2026-11-10T11:00:00Z", true),
            page_of(3..5, "2026-11-10T10:00:00Z", true),
            page_of(5..7, "2026-11-10T02:00:00Z", true),
            page_of(1..3, "2026-11-10T11:00:00Z", true),
        ],
    );

    let keys: Vec<_> = harness
        .poll(0)
        .into_iter()
        .map(|(_, key, ..)| key)
        .collect();

    assert_eq!(
        keys,
        [
            "pr:1:mentioned:1",
            "pr:2:mentioned:2",
            "pr:3:mentioned:3",
            "pr:4:mentioned:4"
        ]
    );
    assert_eq!(
        pages_asked_after(&harness),
        [
            Value::Null,
            json!("after 2026-11-10T11:00:00Z"),
            json!("after 2026-11-10T10:00:00Z"),
            Value::Null
        ]
    );
    assert_eq!(missed(&harness), BTreeMap::new());
    assert!(harness.executor.1.lock().unwrap().is_empty());
}

#[test]
fn a_first_page_reaching_the_last_poll_is_the_only_one_read() {
    let mut harness = closed_while_listening_to("pr.mentioned");
    answer_pages(&harness, vec![page_of(1..3, "2026-11-10T02:59:00Z", true)]);

    assert_eq!(harness.poll(0), Vec::new());

    assert_eq!(pages_asked_after(&harness), [Value::Null]);
}

#[test]
fn a_first_poll_reads_one_page() {
    let mut harness = closed_while_listening_to("pr.mentioned");
    harness.scratch.set_state("closed", true, &[]);
    answer_pages(&harness, vec![page_of(1..3, "2026-11-10T11:00:00Z", true)]);

    assert_eq!(harness.poll(0), Vec::new());

    assert_eq!(pages_asked_after(&harness), [Value::Null]);
    assert_eq!(missed(&harness), BTreeMap::new());
}

#[test]
fn a_page_that_fails_while_catching_up_leaves_everything_pending() {
    let mut harness = closed_while_listening_to("pr.mentioned");
    let first = page_of(1..2, "2026-11-10T11:00:00Z", true);
    harness.github.answer("acme/api", Ok(first.clone()));
    harness
        .github
        .answer("acme/api", Err("GitHub command timed out".into()));
    assert_eq!(harness.poll(0), Vec::new());
    assert_eq!(
        harness.scratch.cursors("closed")["acme/api"].since,
        CLOSED_AT
    );

    answer_pages(
        &harness,
        vec![first, page_of(2..3, "2026-11-10T10:00:00Z", false)],
    );
    assert_eq!(harness.poll(120).len(), 2);
}

#[test]
fn pull_requests_past_the_limit_are_noted_once_as_missed() {
    let mut harness = closed_while_listening_to("pr.mentioned");
    let pages = (1..=10)
        .chain([1])
        .map(|number| page_of(number..number + 1, "2026-11-10T11:00:00Z", true));
    answer_pages(&harness, pages.collect());

    assert_eq!(harness.poll(0).len(), 10);

    let noted = BTreeMap::from([(
        "acme/api".to_string(),
        MissedActivity {
            at: T0.into(),
            since: "2026-11-10T09:00:00.000Z".into(),
        },
    )]);
    assert_eq!(pages_asked_after(&harness).len(), 11);
    assert_eq!(missed(&harness), noted);
    assert_eq!(*harness.executor.1.lock().unwrap(), ["closed"]);

    harness.poll(60);
    assert_eq!(missed(&harness), noted);
    assert_eq!(*harness.executor.1.lock().unwrap(), ["closed"]);
}

#[test]
fn the_snapshot_of_a_catch_up_matches_the_first_page() {
    let pull_requests = |count: u64| {
        let page = page_of(0..count, T0, false);
        let nodes = &page["data"]["repository"]["pullRequests"]["nodes"];
        serde_json::from_value(nodes.clone()).unwrap()
    };
    let snapshot = |count| {
        let read = Activity {
            pull_requests: pull_requests(count),
            ..Activity::default()
        };
        read.snapshot()
    };
    assert_eq!(snapshot(120), snapshot(50));
    assert_ne!(snapshot(50), snapshot(49));
}

fn failed_at(ids: std::ops::Range<u64>, updated_at: &str) -> Value {
    let runs = ids.map(|id| run(id, 1, updated_at, &[1], "h1"));
    json!({ "workflow_runs": runs.collect::<Vec<_>>() })
}

fn closed_with_failed_runs(pages: Vec<Value>) -> Harness {
    let harness = closed_while_listening_to("pr.ci_failed");
    answer_pages(&harness, vec![answer(vec![old_pr()])]);
    for page in pages {
        harness.github.answer_runs("acme/api", page);
    }
    harness
}

#[test]
fn failed_runs_past_the_latest_while_closed_fire() {
    let mut harness = closed_with_failed_runs(vec![
        failed_at(100..130, "2026-11-10T11:00:00Z"),
        failed_at(100..200, "2026-11-10T11:00:00Z"),
        failed_at(200..203, "2026-11-10T10:00:00Z"),
    ]);

    assert_eq!(harness.poll(0).len(), 103);

    assert_eq!(
        *harness.github.run_filters.lock().unwrap(),
        [
            "per_page=30",
            "per_page=100&page=1&created=%3E%3D2026-11-10T03:00:00Z",
            "per_page=100&page=2&created=%3E%3D2026-11-10T03:00:00Z"
        ]
    );
    assert_eq!(missed(&harness), BTreeMap::new());
}

#[test]
fn latest_failed_runs_reaching_the_last_poll_are_the_only_ones_read() {
    let mut harness = closed_with_failed_runs(vec![failed_at(100..130, "2026-11-10T02:59:00Z")]);

    assert_eq!(harness.poll(0), Vec::new());

    assert_eq!(*harness.github.run_filters.lock().unwrap(), ["per_page=30"]);
}

#[test]
fn failed_runs_past_the_limit_are_noted_as_missed() {
    let mut pages = vec![failed_at(0..30, "2026-11-10T11:00:00Z")];
    pages.extend((0..5).map(|_| failed_at(0..100, "2026-11-10T11:00:00Z")));
    let mut harness = closed_with_failed_runs(pages);

    harness.poll(0);

    assert_eq!(harness.github.run_filters.lock().unwrap().len(), 6);
    assert_eq!(
        missed(&harness)["acme/api"].since,
        "2026-11-10T09:00:00.000Z"
    );
}

#[test]
fn a_pull_request_updated_while_catching_up_keeps_its_earlier_activity() {
    let mut harness = closed_while_listening_to("pr.mentioned");
    let mut moved = page_of(9..10, "2026-11-10T10:00:00Z", true);
    let updated_at = "/data/repository/pullRequests/nodes/0/updatedAt";
    *moved.pointer_mut(updated_at).unwrap() = json!("2026-11-10T11:59:00Z");
    answer_pages(
        &harness,
        vec![
            page_of(1..2, "2026-11-10T11:00:00Z", true),
            page_of(2..3, "2026-11-10T02:00:00Z", false),
            moved,
        ],
    );

    let keys: Vec<_> = harness
        .poll(0)
        .into_iter()
        .map(|(_, key, ..)| key)
        .collect();

    assert_eq!(keys, ["pr:9:mentioned:9", "pr:1:mentioned:1"]);
}

#[test]
fn a_poll_soon_after_another_does_not_read_past_its_cursor() {
    let mut harness = closed_while_listening_to("pr.mentioned");
    answer_pages(
        &harness,
        vec![
            page_of(1..3, "2026-11-10T02:00:00Z", true),
            page_of(1..3, "2026-11-10T08:59:00Z", true),
        ],
    );
    harness.poll(0);
    harness.poll(60);

    assert_eq!(pages_asked_after(&harness), [Value::Null, Value::Null]);
}

#[test]
fn requests_the_search_finds_need_no_catching_up() {
    let mut harness = closed_while_listening_to("pr.review_requested");
    answer_pages(&harness, vec![page_of(1..3, "2026-11-10T11:00:00Z", true)]);

    harness.poll(0);

    assert_eq!(pages_asked_after(&harness), [Value::Null]);
    assert_eq!(missed(&harness), BTreeMap::new());
}
