//! Notes attached to lines of code. A note remembers the text it was written on, so it finds its
//! line again after code is inserted or removed above it, even when the file was closed or changed
//! outside the editor in the meantime.

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Lines of surrounding code remembered on each side, to tell apart identical lines.
const CONTEXT_LINES: usize = 2;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Annotation {
    pub id: String,
    /// Absolute path of the file the note was written in.
    pub path: PathBuf,
    /// 1-based, inclusive. Where the note was last known to be.
    pub start_line: usize,
    pub end_line: usize,
    /// The annotated lines as written.
    pub quoted: Vec<String>,
    pub before: Vec<String>,
    pub after: Vec<String>,
    pub text: String,
    pub resolved: bool,
    pub created_at: i64,
    /// The commit whose version of the file is exactly what the note was written on, when there
    /// was one. Lets the note follow its code through edits git can describe.
    #[serde(default)]
    pub commit: Option<String>,
}

/// One hunk of `git diff -U0`: `old_len` lines at `old_start` became `new_len` at `new_start`.
/// For `old_len == 0` the lines were added after `old_start`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Hunk {
    old_start: usize,
    old_len: usize,
    new_start: usize,
    new_len: usize,
}

fn parse_hunks(diff: &str) -> Vec<Hunk> {
    fn range(spec: &str) -> Option<(usize, usize)> {
        let spec = spec.trim_start_matches(['-', '+']);
        match spec.split_once(',') {
            Some((start, len)) => Some((start.parse().ok()?, len.parse().ok()?)),
            None => Some((spec.parse().ok()?, 1)),
        }
    }
    diff.lines()
        .filter(|line| line.starts_with("@@ "))
        .filter_map(|line| {
            let mut parts = line.split_whitespace().skip(1);
            let (old_start, old_len) = range(parts.next()?)?;
            let (new_start, new_len) = range(parts.next()?)?;
            Some(Hunk {
                old_start,
                old_len,
                new_start,
                new_len,
            })
        })
        .collect()
}

/// Where lines `start..=end` of the old file are in the new one. Lines no hunk touches move by
/// the size of the hunks above them. When a hunk rewrote them, the note moves to the rewritten
/// lines: it stays on the code that replaced what it was about.
fn map_through_hunks(start: usize, end: usize, hunks: &[Hunk]) -> (usize, usize) {
    let signed = |hunk: &Hunk| hunk.new_len as isize - hunk.old_len as isize;
    let old_end = |hunk: &Hunk| hunk.old_start + hunk.old_len.saturating_sub(1);
    let touches = |hunk: &Hunk| hunk.old_len > 0 && hunk.old_start <= end && old_end(hunk) >= start;
    let before_start = |hunk: &Hunk| {
        if hunk.old_len == 0 {
            hunk.old_start < start
        } else {
            old_end(hunk) < start
        }
    };
    let shift = |lines: usize, delta: isize| (lines as isize + delta).max(1) as usize;
    let moved_start: isize = hunks
        .iter()
        .filter(|hunk| before_start(hunk))
        .map(signed)
        .sum();
    let touching: Vec<&Hunk> = hunks.iter().filter(|hunk| touches(hunk)).collect();
    let (Some(first), Some(last)) = (touching.first(), touching.last()) else {
        return (shift(start, moved_start), shift(end, moved_start));
    };
    let moved_end: isize = hunks
        .iter()
        .filter(|hunk| before_start(hunk) || (touches(hunk) && old_end(hunk) <= end))
        .map(signed)
        .sum();
    let new_start = if start < first.old_start {
        shift(start, moved_start)
    } else {
        first.new_start.max(1)
    };
    let new_end = if end > old_end(last) {
        shift(end, moved_end)
    } else {
        last.new_start + last.new_len.max(1) - 1
    };
    (new_start, new_end.max(new_start))
}

/// Where a note is now when its exact text is gone but git can say how the file changed since
/// the commit the note was written on.
pub(crate) async fn locate_with_history(annotation: &Annotation, file: &Path) -> Option<(usize, usize)> {
    let commit = annotation.commit.as_deref()?;
    let directory = file.parent()?;
    let diff = crate::turn_history::run_git(
        directory,
        None,
        &[
            "diff",
            "-U0",
            "--no-color",
            "--no-ext-diff",
            commit,
            "--",
            &file.to_string_lossy(),
        ],
    )
    .await
    .ok()?;
    let hunks = parse_hunks(&String::from_utf8_lossy(&diff));
    Some(map_through_hunks(
        annotation.start_line,
        annotation.end_line,
        &hunks,
    ))
}

