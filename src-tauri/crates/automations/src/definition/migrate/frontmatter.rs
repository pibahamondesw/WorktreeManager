//! Changes to a frontmatter that keep what they don't touch: the comments, order and style of its
//! other keys. A key it cannot change in place is written again from its values, and the result is
//! refused unless it reads as the changed values.

use serde_norway::{Mapping, Value as Yaml};

use crate::definition::edit::{
    frontmatter_map, is_blank_or_comment, is_top_level_key, UNSAFE_EDIT,
};

const STEPS: &str = "steps";

pub(super) struct Frontmatter {
    values: Mapping,
    sections: Vec<Section>,
    crlf: bool,
}

/// The lines of a top-level key, or the comments and blank lines between two of them.
struct Section {
    key: Option<String>,
    text: String,
}

impl Frontmatter {
    pub fn parse(text: &str) -> Result<Self, String> {
        Ok(Self {
            values: frontmatter_map(text)?,
            sections: sections(text),
            crlf: text.contains("\r\n"),
        })
    }

    pub fn get(&self, key: &str) -> Option<&Yaml> {
        self.values.get(key).filter(|value| !value.is_null())
    }

    pub fn child(&self, key: &str, child: &str) -> Option<&Yaml> {
        self.get(key)?.get(child).filter(|value| !value.is_null())
    }

    /// Puts `sections` where `key` was.
    pub fn replace(&mut self, key: &str, sections: Vec<(&str, Yaml)>) {
        self.values.shift_remove(key);
        let position = self.position(key);
        let mut written = Vec::new();
        for (key, value) in sections {
            written.push(Section {
                key: Some(key.into()),
                text: self.serialized(key, &value),
            });
            self.values.insert(key.into(), value);
        }
        match position {
            Some(position) => drop(self.sections.splice(position..=position, written)),
            None => self.sections.extend(written),
        }
    }

    /// Sets `key.child`, or removes it without a value.
    pub fn set(&mut self, key: &str, child: &str, value: Option<Yaml>) {
        let mut section = match self.get(key) {
            Some(Yaml::Mapping(section)) => section.clone(),
            _ => Mapping::new(),
        };
        let previous = match &value {
            Some(value) => section.insert(child.into(), value.clone()),
            None => section.shift_remove(child),
        };
        if previous == value {
            return;
        }
        let Some(position) = self.position(key) else {
            self.replace(key, vec![(key, Yaml::Mapping(section))]);
            return;
        };
        let child_text = value.map(|value| self.serialized(child, &value));
        let edited = with_child(&self.sections[position].text, child, child_text.as_deref());
        self.rewrite(position, key, Yaml::Mapping(section), edited);
    }

    /// Puts `added` before the steps it has.
    pub fn prepend_steps(&mut self, added: Vec<Yaml>) {
        let written = self.get(STEPS).and_then(Yaml::as_sequence);
        let steps = added.iter().chain(written.into_iter().flatten());
        let steps = Yaml::Sequence(steps.cloned().collect());
        if let Some(position) = self.position(STEPS) {
            let items = self.newlines(serialized(&Yaml::Sequence(added)));
            let edited = with_first_items(&self.sections[position].text, &items);
            self.rewrite(position, STEPS, steps, edited);
        }
    }

    pub fn finish(self) -> Result<String, String> {
        let text: String = self
            .sections
            .iter()
            .map(|section| section.text.as_str())
            .collect();
        if frontmatter_map(&text).ok() != Some(self.values) {
            return Err(UNSAFE_EDIT.into());
        }
        Ok(text)
    }

    fn rewrite(&mut self, position: usize, key: &str, value: Yaml, edited: Option<String>) {
        let mut expected = Mapping::new();
        expected.insert(key.into(), value.clone());
        let in_place = edited.filter(|text| frontmatter_map(text).ok().as_ref() == Some(&expected));
        let text = in_place.unwrap_or_else(|| self.serialized(key, &value));
        self.sections[position].text = text;
        self.values.insert(key.into(), value);
    }

    fn position(&self, key: &str) -> Option<usize> {
        self.sections
            .iter()
            .position(|section| section.key.as_deref() == Some(key))
    }

    fn serialized(&self, key: &str, value: &Yaml) -> String {
        let mut section = Mapping::new();
        section.insert(key.into(), value.clone());
        self.newlines(serialized(&Yaml::Mapping(section)))
    }

    fn newlines(&self, text: String) -> String {
        if self.crlf {
            text.replace('\n', "\r\n")
        } else {
            text
        }
    }
}

fn serialized(value: &Yaml) -> String {
    serde_norway::to_string(value).unwrap_or_default()
}

fn sections(text: &str) -> Vec<Section> {
    let mut sections: Vec<Section> = Vec::new();
    let mut between = String::new();
    for line in text.split_inclusive('\n') {
        if is_top_level_key(line) {
            sections.push(Section {
                key: None,
                text: std::mem::take(&mut between),
            });
            let key = line.split(':').next().unwrap_or_default().trim();
            sections.push(Section {
                key: Some(key.trim_matches(['"', '\'']).into()),
                text: line.into(),
            });
        } else if is_blank_or_comment(line) || sections.is_empty() {
            between.push_str(line);
        } else if let Some(section) = sections.last_mut() {
            section.text.push_str(&std::mem::take(&mut between));
            section.text.push_str(line);
        }
    }
    sections.push(Section {
        key: None,
        text: between,
    });
    sections
}

/// The lines of a block-style section and the indentation of its content; `None` when its content
/// starts on the key's own line.
fn block(text: &str) -> Option<(Vec<&str>, usize)> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let (_, inline) = lines.first()?.split_once(':')?;
    let content = lines[1..].iter().find(|line| !is_blank_or_comment(line))?;
    is_blank_or_comment(inline).then(|| (lines.clone(), indentation(content)))
}

fn indentation(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

fn indented(text: &str, indent: usize) -> String {
    let margin = " ".repeat(indent);
    text.split_inclusive('\n')
        .map(|line| format!("{margin}{line}"))
        .collect()
}

fn with_child(text: &str, child: &str, written: Option<&str>) -> Option<String> {
    let (lines, indent) = block(text)?;
    let written = written.map_or_else(String::new, |written| indented(written, indent));
    let is_child = |line: &str| {
        let name = line.get(indent..).and_then(|line| line.split_once(':'));
        indentation(line) == indent && name.is_some_and(|(name, _)| name.trim_end() == child)
    };
    let Some(start) = lines.iter().skip(1).position(|line| is_child(line)) else {
        let end = if text.ends_with('\n') { "" } else { "\n" };
        return Some(format!("{text}{end}{written}"));
    };
    let start = start + 1;
    let ends = |line: &&str| is_blank_or_comment(line) || indentation(line) <= indent;
    let end = lines[start + 1..]
        .iter()
        .position(ends)
        .map_or(lines.len(), |offset| start + 1 + offset);
    Some(format!(
        "{}{written}{}",
        lines[..start].concat(),
        lines[end..].concat()
    ))
}

fn with_first_items(text: &str, items: &str) -> Option<String> {
    let (lines, indent) = block(text)?;
    Some(format!(
        "{}{}{}",
        lines[0],
        indented(items, indent),
        lines[1..].concat()
    ))
}
