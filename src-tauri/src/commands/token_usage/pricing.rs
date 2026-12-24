//! API list prices, in US dollars per million tokens, used to estimate what usage would cost.
//! Sources: platform.claude.com/docs/en/about-claude/pricing,
//! developers.openai.com/api/docs/pricing and docs.x.ai/docs/pricing.

use super::UsageRecord;

pub(crate) const PRICES_AS_OF: &str = "2026-12-24";

const MILLION: f64 = 1_000_000.0;
const CLAUDE_FAST_MULTIPLIER: f64 = 2.0;

/// Requests whose whole prompt exceeds `above` tokens pay these multiples of the base price.
#[derive(Clone, Copy)]
struct LongPrompt {
    above: u64,
    input: f64,
    output: f64,
}

#[derive(Clone, Copy)]
struct Price {
    input: f64,
    cache_read: f64,
    cache_write: f64,
    cache_write_long: f64,
    output: f64,
    long_prompt: Option<LongPrompt>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Cost {
    pub total: f64,
    /// What the same tokens would have cost without a cache, minus `total`.
    pub cache_savings: f64,
}

const fn claude(input: f64, cache_read: f64, output: f64) -> Price {
    Price {
        input,
        cache_read,
        cache_write: input * 1.25,
        cache_write_long: input * 2.0,
        output,
        long_prompt: None,
    }
}

const fn gpt(input: f64, cache_read: f64, output: f64) -> Price {
    Price {
        long_prompt: Some(LongPrompt {
            above: 272_000,
            input: 2.0,
            output: 1.5,
        }),
        ..claude(input, cache_read, output)
    }
}

const fn short_gpt(input: f64, cache_read: f64, output: f64) -> Price {
    Price {
        long_prompt: None,
        ..gpt(input, cache_read, output)
    }
}

const fn grok(input: f64, cache_read: f64, output: f64) -> Price {
    Price {
        cache_write: input,
        cache_write_long: input,
        long_prompt: Some(LongPrompt {
            above: 199_999,
            input: 2.0,
            output: 2.0,
        }),
        ..claude(input, cache_read, output)
    }
}

fn price(model: &str) -> Option<Price> {
    Some(match base_model(model) {
        "claude-fable-5-2" | "claude-mythos-5-2" => claude(8.0, 0.2, 40.0),
        "claude-fable-5-1" | "claude-mythos-5-1" => claude(10.0, 0.25, 50.0),
        "claude-fable-5" | "claude-mythos-5" => claude(10.0, 1.0, 50.0),
        "claude-opus-5-6" | "claude-opus-5-5" => claude(4.0, 0.2, 20.0),
        "claude-opus-5" | "claude-opus-4-8" | "claude-opus-4-7" | "claude-opus-4-6"
        | "claude-opus-4-5" => claude(5.0, 0.5, 25.0),
        "claude-opus-4-1" | "claude-opus-4" => claude(15.0, 1.5, 75.0),
        "claude-sonnet-5-6" | "claude-sonnet-5-5" => claude(2.0, 0.1, 10.0),
        "claude-sonnet-5" => claude(2.0, 0.2, 10.0),
        "claude-sonnet-4-6" | "claude-sonnet-4-5" | "claude-sonnet-4" => claude(3.0, 0.3, 15.0),
        "claude-haiku-5-5" => Price {
            long_prompt: Some(LongPrompt {
                above: 100_000,
                input: 5.0,
                output: 5.0,
            }),
            ..claude(0.1, 0.01, 0.5)
        },
        "claude-haiku-4-5" => claude(1.0, 0.1, 5.0),
        "gpt-6.3-astra" | "gpt-6.2-astra" => gpt(8.0, 0.4, 40.0),
        "gpt-6-astra" => gpt(10.0, 1.0, 50.0),
        "gpt-6.2-sol" | "gpt-6.1-sol" => gpt(2.0, 0.1, 10.0),
        "gpt-6-sol" => gpt(2.0, 0.2, 10.0),
        "gpt-6.1-terra" => gpt(1.0, 0.05, 5.0),
        "gpt-6-luna" => gpt(0.1, 0.01, 0.5),
        "gpt-5.6-sol" => gpt(5.0, 0.5, 30.0),
        "gpt-5.6-terra" => gpt(2.0, 0.2, 12.0),
        "gpt-5.6-luna" => gpt(0.2, 0.02, 1.2),
        "gpt-5.5" => gpt(5.0, 0.5, 30.0),
        "gpt-5.4" => gpt(2.5, 0.25, 15.0),
        "gpt-5.4-mini" => short_gpt(0.75, 0.075, 4.5),
        "gpt-5.4-nano" => short_gpt(0.2, 0.02, 1.25),
        "gpt-5.3-codex" | "gpt-5.2" => short_gpt(1.75, 0.175, 14.0),
        "gpt-5.1" => short_gpt(1.25, 0.125, 10.0),
        "grok-4.7" | "grok-4.6" => grok(2.0, 0.5, 6.0),
        "grok-4.5" => grok(2.0, 0.3, 6.0),
        "grok-4.3" => grok(1.25, 0.2, 2.5),
        _ => return None,
    })
}

/// The model without its context-window tag or snapshot date.
fn base_model(model: &str) -> &str {
    let model = model.split('[').next().unwrap_or(model);
    match model.rsplit_once('-') {
        Some((base, date)) if date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()) => base,
        _ => model,
    }
}

