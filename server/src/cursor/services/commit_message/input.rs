use super::{ai, CommitSettings, Error, Result};

#[cfg(test)]
mod tests;

const MAX_OUTPUT_TOKENS: u64 = 30_000;
const MESSAGE_RESERVE: u64 = 256;
const DIFF_SINGLE_LIMIT: usize = 16_000;
const PREVIOUS_COMMIT_LIMIT: usize = 12;
const PREVIOUS_COMMIT_CHARS: usize = 1_000;
const EXPLICIT_CONTEXT_LIMIT: usize = 20_000;
const INTRO: &str = "Generate a Git commit message for the following changes.";
const DIFFS: &str = "\n\nDiffs:\n";
const HISTORY: &str = "\n\nRecent commit messages:\n";
const CONTEXT: &str = "\n\nExplicit context:\n";
const NOTICE: &str = "\n...[truncated]";

pub(super) struct CommitInput {
    pub(super) text: String,
    pub(super) max_output_tokens: u64,
    pub(super) included_diffs: usize,
    pub(super) total_diffs: usize,
    pub(super) diff_chars: usize,
    pub(super) truncated: bool,
    pub(super) previous_commits: usize,
    pub(super) has_context: bool,
}

impl CommitInput {
    pub(super) fn prepare(
        request: &ai::WriteGitCommitMessageRequest,
        settings: &CommitSettings,
        window: Option<u64>,
        maximum: Option<u64>,
    ) -> Result<Self> {
        let mut max_output_tokens = maximum.unwrap_or(MAX_OUTPUT_TOKENS).min(MAX_OUTPUT_TOKENS);
        let mut remaining = usize::MAX;
        if let Some(window) = window {
            max_output_tokens = max_output_tokens.min(window / 8);
            let bytes = window.saturating_sub(max_output_tokens + MESSAGE_RESERVE);
            remaining = usize::try_from(bytes)
                .unwrap_or(usize::MAX)
                .saturating_sub(settings.effective_prompt().len() + INTRO.len() + DIFFS.len());
        }
        if max_output_tokens == 0 {
            return Err(Error::Config("commit model has no output budget".into()));
        }

        let mut input = Self {
            text: INTRO.to_owned(),
            max_output_tokens,
            included_diffs: 0,
            total_diffs: 0,
            diff_chars: 0,
            truncated: false,
            previous_commits: 0,
            has_context: false,
        };
        let diffs = input.render_diffs(&request.diffs, settings.diff_limit, remaining)?;
        remaining -= diffs.len();
        input.append_history(&request.previous_commit_messages, &mut remaining);
        if let Some(context) = &request.explicit_context {
            let (encoded, truncated) =
                explicit_context_json(context, remaining.saturating_sub(CONTEXT.len()));
            input.truncated |= truncated;
            if !encoded.is_empty() {
                input.has_context = true;
                input.text.push_str(CONTEXT);
                input.text.push_str(&encoded);
            }
        }
        input.text.push_str(DIFFS);
        input.text.push_str(&diffs);
        Ok(input)
    }

    fn render_diffs(&mut self, diffs: &[String], limit: usize, bytes: usize) -> Result<String> {
        let mut rendered = String::new();
        let changes = diffs
            .iter()
            .map(|diff| diff.trim())
            .filter(|diff| !diff.is_empty());
        self.total_diffs = changes.clone().count();
        for diff in changes {
            let separator = if rendered.is_empty() { "" } else { "\n\n" };
            let heading = format!("--- Diff {} ---\n", self.included_diffs + 1);
            let chars = limit
                .saturating_sub(self.diff_chars + separator.len())
                .min(DIFF_SINGLE_LIMIT);
            let available = bytes.saturating_sub(rendered.len() + separator.len() + heading.len());
            let section = truncate_text(diff, chars.saturating_sub(heading.len()), available);
            if section.is_empty() {
                break;
            }
            self.truncated |= section != diff;
            self.included_diffs += 1;
            self.diff_chars += separator.len() + heading.len() + section.chars().count();
            rendered.push_str(separator);
            rendered.push_str(&heading);
            rendered.push_str(&section);
        }
        if rendered.is_empty() {
            return Err(Error::Config(
                "commit model context window cannot fit the prompt and a diff".into(),
            ));
        }
        self.truncated |= self.included_diffs != self.total_diffs;
        Ok(rendered)
    }

    fn append_history(&mut self, history: &[String], remaining: &mut usize) {
        for message in history
            .iter()
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
        {
            if self.previous_commits == PREVIOUS_COMMIT_LIMIT {
                self.truncated = true;
                break;
            }
            let separator = if self.previous_commits == 0 {
                HISTORY
            } else {
                "\n"
            };
            let available = remaining.saturating_sub(separator.len() + 2);
            let section = truncate_text(message, PREVIOUS_COMMIT_CHARS, available);
            self.truncated |= section != message;
            if section.is_empty() {
                break;
            }
            self.previous_commits += 1;
            self.text.push_str(separator);
            self.text.push_str("- ");
            self.text.push_str(&section);
            *remaining -= separator.len() + 2 + section.len();
        }
    }
}

fn explicit_context_json(context: &ai::ExplicitContext, max_bytes: usize) -> (String, bool) {
    let fields = [
        ("context", context.context.trim()),
        (
            "repo_context",
            context.repo_context.as_deref().unwrap_or_default().trim(),
        ),
    ];
    if fields.iter().all(|(_, value)| value.is_empty()) {
        return (String::new(), false);
    }
    let render = |mut remaining: usize| {
        let mut object = serde_json::Map::new();
        let mut truncated = false;
        for (key, text) in fields {
            let value = truncate_text(text, remaining, usize::MAX);
            truncated |= value != text;
            if !value.is_empty() {
                remaining -= value.chars().count();
                object.insert(key.into(), serde_json::Value::String(value));
            }
        }
        (serde_json::Value::Object(object).to_string(), truncated)
    };
    let fits = |encoded: &str| {
        encoded.len() <= max_bytes && encoded.chars().count() <= EXPLICIT_CONTEXT_LIMIT
    };
    let full = render(EXPLICIT_CONTEXT_LIMIT);
    if fits(&full.0) {
        return full;
    }
    let mut lower = 0;
    let mut upper = EXPLICIT_CONTEXT_LIMIT;
    while lower + 1 < upper {
        let budget = (lower + upper) / 2;
        if fits(&render(budget).0) {
            lower = budget;
        } else {
            upper = budget;
        }
    }
    if lower == 0 {
        (String::new(), true)
    } else {
        render(lower)
    }
}

fn truncate_text(value: &str, chars: usize, bytes: usize) -> String {
    let prefix = |chars, bytes| {
        let bounded = &value[..value.floor_char_boundary(bytes)];
        match bounded.char_indices().nth(chars) {
            Some((end, _)) => &bounded[..end],
            None => bounded,
        }
    };
    let text = prefix(chars, bytes);
    if text.len() == value.len() || chars <= NOTICE.len() || bytes <= NOTICE.len() {
        return text.to_owned();
    }
    let marked = prefix(chars - NOTICE.len(), bytes - NOTICE.len()).trim_end();
    if marked.is_empty() {
        return text.to_owned();
    }
    format!("{marked}{NOTICE}")
}
