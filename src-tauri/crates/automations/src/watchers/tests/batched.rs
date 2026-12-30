use super::*;

/// GitHub's answer to a grouped query and its variables.
type Answer = Box<dyn Fn(&str, &Value) -> Value + Send + Sync>;

/// GitHub answering each grouped query with `answer`, and what was asked of it.
struct Grouped {
    answer: Answer,
    queries: Mutex<Vec<String>>,
}

impl Grouped {
    fn answering(answer: impl Fn(&str, &Value) -> Value + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            answer: Box::new(answer),
            queries: Mutex::default(),
        })
    }

    fn queries(&self) -> Vec<String> {
        self.queries.lock().unwrap().clone()
    }
}

impl WatchForge for Grouped {
    fn graphql(&self, query: &str, variables: Value) -> Result<Value, ServiceError> {
        self.queries.lock().unwrap().push(query.to_string());
        Ok((self.answer)(query, &variables))
    }

    fn branch_pull_request(&self, _: &Path, branch: &str) -> Result<Option<String>, ServiceError> {
        Err(format!("gh: no repository for {branch}").into())
    }

    fn comment(&self, _: &str, _: &str) -> Result<(), ServiceError> {
        unreachable!("no review is requested")
    }

    fn integrated(&self, _: &Path, _: u64, _: &str, _: &str) -> Result<bool, String> {
        unreachable!("no PR closed without merging")
    }
}

fn url(repo: &str, number: u64) -> String {
    format!("https://github.com/o/{repo}/pull/{number}")
}

fn pr_state(repo: &str, number: u64, merged: bool) -> Value {
    json!({
        "url": url(repo, number), "number": number,
        "state": if merged { "MERGED" } else { "OPEN" },
        "mergedAt": merged.then_some("2026-11-05T12:30:00Z"), "headRefOid": HEAD,
        "baseRefName": "main", "mergeable": "MERGEABLE",
    })
}

fn waiting_on(pr: &str) -> Waiting {
    Waiting {
        history: vec![effect("github.pr_create", pr)],
        ..Waiting::published()
    }
}

fn integrated(pr: &str) -> WatchVerdict {
    WatchVerdict::Succeeded(Some(json!({
        "verdict": "merged", "pr": pr, "head": HEAD, "base": "main",
        "merged_at": "2026-11-05T12:30:00Z",
    })))
}

/// o/r#7 merged, o/r#8 deleted, o/r#9 open and o/gone not found.
fn partial_answer(query: &str, variables: &Value) -> Value {
    let mut data =
        json!({ "rateLimit": { "remaining": 4_000, "resetAt": "2026-11-05T13:00:00Z" } });
    let mut errors = Vec::new();
    for index in 0.. {
        let (alias, name) = (format!("repo{index}"), &variables[format!("name{index}")]);
        if name.is_null() {
            break;
        }
        if name == "gone" {
            data[&alias] = Value::Null;
            errors.push(json!({ "type": "NOT_FOUND", "path": [alias],
                "message": "Could not resolve to a Repository with the name 'o/gone'." }));
            continue;
        }
        data[&alias] = json!({});
        for (number, pr) in [
            (7, pr_state("r", 7, true)),
            (8, Value::Null),
            (9, pr_state("r", 9, false)),
        ] {
            let pr_alias = format!("pr{number}");
            if !query.contains(&format!("{pr_alias}:")) {
                continue;
            }
            if pr.is_null() {
                errors.push(json!({ "type": "NOT_FOUND", "path": [alias, pr_alias],
                    "message": "Could not resolve to a PullRequest with the number of 8." }));
            }
            data[&alias][pr_alias] = pr;
        }
    }
    json!({ "data": data, "errors": errors })
}

#[test]
fn the_waits_due_in_a_tick_are_asked_in_one_query() {
    let forge = Grouped::answering(partial_answer);
    let watchers = registry_with(forge.clone(), inline());
    let prs = [url("r", 7), url("r", 9), url("gone", 1)];
    let check = |pr: &str, now_ms: u64| {
        waiting_on(pr).check_only(&watchers, PR_INTEGRATED, json!({}), now_ms)
    };

    for pr in &prs {
        assert_eq!(check(pr, NOW), WatchVerdict::Pending);
    }
    assert!(forge.queries().is_empty());
    watchers.flush();
    watchers.flush();

    let queries = forge.queries();
    assert_eq!(queries.len(), 1);
    assert!(
        queries[0].contains("pr7:") && queries[0].contains("pr9:") && queries[0].contains("pr1:")
    );
    assert_eq!(check(&prs[0], NOW), integrated(&prs[0]));
    assert_eq!(check(&prs[1], NOW), WatchVerdict::Pending);
    assert_eq!(check(&prs[2], NOW), WatchVerdict::Pending);
}

