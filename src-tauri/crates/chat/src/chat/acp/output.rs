//! A soft hold on the final reply of an ACP agent whose prompt cannot carry a JSON schema: the
//! schema goes in each prompt, the JSON is read from the last reply and checked against it, and a
//! reply that does not match is sent back a bounded number of times.

use serde_json::Value;

const CORRECTIONS: u8 = 2;
/// Leads the instructions, so a replayed conversation leaves them out of the user's message.
pub(super) const SCHEMA_TAG: &str = "<result-schema>";

pub(super) struct HeldOutput {
    validator: jsonschema::Validator,
    instructions: String,
}

impl HeldOutput {
    pub fn new(schema: &Value) -> Result<Self, String> {
        let validator = jsonschema::validator_for(schema)
            .map_err(|error| format!("Invalid result schema: {error}"))?;
        let instructions = format!(
            "{SCHEMA_TAG}End your turn with a final reply that is only a JSON object matching this JSON \
             schema, with no other text or code fence:\n{schema}"
        );
        Ok(Self {
            validator,
            instructions,
        })
    }

    pub fn instructions(&self) -> &str {
        &self.instructions
    }

    /// The JSON the reply holds, or why it does not match the schema.
    pub fn check(&self, reply: Option<&str>) -> Result<Value, String> {
        let reply = reply
            .map(str::trim)
            .filter(|reply| !reply.is_empty())
            .ok_or("the reply is empty")?;
        let value = json_in(reply).ok_or("the reply holds no JSON object")?;
        let mismatch = self
            .validator
            .iter_errors(&value)
            .next()
            .map(|error| format!("{} at '{}'", error, error.instance_path));
        match mismatch {
            Some(mismatch) => Err(mismatch),
            None => Ok(value),
        }
    }

    /// The message that asks again after `corrections` attempts, while any are left.
    pub fn correction(&self, corrections: u8, reason: &str) -> Option<String> {
        (corrections < CORRECTIONS).then(|| {
            format!(
                "Your last reply does not match the required JSON schema: {reason}. Reply again \
                 with only the JSON object."
            )
        })
    }
}

/// The whole reply, else its last fenced block, else the span from its first `{` to its last `}`.
fn json_in(reply: &str) -> Option<Value> {
    let parse = |text: &str| serde_json::from_str::<Value>(text.trim()).ok();
    parse(reply)
        .or_else(|| last_fenced(reply).and_then(parse))
        .or_else(|| {
            let start = reply.find('{')?;
            let end = reply.rfind('}')?;
            (start < end).then(|| parse(&reply[start..=end])).flatten()
        })
}

fn last_fenced(reply: &str) -> Option<&str> {
    let (before, _) = reply.rsplit_once("```")?;
    let (_, block) = before.rsplit_once("```")?;
    let body = block.split_once('\n').map_or(block, |(_, body)| body);
    Some(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn held() -> HeldOutput {
        HeldOutput::new(&json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["verdict"],
            "properties": { "verdict": { "type": "string", "enum": ["pass", "reject"] } }
        }))
        .unwrap()
    }

    #[test]
    fn a_reply_that_is_only_json_is_the_result() {
        assert_eq!(
            held().check(Some(" {\"verdict\":\"pass\"}\n")),
            Ok(json!({ "verdict": "pass" }))
        );
    }

    #[test]
    fn json_is_read_from_the_last_fenced_block() {
        let reply = "Draft:\n```json\n{\"verdict\":\"reject\"}\n```\nFinal:\n```json\n{\"verdict\":\"pass\"}\n```";
        assert_eq!(held().check(Some(reply)), Ok(json!({ "verdict": "pass" })));
    }

    #[test]
    fn json_is_read_from_prose_around_it() {
        let reply = "Here is the result: {\"verdict\":\"pass\"} as requested.";
        assert_eq!(held().check(Some(reply)), Ok(json!({ "verdict": "pass" })));
    }

    #[test]
    fn a_reply_without_json_is_refused() {
        assert_eq!(
            held().check(Some("All good.")),
            Err("the reply holds no JSON object".into())
        );
        assert_eq!(held().check(None), Err("the reply is empty".into()));
    }

    #[test]
    fn json_that_breaks_the_schema_is_refused_with_where() {
        let error = held().check(Some("{\"verdict\":\"maybe\"}")).unwrap_err();
        assert!(error.contains("/verdict"), "{error}");
    }

    #[test]
    fn corrections_stop_after_the_limit() {
        let held = held();
        assert!(held.correction(0, "x").unwrap().contains(": x."));
        assert!(held.correction(CORRECTIONS - 1, "x").is_some());
        assert_eq!(held.correction(CORRECTIONS, "x"), None);
    }

    #[test]
    fn an_invalid_schema_is_refused() {
        let error = HeldOutput::new(&json!({ "type": 3 })).err().unwrap();
        assert!(error.starts_with("Invalid result schema"), "{error}");
    }

    #[test]
    fn the_instructions_carry_the_schema() {
        assert!(held()
            .instructions()
            .contains("\"enum\":[\"pass\",\"reject\"]"));
    }
}
