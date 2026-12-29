//! Removes credentials from text the app did not write before it is shown or logged.

use std::sync::OnceLock;

use regex::Regex;

const REPLACEMENTS: [(&str, &str); 7] = [
    (
        r"\b(?:gh[oprsu]_|github_pat_|xox[a-z]-|xapp-|lin_api_|lin_oauth_|CCIPAT_|sk-ant-|eyJ[\w-]+\.)[\w.-]+",
        "<redacted>",
    ),
    (
        r#"(?i)(\bauthorization["']?\s*[:=]\s*["']?(?:(?:basic|bearer|token)\s+)?)[^\s"']+"#,
        "${1}<redacted>",
    ),
    (r"(?i)(\bbearer\s+)[\w.~+/=-]{16,}", "${1}<redacted>"),
    (
        r#"(?i)((?:\b|_)(?:token|password|secret)["']?[\s:=]+["']?)[0-9a-f]{40}\b"#,
        "${1}<redacted>",
    ),
    (
        r#"(?i)((?:token|secret|password|api_?key)=["']?)[^&\s"']+"#,
        "${1}<redacted>",
    ),
    (r"(?i)(\bhttps?://)[^/\s?#]+@", "${1}<redacted>@"),
    (
        r"(?i)(\b[a-z][a-z0-9+.-]*://)[^/\s?#:<]*:[^/\s?#]+@",
        "${1}<redacted>@",
    ),
];

fn replacements() -> &'static [(Regex, &'static str)] {
    static COMPILED: OnceLock<Vec<(Regex, &str)>> = OnceLock::new();
    COMPILED.get_or_init(|| {
        REPLACEMENTS
            .iter()
            .map(|(pattern, replacement)| (Regex::new(pattern).unwrap(), *replacement))
            .collect()
    })
}

pub fn redact(text: &str) -> String {
    replacements()
        .iter()
        .fold(text.to_string(), |text, (pattern, replacement)| {
            pattern.replace_all(&text, *replacement).into_owned()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_are_replaced_wherever_they_appear() {
        let sha_like = "0123456789abcdef0123456789abcdef01234567";
        for (text, expected) in [
            ("token ghp_abc123 is bad", "token <redacted> is bad"),
            ("GH_TOKEN=ghs_1_eyJh.eyJi.sig-x", "GH_TOKEN=<redacted>"),
            ("github_pat_11AB_cd", "<redacted>"),
            ("xoxp-1-2 xapp-1-A", "<redacted> <redacted>"),
            ("lin_api_abc", "<redacted>"),
            ("jwt eyJhbGci.eyJzdWIi.c2ln", "jwt <redacted>"),
            (
                "Authorization: Basic dXNlcjpwYXNz",
                "Authorization: Basic <redacted>",
            ),
            (
                r#"{"authorization":"opaque"}"#,
                r#"{"authorization":"<redacted>"}"#,
            ),
            ("Bearer abcdefghijklmnop", "Bearer <redacted>"),
            (&format!("token {sha_like}"), "token <redacted>"),
            (
                &format!(r#"{{"api_token":"{sha_like}"}}"#),
                r#"{"api_token":"<redacted>"}"#,
            ),
            ("GITHUB_TOKEN=opaque", "GITHUB_TOKEN=<redacted>"),
            ("API_KEY='opaque'", "API_KEY='<redacted>'"),
            ("?access_token=abc&x=1", "?access_token=<redacted>&x=1"),
            (
                "clone https://user:pw@github.com/o/r",
                "clone https://<redacted>@github.com/o/r",
            ),
            (
                "clone https://user:p@ss@github.com/o/r",
                "clone https://<redacted>@github.com/o/r",
            ),
            (
                "clone ssh://user:pw@git.example.com/o/r",
                "clone ssh://<redacted>@git.example.com/o/r",
            ),
        ] {
            assert_eq!(redact(text), expected);
        }
    }

    #[test]
    fn ordinary_text_is_kept() {
        for text in [
            "The token in keyring is invalid.",
            "commit 0123456789abcdef0123456789abcdef01234567",
            "Post \"https://api.github.com/graphql\": connection refused",
            "git@github.com:org/repo.git",
            "ssh://git@github.com:22/org/repo.git",
            "https://registry.example.com:8080/@scope/package",
            "the bearer of news",
        ] {
            assert_eq!(redact(text), text);
        }
    }
}
