pub(super) const MAX_COMMIT_DIFF_BYTES: usize = 20_000;

pub(super) fn build_commit_message_prompt(
    instructions: Option<&str>,
    draft: &str,
    diff: &str,
) -> String {
    let mut prompt = include_str!("../commit_message_prompt.txt").to_owned();
    if let Some(instructions) = instructions {
        prompt.push_str(&format!(
            "\nThe user has provided the following instructions for writing commit messages that you should follow:\n<commit_message_instructions>\n{instructions}\n</commit_message_instructions>\n"
        ));
    }
    if !draft.trim().is_empty() {
        prompt.push_str(&format!(
            "\nThe user has started this commit message. Keep what it says and improve on it:\n<draft>\n{}\n</draft>\n",
            draft.trim()
        ));
    }
    prompt.push_str(&format!("\nHere are the changes in this commit:\n{diff}"));
    prompt
}

fn split_patch(patch: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut current_patch = String::new();
    for line in patch.lines() {
        if line.starts_with("---") && !current_patch.is_empty() {
            result.push(current_patch.trim_end_matches('\n').into());
            current_patch = String::new();
        }
        current_patch.push_str(line);
        current_patch.push('\n');
    }
    if !current_patch.is_empty() {
        result.push(current_patch.trim_end_matches('\n').into());
    }
    result
}

fn truncate_iteratively(patch: &str, max_bytes: usize) -> String {
    let mut current_size = patch.len();
    if current_size <= max_bytes {
        return patch.to_string();
    }
    let mut file_infos: Vec<TruncatedPatch> = split_patch(patch)
        .iter()
        .filter_map(|patch| TruncatedPatch::from_unified_diff(patch))
        .collect();
    if file_infos.is_empty() {
        return patch.to_string();
    }
    current_size = file_infos.iter().map(TruncatedPatch::size).sum::<usize>();
    while current_size > max_bytes {
        let Some(file) = file_infos
            .iter_mut()
            .filter(|file| file.hunks_to_keep > 1)
            .max_by_key(|file| file.hunks_to_keep)
        else {
            break;
        };
        let size_before = file.size();
        file.hunks_to_keep -= 1;
        current_size = current_size.saturating_sub(size_before.saturating_sub(file.size()));
    }
    file_infos
        .iter()
        .map(TruncatedPatch::render)
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn compress_commit_diff(diff_text: &str, max_bytes: usize) -> String {
    if diff_text.len() <= max_bytes {
        return diff_text.to_string();
    }
    let compressed = diff_text
        .lines()
        .map(|line| {
            if line.len() > 256 {
                format!("{}...[truncated]\n", &line[..line.floor_char_boundary(256)])
            } else {
                format!("{line}\n")
            }
        })
        .collect::<String>();
    if compressed.len() <= max_bytes {
        return compressed;
    }
    let mut truncated = truncate_iteratively(&compressed, max_bytes);
    if truncated.len() > max_bytes {
        truncated.truncate(truncated.floor_char_boundary(max_bytes));
        truncated.push_str("\n[diff truncated]\n");
    }
    truncated
}

struct TruncatedPatch {
    header: String,
    hunks: Vec<String>,
    hunks_to_keep: usize,
}

impl TruncatedPatch {
    fn from_unified_diff(patch: &str) -> Option<Self> {
        let mut lines = patch.lines();
        let header = format!("{}\n{}\n", lines.next()?, lines.next()?);
        let mut hunks = Vec::new();
        let mut current_hunk = String::new();
        for line in lines {
            if line.starts_with("@@") {
                if !current_hunk.is_empty() {
                    hunks.push(std::mem::take(&mut current_hunk));
                }
                current_hunk = format!("{line}\n");
            } else if !current_hunk.is_empty() {
                current_hunk.push_str(line);
                current_hunk.push('\n');
            }
        }
        if !current_hunk.is_empty() {
            hunks.push(current_hunk);
        }
        if hunks.is_empty() {
            return None;
        }
        let hunks_to_keep = hunks.len();
        Some(Self {
            header,
            hunks,
            hunks_to_keep,
        })
    }

    fn size(&self) -> usize {
        self.header.len()
            + self
                .hunks
                .iter()
                .take(self.hunks_to_keep)
                .map(String::len)
                .sum::<usize>()
    }

    fn render(&self) -> String {
        let mut out = self.header.clone();
        for hunk in self.hunks.iter().take(self.hunks_to_keep) {
            out.push_str(hunk);
        }
        let skipped_hunks = self.hunks.len() - self.hunks_to_keep;
        if skipped_hunks > 0 {
            out.push_str(&format!("[...skipped {skipped_hunks} hunks...]\n"));
        }
        out
    }
}
