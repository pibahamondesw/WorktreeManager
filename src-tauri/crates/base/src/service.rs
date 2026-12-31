//! Why a call to an external service failed, told the same way for all of them, and what the ones
//! reached over HTTP share: sending a request, reading its JSON answer and waiting as long as a
//! rate limit asks.

use std::collections::HashMap;
use std::fmt;
use std::hash::Hash;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use reqwest::blocking::RequestBuilder;
use reqwest::header::{HeaderMap, RETRY_AFTER};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Service {
    Github,
    Linear,
    Circleci,
    Slack,
}

impl Service {
    /// Every service. The match makes a new one join the chain before it compiles.
    pub fn all() -> impl Iterator<Item = Self> {
        std::iter::successors(Some(Self::Github), |service| match service {
            Self::Github => Some(Self::Linear),
            Self::Linear => Some(Self::Circleci),
            Self::Circleci => Some(Self::Slack),
            Self::Slack => None,
        })
    }
}

impl fmt::Display for Service {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str(match self {
            Self::Github => "GitHub",
            Self::Linear => "Linear",
            Self::Circleci => "CircleCI",
            Self::Slack => "Slack",
        })
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ServiceFailure {
    /// The program the service is reached with is missing.
    NotInstalled,
    /// The credential is missing or the service rejects it.
    Unauthenticated,
    NoAccess,
    RateLimited,
    /// The network, a timeout or the service's own servers: the same call may work later.
    Transient,
    Other,
}

impl ServiceFailure {
    pub fn of_status(status: StatusCode) -> Self {
        match status {
            StatusCode::UNAUTHORIZED => Self::Unauthenticated,
            StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => Self::NoAccess,
            StatusCode::TOO_MANY_REQUESTS => Self::RateLimited,
            StatusCode::REQUEST_TIMEOUT => Self::Transient,
            _ if status.is_server_error() => Self::Transient,
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceError {
    /// `None` when the failure is not a service's, such as a credential store that cannot be read.
    pub service: Option<Service>,
    pub failure: ServiceFailure,
    /// How long the service asks to wait before calling it again.
    pub retry_after: Option<Duration>,
    message: String,
}

impl ServiceError {
    pub fn new(service: Service, failure: ServiceFailure, message: String) -> Self {
        Self {
            service: Some(service),
            failure,
            retry_after: None,
            message,
        }
    }

    pub fn unreachable(service: Service, message: String) -> Self {
        Self::new(service, ServiceFailure::Transient, message)
    }

    /// `limited` names what `service` refuses for now, such as an API method.
    pub fn rate_limited(service: Service, limited: &str, retry_after: Option<Duration>) -> Self {
        let wait = retry_after
            .map(|wait| format!(" for {} s", wait.as_secs_f64().ceil()))
            .unwrap_or_default();
        let message = format!("{service} is rate limiting {limited}{wait}");
        Self {
            retry_after,
            ..Self::new(service, ServiceFailure::RateLimited, message)
        }
    }

    /// Whether it may pass by itself, so the same call is worth making again later.
    pub fn is_temporary(&self) -> bool {
        matches!(
            self.failure,
            ServiceFailure::Transient | ServiceFailure::RateLimited
        )
    }

    /// Names the command that failed ahead of the cause.
    pub fn during(self, command: &str) -> Self {
        Self {
            message: format!("{command}: {}", self.message),
            ..self
        }
    }

    /// `secret` must not be empty.
    pub fn redacting(self, secret: &str) -> Self {
        Self {
            message: self.message.replace(secret, "<redacted>"),
            ..self
        }
    }
}

impl fmt::Display for ServiceError {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

/// A failure that no service told, such as an answer the app cannot read.
impl From<String> for ServiceError {
    fn from(message: String) -> Self {
        Self {
            service: None,
            failure: ServiceFailure::Other,
            retry_after: None,
            message,
        }
    }
}

impl From<&str> for ServiceError {
    fn from(message: &str) -> Self {
        message.to_string().into()
    }
}

impl From<ServiceError> for String {
    fn from(error: ServiceError) -> Self {
        error.message
    }
}

/// What a service answered over HTTP.
#[derive(Debug)]
pub struct JsonAnswer {
    pub status: StatusCode,
    pub retry_after: Option<Duration>,
    /// Null when the body is not JSON.
    pub body: Value,
}

pub fn send_for_json(
    service: Service,
    request: RequestBuilder,
) -> Result<JsonAnswer, ServiceError> {
    let unreachable = |error: reqwest::Error| {
        ServiceError::unreachable(service, format!("{service} could not be reached: {error}"))
    };
    let response = request.send().map_err(unreachable)?;
    let status = response.status();
    let retry_after = retry_after(response.headers());
    let body = response.text().map_err(unreachable)?;
    Ok(JsonAnswer {
        status,
        retry_after,
        body: serde_json::from_str(&body).unwrap_or(Value::Null),
    })
}

fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let seconds: u32 = headers
        .get(RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()?;
    Some(Duration::from_secs(seconds.into()))
}

/// Until when a service wants no more calls, for each `K` it limits. In clock time, since
/// `Instant` stops while the machine sleeps and the service's wait does not.
#[derive(Debug)]
pub struct RateLimits<K>(Mutex<HashMap<K, SystemTime>>);

impl<K> Default for RateLimits<K> {
    fn default() -> Self {
        Self(Mutex::default())
    }
}

impl<K: Eq + Hash> RateLimits<K> {
    /// How long is left of the wait the service asked for.
    pub fn remaining(&self, key: &K) -> Option<Duration> {
        self.remaining_at(key, SystemTime::now())
    }

    fn remaining_at(&self, key: &K, now: SystemTime) -> Option<Duration> {
        let limits = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let until = limits.get(key)?;
        until
            .duration_since(now)
            .ok()
            .filter(|wait| !wait.is_zero())
    }

    pub fn remember(&self, key: K, error: &ServiceError) {
        if let Some(wait) = error.retry_after {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(key, SystemTime::now() + wait);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_status_tells_the_failure() {
        for (status, failure) in [
            (401, ServiceFailure::Unauthenticated),
            (403, ServiceFailure::NoAccess),
            (404, ServiceFailure::NoAccess),
            (408, ServiceFailure::Transient),
            (429, ServiceFailure::RateLimited),
            (400, ServiceFailure::Other),
            (502, ServiceFailure::Transient),
        ] {
            let status = StatusCode::from_u16(status).unwrap();
            assert_eq!(ServiceFailure::of_status(status), failure, "{status}");
        }
    }

    #[test]
    fn a_rate_limit_says_how_long_to_wait_when_the_service_does() {
        let wait = Duration::from_millis(1500);
        let waiting = ServiceError::rate_limited(Service::Circleci, "requests", Some(wait));
        assert_eq!(
            waiting.to_string(),
            "CircleCI is rate limiting requests for 2 s"
        );
        assert_eq!(waiting.retry_after, Some(wait));
        let unknown = ServiceError::rate_limited(Service::Linear, "requests", None);
        assert_eq!(unknown.to_string(), "Linear is rate limiting requests");
    }

    #[test]
    fn every_service_is_told_once_by_the_name_it_is_stored_with() {
        let all: Vec<Service> = Service::all().collect();
        let names = serde_json::to_value(&all).unwrap();
        assert_eq!(
            names,
            serde_json::json!(["github", "linear", "circleci", "slack"])
        );
        assert_eq!(serde_json::from_value::<Vec<Service>>(names).unwrap(), all);
    }

    #[test]
    fn a_message_names_its_service() {
        for (service, name) in [
            (Service::Github, "GitHub"),
            (Service::Linear, "Linear"),
            (Service::Circleci, "CircleCI"),
            (Service::Slack, "Slack"),
        ] {
            let error = ServiceError::rate_limited(service, "requests", None);
            assert_eq!(
                error.to_string(),
                format!("{name} is rate limiting requests")
            );
        }
    }

    #[test]
    fn a_limit_is_kept_for_its_key_until_it_ends() {
        let limits = RateLimits::default();
        let wait = |seconds| {
            let wait = Duration::from_secs(seconds);
            ServiceError::rate_limited(Service::Linear, "requests", Some(wait))
        };
        limits.remember("ended", &wait(0));
        limits.remember("limited", &wait(3000));
        limits.remember("failed", &ServiceError::from("no details"));

        assert_eq!(limits.remaining(&"ended"), None);
        assert!(limits.remaining(&"limited").unwrap() > Duration::from_secs(2900));
        assert_eq!(limits.remaining(&"failed"), None);

        let after_sleeping = SystemTime::now() + Duration::from_secs(3001);
        assert_eq!(limits.remaining_at(&"limited", after_sleeping), None);
    }

    #[test]
    fn a_message_without_a_service_names_none() {
        let error = ServiceError::from("Keychain is locked");
        assert_eq!(error.service, None);
        assert_eq!(error.failure, ServiceFailure::Other);
    }
}