/// The commit `file`'s text matches exactly, if `text` is the committed version.
pub(crate) async fn commit_matching(file: &Path, text: &str) -> Option<String> {
    let directory = file.parent()?;
    let head = crate::turn_history::run_git(directory, None, &["rev-parse", "HEAD"])
        .await
        .ok()?;
    let head = String::from_utf8_lossy(&head).trim().to_string();
    let committed = crate::turn_history::run_git(
        directory,
        None,
        &["show", &format!("{head}:./{}", file.file_name()?.to_string_lossy())],
    )
    .await
    .ok()?;
    (committed == text.as_bytes()).then_some(head)
}

impl Annotation {
    /// Captures `start_line..=end_line` (1-based) of `file_text` together with its surroundings.
    pub(crate) fn new(
        id: String,
        path: PathBuf,
        file_text: &str,
        start_line: usize,
        end_line: usize,
        text: String,
        created_at: i64,
    ) -> Self {
        let lines: Vec<&str> = file_text.lines().collect();
        let start = start_line.saturating_sub(1).min(lines.len());
        let end = end_line.max(start_line).min(lines.len()).max(start);
        let owned = |range: std::ops::Range<usize>| {
            lines[range].iter().map(|line| line.to_string()).collect()
        };
        Self {
            id,
            path,
            start_line,
            end_line: end_line.max(start_line),
            quoted: owned(start..end),
            before: owned(start.saturating_sub(CONTEXT_LINES)..start),
            after: owned(end..(end + CONTEXT_LINES).min(lines.len())),
            text,
            resolved: false,
            created_at,
            commit: None,
        }
    }

    /// Where the annotated lines are in `file_text` now, as 1-based inclusive lines, or `None`
    /// when they no longer exist. Among several matches the one with the most matching
    /// surroundings wins, then the one nearest the old position.
    pub(crate) fn locate(&self, file_text: &str) -> Option<(usize, usize)> {
        let lines: Vec<&str> = file_text.lines().collect();
        let count = self.quoted.len();
        if count == 0 || count > lines.len() {
            return None;
        }
        // Exact match first, then ignoring indentation changes.
        for same in [
            (|a: &str, b: &str| a.trim_end() == b.trim_end()) as fn(&str, &str) -> bool,
            |a: &str, b: &str| a.trim() == b.trim(),
        ] {
            let best = (0..=lines.len() - count)
                .filter(|&at| (0..count).all(|i| same(lines[at + i], &self.quoted[i])))
                .max_by_key(|&at| {
                    let context = self.context_matches(&lines, at, count, same);
                    let distance = at.abs_diff(self.start_line.saturating_sub(1));
                    (context, std::cmp::Reverse(distance))
                });
            if let Some(at) = best {
                return Some((at + 1, at + count));
            }
        }
        None
    }

    fn context_matches(
        &self,
        lines: &[&str],
        at: usize,
        count: usize,
        same: fn(&str, &str) -> bool,
    ) -> usize {
        let before = self
            .before
            .iter()
            .rev()
            .enumerate()
            .filter(|(back, line)| {
                at.checked_sub(back + 1)
                    .is_some_and(|index| same(lines[index], line))
            })
            .count();
        let after = self
            .after
            .iter()
            .enumerate()
            .filter(|(forward, line)| {
                lines
                    .get(at + count + forward)
                    .is_some_and(|candidate| same(candidate, line))
            })
            .count();
        before + after
    }
}

pub(crate) fn annotations_path(directory: &Path) -> PathBuf {
    directory.join("annotations.json")
}

pub(crate) fn load(directory: &Path) -> Result<Vec<Annotation>> {
    match std::fs::read(annotations_path(directory)) {
        Ok(bytes) => serde_json::from_slice(&bytes).context("annotations.json is damaged"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error.into()),
    }
}

fn save(directory: &Path, annotations: &[Annotation]) -> Result<()> {
    std::fs::create_dir_all(directory)?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer_pretty(&mut file, annotations)?;
    file.persist(annotations_path(directory))
        .map_err(|error| error.error)?;
    Ok(())
}

pub(crate) fn add(directory: &Path, annotation: Annotation) -> Result<()> {
    let mut all = load(directory)?;
    all.push(annotation);
    save(directory, &all)
}

pub(crate) fn set_resolved(directory: &Path, id: &str, resolved: bool) -> Result<()> {
    let mut all = load(directory)?;
    for annotation in all.iter_mut().filter(|annotation| annotation.id == id) {
        annotation.resolved = resolved;
    }
    save(directory, &all)
}

