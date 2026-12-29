use serde::Serialize;

/// What a check says about the commit it ran on, the most pressing first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckState {
    Failing,
    Running,
    Passing,
    Skipped,
}

impl CheckState {
    /// Of a GraphQL `CheckRun`, which has a conclusion only once completed.
    pub fn of_check_run(status: &str, conclusion: Option<&str>) -> Self {
        if status == "COMPLETED" {
            Self::of(conclusion.unwrap_or(status))
        } else {
            Self::Running
        }
    }

    /// Of a GraphQL `CheckConclusionState`, `CheckRunState` or `StatusState`. A `STALE` check, which
    /// GitHub gave up waiting for, vouches for nothing and will not finish, so it is failing.
    pub fn of(state: &str) -> Self {
        match state {
            "SUCCESS" => Self::Passing,
            "NEUTRAL" | "SKIPPED" => Self::Skipped,
            "EXPECTED" | "IN_PROGRESS" | "PENDING" | "QUEUED" | "REQUESTED" | "WAITING" => {
                Self::Running
            }
            _ => Self::Failing,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_completed_check_run_has_an_outcome() {
        for (status, conclusion, state) in [
            ("IN_PROGRESS", None, CheckState::Running),
            ("QUEUED", Some("SUCCESS"), CheckState::Running),
            ("COMPLETED", Some("SUCCESS"), CheckState::Passing),
            ("COMPLETED", Some("NEUTRAL"), CheckState::Skipped),
            ("COMPLETED", Some("STALE"), CheckState::Failing),
            ("COMPLETED", None, CheckState::Failing),
        ] {
            let read = CheckState::of_check_run(status, conclusion);
            assert_eq!(read, state, "{status} {conclusion:?}");
        }
    }

    #[test]
    fn status_contexts_run_until_they_succeed_or_fail() {
        assert_eq!(CheckState::of("EXPECTED"), CheckState::Running);
        assert_eq!(CheckState::of("PENDING"), CheckState::Running);
        assert_eq!(CheckState::of("SUCCESS"), CheckState::Passing);
        assert_eq!(CheckState::of("ERROR"), CheckState::Failing);
    }
}
