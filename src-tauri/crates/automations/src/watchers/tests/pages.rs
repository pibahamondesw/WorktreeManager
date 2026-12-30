use super::*;

/// GitHub answering each query with the next of `answers`, then repeating the last one.
struct Paged {
    answers: Mutex<Vec<Value>>,
    queries: Mutex<Vec<String>>,
}

impl Paged {
    fn answering(answers: Vec<Value>) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers),
            queries: Mutex::default(),
        })
    }

    fn queries(&self) -> Vec<String> {
        self.queries.lock().unwrap().clone()
    }
}

impl WatchForge for Paged {
    fn graphql(&self, query: &str, _: Value) -> Result<Value, ServiceError> {
        self.queries.lock().unwrap().push(query.to_string());
        let mut answers = self.answers.lock().unwrap();
        let answer = match answers.len() {
            1 => answers[0].clone(),
            _ => answers.remove(0),
        };
        Ok(json!({ "data": { "repo0": { "pr7": answer } } }))
    }

    fn branch_pull_request(&self, _: &Path, _: &str) -> Result<Option<String>, ServiceError> {
        unreachable!("the PR was published")
    }

    fn comment(&self, _: &str, _: &str) -> Result<(), ServiceError> {
        unreachable!("no review is requested")
    }

    fn integrated(&self, _: &Path, _: u64, _: &str, _: &str) -> Result<bool, String> {
        unreachable!("the PR is open")
    }
}

const TOTAL: u64 = 130;

fn page_before(cursor: &str, nodes: Vec<Value>) -> Value {
    json!({ "nodes": nodes, "totalCount": TOTAL,
        "pageInfo": { "hasNextPage": true, "endCursor": cursor } })
}

fn last_page(nodes: Vec<Value>) -> Value {
    json!({ "nodes": nodes, "totalCount": TOTAL,
        "pageInfo": { "hasNextPage": false, "endCursor": null } })
}

fn last_checks(nodes: Vec<Value>, runs: Value) -> Value {
    let mut page = last_page(nodes);
    page["checkRunCountsByState"] = runs;
    page
}

fn pr_with_checks(contexts: Value) -> Value {
    let mut pr = open_pr(HEAD, Vec::new());
    pr["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["contexts"] = contexts;
    pr
}

fn pr_with_threads(threads: Value) -> Value {
    let mut pr = open_pr(HEAD, vec![passed("tests")]);
    pr["reviewThreads"] = threads;
    pr
}

fn verdict(forge: &Arc<Paged>) -> WatchVerdict {
    let watchers = registry_with(forge.clone(), inline());
    Waiting::published().checks(&watchers, json!({}), NOW)
}

#[test]
fn a_failed_check_beyond_the_first_pages_fails_the_ci() {
    let failed = check_run("late", "COMPLETED", Some("FAILURE"));
    let forge = Paged::answering(vec![
        pr_with_checks(page_before("c1", vec![passed("a")])),
        pr_with_checks(page_before("c2", vec![passed("b")])),
        pr_with_checks(last_checks(
            vec![failed],
            json!([{ "state": "SUCCESS", "count": 2 }, { "state": "FAILURE", "count": 1 }]),
        )),
    ]);

    let evidence = json!({ "verdict": "ci_failed", "pr": PR_URL, "head": HEAD, "failed_checks": [
        { "name": "late", "conclusion": "FAILURE", "url": "https://ci/late" },
    ] });
    assert_eq!(
        verdict(&forge),
        WatchVerdict::Failed("ci_failed".into(), Some(evidence))
    );
    let queries = forge.queries();
    assert_eq!(queries.len(), 3);
    assert!(queries[1].contains(r#"contexts(first: 100, after: "c1")"#));
    assert!(queries[2].contains(r#"contexts(first: 100, after: "c2")"#));
    assert!(!queries[1].contains("reviewThreads"));
}

#[test]
fn an_unresolved_thread_beyond_the_first_page_is_a_finding() {
    let forge = Paged::answering(vec![
        pr_with_threads(page_before("t1", vec![thread(true)])),
        pr_with_threads(last_page(vec![thread(false)])),
    ]);

    let WatchVerdict::Failed(cause, Some(evidence)) = verdict(&forge) else {
        panic!("the thread was not read")
    };
    assert_eq!(cause, "review_findings");
    assert_eq!(evidence["unresolved_threads"].as_array().unwrap().len(), 1);
    assert!(forge.queries()[1].contains(r#"reviewThreads(first: 100, after: "t1")"#));
}

#[test]
fn checks_are_green_once_every_page_passed() {
    let mut last = last_checks(
        vec![passed("b"), status("deploy", "SUCCESS")],
        json!([{ "state": "SUCCESS", "count": 2 }, { "state": "FAILURE", "count": 0 }]),
    );
    last["statusContextCountsByState"] = json!([{ "state": "SUCCESS", "count": 1 }]);
    let forge = Paged::answering(vec![
        pr_with_checks(page_before("c1", vec![passed("a")])),
        pr_with_checks(last),
    ]);
    assert_eq!(verdict(&forge), green());
}

#[test]
fn a_check_that_finishes_between_pages_does_not_hide_a_failed_one() {
    let running = check_run("moved", "IN_PROGRESS", None);
    let forge = Paged::answering(vec![
        pr_with_checks(page_before("c1", vec![passed("a"), running])),
        pr_with_checks(last_checks(
            vec![passed("moved")],
            json!([{ "state": "SUCCESS", "count": 2 }, { "state": "FAILURE", "count": 1 }]),
        )),
    ]);
    assert_eq!(verdict(&forge), WatchVerdict::Pending);
    assert_eq!(forge.queries().len(), 2);
}

#[test]
fn a_head_that_moves_between_pages_decides_nothing() {
    let mut moved = pr_with_checks(last_checks(
        vec![passed("b")],
        json!([{ "state": "SUCCESS", "count": 2 }]),
    ));
    moved["headRefOid"] = json!(NEW_HEAD);
    let forge = Paged::answering(vec![
        pr_with_checks(page_before("c1", vec![passed("a")])),
        moved,
    ]);
    assert_eq!(verdict(&forge), WatchVerdict::Pending);
    assert_eq!(forge.queries().len(), 2);
}

#[test]
fn a_page_github_does_not_answer_decides_nothing() {
    let forge = Paged::answering(vec![
        pr_with_checks(page_before("c1", vec![passed("a")])),
        Value::Null,
    ]);
    assert_eq!(verdict(&forge), WatchVerdict::Pending);
}

#[test]
fn a_page_without_its_list_decides_nothing() {
    let forge = Paged::answering(vec![
        pr_with_checks(page_before("c1", vec![passed("a")])),
        json!({ "headRefOid": HEAD }),
    ]);
    assert_eq!(verdict(&forge), WatchVerdict::Pending);
}

#[test]
fn a_list_that_changes_size_between_pages_decides_nothing() {
    let mut shrunk = last_checks(
        vec![passed("b")],
        json!([{ "state": "SUCCESS", "count": 2 }]),
    );
    shrunk["totalCount"] = json!(TOTAL - 1);
    let forge = Paged::answering(vec![
        pr_with_checks(page_before("c1", vec![passed("a")])),
        pr_with_checks(shrunk),
    ]);
    assert_eq!(verdict(&forge), WatchVerdict::Pending);
    assert_eq!(forge.queries().len(), 2);
}