/// None when the agent did not log a cost and the model has no known list price.
pub(crate) fn cost(record: &UsageRecord) -> Option<Cost> {
    let listed = list_cost(record);
    match record.reported_cost {
        Some(total) => Some(Cost {
            total,
            cache_savings: listed.map_or(0.0, |cost| cost.cache_savings),
        }),
        None => listed,
    }
}

fn list_cost(record: &UsageRecord) -> Option<Cost> {
    let price = price(&record.model)?;
    let prompt = record.prompt_tokens();
    let (mut input_rate, mut output_rate) = match price.long_prompt {
        Some(long) if prompt / record.requests.max(1) > long.above => (long.input, long.output),
        _ => (1.0, 1.0),
    };
    if record.fast {
        input_rate *= CLAUDE_FAST_MULTIPLIER;
        output_rate *= CLAUDE_FAST_MULTIPLIER;
    }
    let output = record.output as f64 * price.output * output_rate;
    let cached = (record.input as f64 * price.input
        + record.cache_read as f64 * price.cache_read
        + record.cache_write as f64 * price.cache_write
        + record.cache_write_long as f64 * price.cache_write_long)
        * input_rate;
    let uncached = prompt as f64 * price.input * input_rate;
    Some(Cost {
        total: (cached + output) / MILLION,
        cache_savings: (uncached - cached) / MILLION,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(model: &str) -> UsageRecord {
        UsageRecord {
            model: model.into(),
            ..UsageRecord::default()
        }
    }

    fn assert_close(actual: f64, expected: f64) {
        assert!((actual - expected).abs() < 1e-9, "{actual} != {expected}");
    }

    #[test]
    fn each_kind_of_token_pays_its_own_price() {
        let cost = cost(&UsageRecord {
            input: 1_000_000,
            cache_read: 1_000_000,
            cache_write: 1_000_000,
            cache_write_long: 1_000_000,
            output: 1_000_000,
            ..record("claude-opus-5-6")
        })
        .unwrap();
        assert_close(cost.total, 4.0 + 0.2 + 5.0 + 8.0 + 20.0);
        assert_close(cost.cache_savings, 16.0 - 17.2);
    }

    #[test]
    fn long_prompts_pay_more_counting_their_cached_tokens() {
        let at = |cache_read| {
            cost(&UsageRecord {
                cache_read,
                output: 1_000_000,
                ..record("gpt-6.2-sol")
            })
            .unwrap()
            .total
        };
        assert_close(at(272_000), 0.0272 + 10.0);
        assert_close(at(272_001), 0.0544002 + 15.0);
    }

    #[test]
    fn a_turn_pays_for_long_prompts_by_the_size_of_each_request() {
        let turn = |requests| {
            let record = UsageRecord {
                requests,
                input: 400_000,
                ..record("grok-4.7")
            };
            cost(&record).unwrap().total
        };
        assert_close(turn(2), 1.6);
        assert_close(turn(3), 0.8);
    }

    #[test]
    fn a_logged_cost_replaces_the_estimate() {
        let logged = |model| {
            cost(&UsageRecord {
                cache_read: 1_000_000,
                requests: 10,
                reported_cost: Some(0.5),
                ..record(model)
            })
            .unwrap()
        };
        assert_close(logged("gpt-6.2-sol").total, 0.5);
        assert_close(logged("gpt-6.2-sol").cache_savings, 1.9);
        assert_close(logged("unlisted").cache_savings, 0.0);
    }

    #[test]
    fn fast_requests_pay_double() {
        let fast = UsageRecord {
            output: 1_000_000,
            fast: true,
            ..record("claude-opus-5-5")
        };
        assert_close(cost(&fast).unwrap().total, 40.0);
    }

    #[test]
    fn snapshots_and_context_tags_share_the_model_price() {
        for model in ["claude-haiku-4-5-20251001", "claude-opus-5-6[1m]"] {
            assert!(cost(&record(model)).is_some(), "{model}");
        }
    }

    #[test]
    fn every_listed_model_has_a_price() {
        for model in [
            "claude-fable-5-2",
            "claude-fable-5-1",
            "claude-fable-5",
            "claude-opus-5",
            "claude-opus-4-1",
            "claude-sonnet-5-6",
            "claude-sonnet-5",
            "claude-sonnet-4-6",
            "claude-haiku-5-5",
            "gpt-6.3-astra",
            "gpt-6-astra",
            "gpt-6-sol",
            "gpt-6.1-terra",
            "gpt-6-luna",
            "gpt-5.6-sol",
            "gpt-5.6-terra",
            "gpt-5.6-luna",
            "gpt-5.5",
            "gpt-5.4",
            "gpt-5.4-mini",
            "gpt-5.4-nano",
            "gpt-5.3-codex",
            "gpt-5.1",
            "grok-4.7",
            "grok-4.5",
            "grok-4.3",
        ] {
            assert!(cost(&record(model)).is_some(), "{model}");
        }
        assert_eq!(cost(&record("codex-auto-review")), None);
    }
}