/// The notes of `path` that can still be placed, with their current position, in file order.
/// A note is placed by its text, or failing that by how git says the file changed since the
/// commit the note was written on.
pub(crate) async fn in_file(
    annotations: &[Annotation],
    path: &Path,
    file_text: &str,
) -> Vec<(Annotation, usize, usize)> {
    let mut found = Vec::new();
    for annotation in annotations.iter().filter(|annotation| annotation.path == path) {
        let position = match annotation.locate(file_text) {
            Some(position) => Some(position),
            None => locate_with_history(annotation, path).await,
        };
        if let Some((start, end)) = position {
            found.push((annotation.clone(), start, end));
        }
    }
    found.sort_by_key(|(_, start, _)| *start);
    found
}

/// Text that hands the agent the unresolved notes in `root`, one per line of code. `None` when
/// there are none. Notes whose lines no longer exist are left out.
pub(crate) async fn open_notes_message(directory: &Path, root: &Path) -> Result<Option<String>> {
    let all = load(directory)?;
    let mut files: Vec<&Path> = all
        .iter()
        .filter(|annotation| !annotation.resolved && annotation.path.starts_with(root))
        .map(|annotation| annotation.path.as_path())
        .collect();
    files.sort();
    files.dedup();
    let mut notes = Vec::new();
    for file in files {
        let Ok(text) = std::fs::read_to_string(file) else {
            continue;
        };
        for (annotation, start, _) in in_file(&all, file, &text).await {
            if !annotation.resolved {
                let relative = file.strip_prefix(root).unwrap_or(file);
                notes.push((relative.to_path_buf(), start, annotation.text));
            }
        }
    }
    Ok(format_notes(&notes))
}