#[test]
fn a_deleted_pr_or_a_missing_repository_backs_off_only_its_own_wait() {
    let forge = Grouped::answering(partial_answer);
    let watchers = registry_with(forge.clone(), inline());
    let prs = [url("r", 9), url("r", 8), url("gone", 1)];
    let tick = |now_ms: u64| {
        let verdicts: Vec<WatchVerdict> = prs
            .iter()
            .map(|pr| waiting_on(pr).check_only(&watchers, PR_INTEGRATED, json!({}), now_ms))
            .collect();
        watchers.flush();
        verdicts
    };

    tick(NOW);
    tick(NOW + 60_000);

    let queries = forge.queries();
    assert_eq!(queries.len(), 2);
    assert!(queries[1].contains("pr9:"), "{}", queries[1]);
    assert!(
        !queries[1].contains("pr8:") && !queries[1].contains("gone"),
        "{}",
        queries[1]
    );
    assert_eq!(tick(NOW + 120_000), vec![WatchVerdict::Pending; 3]);
    assert_eq!(forge.queries().len(), 3);
    assert!(forge.queries()[2].contains("pr8:") && forge.queries()[2].contains("pr1:"));
}

#[test]
fn grouped_reads_split_into_batches_and_keep_each_pr_s_answer() {
    let forge = Grouped::answering(partial_answer);
    let github = Github::new(forge.clone());
    let prs: Vec<PullRequestRef> = [url("r", 7), url("r", 8), url("gone", 1)]
        .iter()
        .map(|pr| PullRequestRef::parse(pr).unwrap())
        .collect();

    let nodes = github.pull_requests("url", &prs, 2, NOW);

    assert_eq!(forge.queries().len(), 2);
    assert_eq!(nodes[0].as_ref().unwrap()["number"], 7);
    assert_eq!(
        nodes[1],
        Err(FetchError::Absent("GitHub has no PR o/r#8".into()))
    );
    let missing_repository = nodes[2].as_ref().unwrap_err().to_string();
    assert!(
        missing_repository.contains("o/gone"),
        "{missing_repository}"
    );
}

#[test]
fn a_pr_not_found_by_branch_leaves_the_others_read() {
    let forge = Grouped::answering(partial_answer);
    let github = Github::new(forge.clone());
    let job = |target| PrJob {
        target,
        checkout: None,
    };
    let jobs = vec![
        job(Target::Branch {
            worktree: "/w/app".into(),
            branch: "wtm/unit".into(),
        }),
        job(Target::Published(
            PullRequestRef::parse(&url("r", 7)).unwrap(),
        )),
    ];

    let read = Mutex::new(vec![None, None]);

    github.read_all(
        "url number",
        100,
        jobs,
        NOW,
        |node, _| Ok(node["number"].clone()),
        &|index, result| read.lock().unwrap()[index] = Some(result),
    );

    assert_eq!(forge.queries().len(), 1);
    let read = read.into_inner().unwrap();
    assert_eq!(
        read[0],
        Some(Err(FetchError::Absent(
            "gh: no repository for wtm/unit".into()
        )))
    );
    assert_eq!(read[1], Some(Ok(json!(7))));
}

#[test]
fn a_slow_pr_does_not_hold_back_the_others_answers() {
    let github = Arc::new(Github::new(Grouped::answering(partial_answer)));
    let job = |number| PrJob {
        target: Target::Published(PullRequestRef::parse(&url("r", number)).unwrap()),
        checkout: None,
    };
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = Mutex::new(released);
    let delivered: Arc<Mutex<Vec<usize>>> = Arc::default();
    let reading = {
        let (github, delivered) = (github.clone(), delivered.clone());
        thread::spawn(move || {
            let read = |node: &Value, _: PrJob| {
                if node["number"] == 9 {
                    released.lock().unwrap().recv().unwrap();
                }
                Ok(())
            };
            let deliver =
                |index: usize, _: Result<(), FetchError>| delivered.lock().unwrap().push(index);
            github.read_all("url number", 100, vec![job(9), job(7)], NOW, read, &deliver);
        })
    };

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while *delivered.lock().unwrap() != [1] {
        assert!(std::time::Instant::now() < deadline, "PR 7 waited for PR 9");
        thread::yield_now();
    }
    release.send(()).unwrap();
    reading.join().unwrap();
    assert_eq!(*delivered.lock().unwrap(), [1, 0]);
}

#[test]
fn checks_read_what_pr_integrated_reads_in_the_same_query() {
    let forge = Grouped::answering(|_, _| {
        let mut pr = open_pr(HEAD, vec![passed("tests")]);
        pr["state"] = json!("MERGED");
        pr["mergedAt"] = json!("2026-11-05T12:30:00Z");
        json!({ "data": { "repo0": { "pr7": pr } } })
    });
    let watchers = registry_with(forge.clone(), inline());

    let verdict = Waiting::published().checks(&watchers, json!({}), NOW);

    assert_eq!(
        verdict.clone(),
        WatchVerdict::Succeeded(Some(json!({
            "verdict": "integrated", "pr": PR_URL, "head": HEAD, "state": "merged",
        })))
    );
    assert_eq!(forge.queries().len(), 1);
    assert!(
        forge.queries()[0].contains("mergedAt") && forge.queries()[0].contains("reviewThreads")
    );
}
