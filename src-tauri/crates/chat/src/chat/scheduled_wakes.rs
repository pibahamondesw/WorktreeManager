//! The wake-ups Claude sets for itself: cron jobs and `/loop` iterations. They only fire while its
//! process runs, without counting as background tasks. Resuming a conversation restores its jobs.

use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use super::claude::unix_seconds;

const LOOP_WAKE: &str = "loop";
const JOB_RESULT: &str = r#""toolUseResult":{"id":"#;
/// How long past its time a wake-up may take to fire.
const FIRING_SLACK: Duration = Duration::from_secs(5 * 60);

/// Pending wake-ups, by the id of their job, and when each is over.
#[derive(Default)]
pub(crate) struct ScheduledWakes(HashMap<String, SystemTime>);

impl ScheduledWakes {
    /// The jobs a conversation left scheduled, which its transcript keeps.
    pub fn restored(transcript: &str) -> Self {
        let mut wakes = Self::default();
        let jobs = transcript
            .lines()
            .filter(|line| line.contains(JOB_RESULT))
            .filter_map(|line| serde_json::from_str::<Value>(line).ok());
        for entry in jobs {
            let written = entry["timestamp"].as_str().and_then(unix_seconds);
            let Some(at) = written.and_then(|at| u64::try_from(at).ok()) else {
                continue;
            };
            wakes.track(
                &entry["toolUseResult"],
                UNIX_EPOCH + Duration::from_secs(at),
            );
        }
        wakes
    }

    /// Reads the structured result of a tool call, whichever tool it was.
    pub fn track(&mut self, result: &Value, now: SystemTime) {
        if let Some(at) = result["scheduledFor"].as_u64() {
            if result["stopped"] == true {
                self.0.remove(LOOP_WAKE);
            } else {
                self.0.insert(LOOP_WAKE.into(), fired_by(at));
            }
            return;
        }
        let Some(job) = result["id"].as_str() else {
            return;
        };
        let expires = result["maxAgeMs"]
            .as_u64()
            .map(|age| now + Duration::from_millis(age));
        match expires.or(result["nextFireAt"].as_u64().map(fired_by)) {
            Some(over) => self.0.insert(job.into(), over),
            None => self.0.remove(job),
        };
    }

    pub fn any(&self, now: SystemTime) -> bool {
        self.0.values().any(|over| *over > now)
    }
}

fn fired_by(unix_millis: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(unix_millis) + FIRING_SLACK
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const HOUR_MS: u64 = 60 * 60 * 1000;

    fn at(millis: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_millis(millis)
    }

    fn wakes(results: &[Value]) -> ScheduledWakes {
        let mut wakes = ScheduledWakes::default();
        for result in results {
            wakes.track(result, at(0));
        }
        wakes
    }

    #[test]
    fn a_recurring_job_lasts_until_it_expires_or_is_deleted() {
        let created = json!({
            "id": "803f0d77", "recurring": true, "nextFireAt": HOUR_MS, "maxAgeMs": 48 * HOUR_MS,
        });
        let recurring = wakes(std::slice::from_ref(&created));
        assert!(recurring.any(at(24 * HOUR_MS)));
        assert!(!recurring.any(at(48 * HOUR_MS)));
        assert!(!wakes(&[created, json!({ "id": "803f0d77" })]).any(at(0)));
    }

    #[test]
    fn a_one_shot_job_lasts_until_it_fires() {
        let one_shot =
            wakes(&[json!({ "id": "ce6098e2", "recurring": false, "nextFireAt": HOUR_MS })]);
        assert!(one_shot.any(at(HOUR_MS)));
        assert!(!one_shot.any(at(2 * HOUR_MS)));
    }

    #[test]
    fn a_loop_waits_for_its_next_iteration_until_it_stops() {
        let next = json!({ "scheduledFor": HOUR_MS, "clampedDelaySeconds": 1800 });
        let waiting = wakes(std::slice::from_ref(&next));
        assert!(waiting.any(at(HOUR_MS)));
        assert!(!waiting.any(at(2 * HOUR_MS)));
        let stopped = json!({ "scheduledFor": 0, "stopped": true });
        assert!(!wakes(&[next, stopped]).any(at(0)));
    }

    #[test]
    fn a_resumed_conversation_keeps_the_jobs_it_did_not_delete() {
        let entry = |timestamp: &str, result: &str| {
            format!(r#"{{"timestamp":"{timestamp}","toolUseResult":{result}}}"#)
        };
        let job = format!(r#"{{"id":"803f0d77","maxAgeMs":{}}}"#, 48 * HOUR_MS);
        let created = entry("1970-01-01T01:00:00.000Z", &job);
        let unrelated = entry("1970-01-01T01:00:00.000Z", r#"{"stdout":"done"}"#);
        let kept = ScheduledWakes::restored(&format!("{unrelated}\n{created}\n"));
        assert!(kept.any(at(48 * HOUR_MS)));
        assert!(!kept.any(at(49 * HOUR_MS)));

        let deleted = entry("1970-01-01T02:00:00.000Z", r#"{"id":"803f0d77"}"#);
        let undated = entry("", &job);
        assert!(!ScheduledWakes::restored(&format!("{created}\n{deleted}\n{undated}")).any(at(0)));
    }

    #[test]
    fn other_tool_results_schedule_nothing() {
        let other = wakes(&[json!("ok"), json!({ "stdout": "done" }), Value::Null]);
        assert!(!other.any(at(0)));
    }
}
