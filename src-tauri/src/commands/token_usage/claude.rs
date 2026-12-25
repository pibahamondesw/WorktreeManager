//! Claude Code's token usage, read from its transcripts and those of their subagents.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{read_lines, TokenUsageSource, UsageRecord, UsageScope};
use crate::commands::chat::claude::{projects_dir, unix_seconds};

const SYNTHETIC_MODEL: &str = "<synthetic>";

pub(crate) struct ClaudeTokenUsage {
    home: Option<PathBuf>,
}

impl ClaudeTokenUsage {
    pub(crate) fn new(home: Option<PathBuf>) -> Self {
        Self { home }
    }

    fn all_project_dirs(&self) -> Vec<PathBuf> {
        self.home
            .iter()
            .flat_map(|home| entries(&home.join(".claude").join("projects")))
            .collect()
    }
}

impl TokenUsageSource for ClaudeTokenUsage {
    fn records(&self, scope: &UsageScope) -> Result<Vec<UsageRecord>, String> {
        let dirs = match scope {
            UsageScope::Folders(folders) => folders
                .iter()
                .filter_map(|folder| projects_dir(self.home.as_deref(), folder))
                .collect(),
            UsageScope::Conversations(_) => self.all_project_dirs(),
        };
        let mut records = Vec::new();
        for (conversation, transcript) in dirs.iter().flat_map(|dir| conversations(dir)) {
            if matches!(scope, UsageScope::Conversations(ids) if !ids.contains(&conversation)) {
                continue;
            }
            let subagents = transcript.with_extension("").join("subagents");
            for file in std::iter::once(transcript).chain(transcripts_under(&subagents)) {
                read_lines(&file, |line| {
                    records.extend(parse(line, &conversation));
                })?;
            }
        }
        Ok(records)
    }
}

fn entries(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .collect()
}

fn is_transcript(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "jsonl")
}

fn conversations(project: &Path) -> Vec<(String, PathBuf)> {
    entries(project)
        .into_iter()
        .filter(|path| is_transcript(path))
        .filter_map(|path| Some((path.file_stem()?.to_str()?.to_string(), path)))
        .collect()
}

fn transcripts_under(dir: &Path) -> Vec<PathBuf> {
    let (dirs, files): (Vec<_>, Vec<_>) = entries(dir).into_iter().partition(|path| path.is_dir());
    files
        .into_iter()
        .filter(|path| is_transcript(path))
        .chain(dirs.iter().flat_map(|dir| transcripts_under(dir)))
        .collect()
}

/// One line per content block repeats the usage of its request, under the same message id.
fn parse(line: &str, conversation: &str) -> Option<UsageRecord> {
    if !line.contains("\"usage\"") {
        return None;
    }
    let entry: Value = serde_json::from_str(line).ok()?;
    let message = &entry["message"];
    let model = message["model"].as_str()?;
    if entry["type"] != "assistant" || model == SYNTHETIC_MODEL {
        return None;
    }
    let usage = &message["usage"];
    let tokens = |value: &Value| value.as_u64().unwrap_or_default();
    let written = tokens(&usage["cache_creation_input_tokens"]);
    let written_long = tokens(&usage["cache_creation"]["ephemeral_1h_input_tokens"]).min(written);
    Some(UsageRecord {
        key: message["id"].as_str()?.to_string(),
        at: unix_seconds(entry["timestamp"].as_str()?)?,
        agent: "claude".into(),
        conversations: [conversation.to_string()].into(),
        model: model.to_string(),
        requests: 1,
        input: tokens(&usage["input_tokens"]),
        cache_read: tokens(&usage["cache_read_input_tokens"]),
        cache_write: written - written_long,
        cache_write_long: written_long,
        output: tokens(&usage["output_tokens"]),
        fast: usage["speed"] == "fast",
        reported_cost: None,
    })
}