fn format_notes(notes: &[(PathBuf, usize, String)]) -> Option<String> {
    if notes.is_empty() {
        return None;
    }
    let mut message = String::from("Notes I left on the code, please take them into account:\n");
    for (path, line, text) in notes {
        message.push_str(&format!(
            "- {}:{line}: {}\n",
            path.to_string_lossy().replace('\\', "/"),
            text.replace('\n', " ")
        ));
    }
    Some(message)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGINAL: &str = "fn a() {\n    one();\n}\n\nfn b() {\n    two();\n    three();\n}\n";

    fn note(start: usize, end: usize) -> Annotation {
        Annotation::new(
            "n".into(),
            "/p/file.rs".into(),
            ORIGINAL,
            start,
            end,
            "why".into(),
            0,
        )
    }

    #[test]
    fn a_note_finds_its_lines_after_code_is_added_or_removed_above() {
        let annotation = note(6, 7);
        assert_eq!(annotation.locate(ORIGINAL), Some((6, 7)));
        let inserted = format!("// header\n// more\n{ORIGINAL}");
        assert_eq!(annotation.locate(&inserted), Some((8, 9)));
        let removed = ORIGINAL.replacen("fn a() {\n    one();\n}\n\n", "", 1);
        assert_eq!(annotation.locate(&removed), Some((2, 3)));
    }

    #[test]
    fn a_note_survives_a_changed_indent_but_not_changed_code() {
        let annotation = note(6, 6);
        let reindented = ORIGINAL.replace("    two();", "\ttwo();");
        assert_eq!(annotation.locate(&reindented), Some((6, 6)));
        let edited = ORIGINAL.replace("two();", "two(1);");
        assert_eq!(annotation.locate(&edited), None);
    }

    #[test]
    fn identical_lines_are_told_apart_by_their_surroundings() {
        let text = "a\nsame\nb\n\nc\nsame\nd\n";
        let annotation = Annotation::new("n".into(), "/p".into(), text, 6, 6, "x".into(), 0);
        // The block moves up two lines, so the old position now points at the wrong `same`.
        let shifted = "c\nsame\nd\n\na\nsame\nb\n";
        assert_eq!(annotation.locate(shifted), Some((2, 2)));
        assert_eq!(annotation.locate(text), Some((6, 6)));
    }

    #[test]
    fn the_agent_is_handed_only_open_notes_that_still_have_their_lines() {
        let open_notes = |directory: &Path, root: &Path| {
            futures::executor::block_on(open_notes_message(directory, root)).unwrap()
        };
        let directory = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("src.rs");
        std::fs::write(&file, ORIGINAL).unwrap();
        let note_at = |id: &str, start: usize, end: usize, text: &str| {
            let mut annotation =
                Annotation::new(id.into(), file.clone(), ORIGINAL, start, end, text.into(), 0);
            annotation.id = id.into();
            annotation
        };
        add(directory.path(), note_at("open", 6, 6, "why two?")).unwrap();
        add(directory.path(), note_at("done", 2, 2, "old")).unwrap();
        set_resolved(directory.path(), "done", true).unwrap();
        assert_eq!(
            open_notes(directory.path(), root.path()),
            Some(
                "Notes I left on the code, please take them into account:\n- src.rs:6: why two?\n"
                    .to_string()
            )
        );
        // The code under the note is gone, and another project has no notes at all.
        std::fs::write(&file, "nothing left\n").unwrap();
        assert_eq!(open_notes(directory.path(), root.path()), None);
        assert_eq!(open_notes(directory.path(), Path::new("/elsewhere")), None);
    }

    #[test]
    fn notes_are_saved_resolved_and_listed_for_their_file_only() {
        let directory = tempfile::tempdir().unwrap();
        assert!(load(directory.path()).unwrap().is_empty());
        add(directory.path(), note(6, 7)).unwrap();
        let mut other = note(2, 2);
        other.id = "other".into();
        other.path = "/p/other.rs".into();
        add(directory.path(), other).unwrap();
        set_resolved(directory.path(), "n", true).unwrap();

        let all = load(directory.path()).unwrap();
        assert_eq!(all.len(), 2);
        let listed = futures::executor::block_on(in_file(
            &all,
            Path::new("/p/file.rs"),
            ORIGINAL,
        ));
        assert_eq!(listed.len(), 1);
        let (annotation, start, end) = &listed[0];
        assert!(annotation.resolved);
        assert_eq!((*start, *end), (6, 7));
    }

    #[test]
    fn lines_move_through_the_hunks_git_reports() {
        let hunk = |old_start, old_len, new_start, new_len| Hunk {
            old_start,
            old_len,
            new_start,
            new_len,
        };
        assert_eq!(
            parse_hunks("diff --git a/x b/x\n@@ -3,0 +4,2 @@ fn\n+a\n+b\n@@ -9 +11 @@\n-c\n+d\n"),
            vec![hunk(3, 0, 4, 2), hunk(9, 1, 11, 1)]
        );
        // Lines added above push the note down; lines added below leave it.
        assert_eq!(map_through_hunks(10, 12, &[hunk(3, 0, 4, 2)]), (12, 14));
        assert_eq!(map_through_hunks(10, 12, &[hunk(20, 0, 21, 5)]), (10, 12));
        // Lines removed above pull it up.
        assert_eq!(map_through_hunks(10, 12, &[hunk(2, 3, 1, 0)]), (7, 9));
        // The note's own line rewritten: it follows the new text.
        assert_eq!(map_through_hunks(10, 10, &[hunk(10, 1, 10, 3)]), (10, 12));
        assert_eq!(map_through_hunks(10, 10, &[hunk(4, 0, 5, 2), hunk(10, 1, 12, 1)]), (12, 12));
    }

    #[gpui::test]
    async fn a_note_follows_its_code_when_the_code_itself_was_edited(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let root = tempfile::tempdir().unwrap();
        let git = |arguments: &[&str]| {
            let output = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(arguments)
                .current_dir(root.path())
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
        };
        git(&["init", "-b", "main"]);
        let file = root.path().join("src.rs");
        std::fs::write(&file, ORIGINAL).unwrap();
        git(&["add", "."]);
        git(&["commit", "-m", "one"]);

        // Written on the committed text, so the note remembers the commit.
        let mut annotation = note(6, 6);
        annotation.path = file.clone();
        assert!(commit_matching(&file, "something else\n").await.is_none());
        annotation.commit = commit_matching(&file, ORIGINAL).await;
        assert!(annotation.commit.is_some());

        // Two lines are added above and the annotated line itself is rewritten.
        let edited = format!("// a\n// b\n{}", ORIGINAL.replace("two();", "two(1);"));
        std::fs::write(&file, &edited).unwrap();
        assert_eq!(annotation.locate(&edited), None);
        assert_eq!(locate_with_history(&annotation, &file).await, Some((8, 8)));
        let listed = in_file(&[annotation.clone()], &file, &edited).await;
        assert_eq!(listed.len(), 1);
        assert_eq!((listed[0].1, listed[0].2), (8, 8));

        // A note with no commit cannot be placed once its text is gone.
        annotation.commit = None;
        assert!(in_file(&[annotation], &file, &edited).await.is_empty());
    }
}
