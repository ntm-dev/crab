//! Blame for the old side of a split diff.
//!
//! The old side shows the base text of a diff, a buffer that is not a file of the project, so
//! the live blame of an editor cannot resolve a repository for it. The base text is a git
//! revision though, so its blame is computed from that revision and attached as a static blame.

use editor::{GitBlame, SplittableEditor};
use git::{Oid, repository::RepoPath};
use gpui::{App, AppContext as _, Entity, EntityId, Task, Window};
use language::{Buffer, LineEnding};
use project::{Project, git_store::Repository};

/// Where the base text of a diff comes from.
#[derive(Clone)]
pub(crate) enum OldSideRevision {
    /// Blame the base text as it is, as if it were the working copy: lines it shares with the
    /// history are blamed on the commits that introduced them, the others (a staged change,
    /// for a base that is the index) are not committed. Right for the bases that are HEAD or
    /// the index.
    Contents,
    /// A revision that git resolves, such as a branch, or `<sha>^`, the first parent of a
    /// commit: the old side of the diff a commit introduced. A revision that does not
    /// resolve, like the parent of a root commit, blames nothing.
    Named(String),
    /// The merge base of two revisions: the old side of a branch diff.
    MergeBase { first: String, second: String },
}

/// The base text of one file of a diff, and where it comes from.
pub(crate) struct OldSideBlameRequest {
    pub base_buffer: Entity<Buffer>,
    pub path: RepoPath,
    pub revision: OldSideRevision,
}

/// What an old-side blame was started for. When it changes, the blame is out of date: the
/// old-side editor was replaced, or a base text buffer was replaced or edited.
#[derive(Clone, PartialEq)]
pub(crate) struct OldSideBlameKey {
    editor: EntityId,
    base_buffers: Vec<(EntityId, clock::Global)>,
}

impl OldSideBlameKey {
    pub fn new<'a>(
        old_side_editor: EntityId,
        base_buffers: impl IntoIterator<Item = &'a Entity<Buffer>>,
        cx: &App,
    ) -> Self {
        Self {
            editor: old_side_editor,
            base_buffers: base_buffers
                .into_iter()
                .map(|buffer| (buffer.entity_id(), buffer.read(cx).version()))
                .collect(),
        }
    }
}

/// Blames every requested file and installs the result on the old-side editor of `editor`, so
/// that clicking a line there shows the commit that introduced it.
///
/// A file blamed at a revision whose content differs from the text shown is left out: its
/// blame rows would not line up with the lines on screen.
pub(crate) fn attach_old_side_blame(
    editor: &Entity<SplittableEditor>,
    project: Entity<Project>,
    repository: Entity<Repository>,
    requests: Vec<OldSideBlameRequest>,
    window: &mut Window,
    cx: &mut App,
) -> Task<()> {
    let editor = editor.downgrade();
    window.spawn(cx, async move |cx| {
        let mut blames = Vec::new();
        let mut resolved: Option<(OldSideRevision, Option<Oid>)> = None;
        for request in requests {
            if matches!(request.revision, OldSideRevision::Contents) {
                let (content, line_ending) = request
                    .base_buffer
                    .read_with(cx, |buffer, _| (buffer.as_rope().clone(), buffer.line_ending()));
                let blame = repository.update(cx, |repository, _| {
                    repository.blame_content(request.path.clone(), content, line_ending)
                });
                if let Ok(Ok(blame)) = blame.await {
                    blames.push((request.base_buffer, blame));
                }
                continue;
            }

            let oid = match &resolved {
                Some((resolved_for, oid)) if revision_eq(resolved_for, &request.revision) => *oid,
                _ => {
                    let oid = resolve(&repository, &request.revision, cx).await;
                    resolved = Some((request.revision.clone(), oid));
                    oid
                }
            };
            let Some(oid) = oid else {
                continue;
            };
            let blame_task = repository.update(cx, |repository, cx| {
                repository.blame_buffer_at_revision(request.path.clone(), oid, cx)
            });
            let Ok((mut content, blame)) = blame_task.await else {
                continue;
            };
            LineEnding::normalize(&mut content);
            let matches = request
                .base_buffer
                .read_with(cx, |buffer, _| buffer.text() == content);
            if matches {
                blames.push((request.base_buffer, blame));
            }
        }
        if blames.is_empty() {
            return;
        }
        editor
            .update_in(cx, |splittable, window, cx| {
                let Some(old_side) = splittable.lhs_editor().cloned() else {
                    return;
                };
                let multibuffer = old_side.read(cx).buffer().clone();
                let blame = cx.new(|cx| {
                    GitBlame::new_static(multibuffer, project, repository, blames, None, cx)
                });
                old_side.update(cx, |editor, cx| {
                    editor.set_static_inline_blame(blame, window, cx)
                });
            })
            .ok();
    })
}

fn revision_eq(a: &OldSideRevision, b: &OldSideRevision) -> bool {
    match (a, b) {
        (OldSideRevision::Named(a), OldSideRevision::Named(b)) => a == b,
        (
            OldSideRevision::MergeBase { first, second },
            OldSideRevision::MergeBase {
                first: other_first,
                second: other_second,
            },
        ) => first == other_first && second == other_second,
        _ => false,
    }
}

async fn resolve(
    repository: &Entity<Repository>,
    revision: &OldSideRevision,
    cx: &mut gpui::AsyncWindowContext,
) -> Option<Oid> {
    match revision {
        OldSideRevision::Contents => None,
        OldSideRevision::Named(name) => {
            let details = repository.update(cx, |repository, _| repository.show(name.clone()));
            match details.await {
                Ok(Ok(details)) => details.sha.parse::<Oid>().ok(),
                _ => None,
            }
        }
        OldSideRevision::MergeBase { first, second } => {
            let oid = repository.update(cx, |repository, _| {
                repository.merge_base(first.clone(), second.clone())
            });
            match oid.await {
                Ok(Ok(oid)) => oid,
                _ => None,
            }
        }
    }
}
