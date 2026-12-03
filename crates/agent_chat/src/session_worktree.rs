use anyhow::{Context as _, Result};
use git::repository::CreateWorktreeTarget;
use git_ui_core::{created_worktrees, worktree_names::generate_worktree_name};
use gpui::{AsyncApp, Entity};
use project::{git_store::Repository, project_settings::ProjectSettings};
use settings::Settings as _;
use std::path::PathBuf;

pub(crate) struct SessionWorktree {
    pub path: PathBuf,
    pub branch: String,
    pub repository_root: PathBuf,
}

pub(crate) async fn create_session_worktree(
    repository: Entity<Repository>,
    cx: &mut AsyncApp,
) -> Result<SessionWorktree> {
    let existing = repository
        .update(cx, |repository, _| repository.worktrees())
        .await
        .context("listing worktrees was canceled")??;
    let existing_names: Vec<String> = existing
        .iter()
        .filter_map(|worktree| {
            let reference = worktree.ref_name.as_ref()?;
            Some(
                reference
                    .strip_prefix("refs/heads/")
                    .unwrap_or(reference)
                    .to_string(),
            )
        })
        .collect();
    let existing_refs: Vec<&str> = existing_names.iter().map(String::as_str).collect();
    let branch = generate_worktree_name(&existing_refs, &mut rand::rng())
        .context("could not find an unused worktree name")?;

    let directory_setting =
        cx.update(|cx| ProjectSettings::get_global(cx).git.worktree_directory.clone());
    let (path, repository_root, receiver) = repository.update(cx, |repository, _| {
        let path = repository.path_for_new_linked_worktree(&branch, &directory_setting)?;
        let repository_root = repository
            .main_worktree_abs_path()
            .unwrap_or(repository.work_directory_abs_path.as_ref())
            .to_path_buf();
        let receiver = repository.create_worktree(
            CreateWorktreeTarget::NewBranch {
                branch_name: branch.clone(),
                base_sha: None,
            },
            path.clone(),
        );
        anyhow::Ok((path, repository_root, receiver))
    })?;
    receiver
        .await
        .context("creating the worktree was canceled")??;

    created_worktrees::record_created_worktree_for_repo(&repository, &path, None, cx).await;

    Ok(SessionWorktree {
        path,
        branch,
        repository_root,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use fs::FakeFs;
    use gpui::TestAppContext;
    use project::Project;
    use serde_json::json;
    use settings::SettingsStore;
    use util::path;

    fn init_test(cx: &mut TestAppContext) {
        zlog::init_test();
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            ProjectSettings::register(cx);
        });
    }

    async fn repository_in_fake_project(
        cx: &mut TestAppContext,
    ) -> (Entity<Project>, Entity<Repository>) {
        let fs = FakeFs::new(cx.background_executor.clone());
        fs.insert_tree(
            path!("/root"),
            json!({ "project": { ".git": {}, "src": { "main.rs": "fn main() {}" } } }),
        )
        .await;
        let project = Project::test(fs, [path!("/root/project").as_ref()], cx).await;
        cx.run_until_parked();
        let repository = project
            .read_with(cx, |project, cx| project.active_repository(cx))
            .expect("project has an active repository");
        (project, repository)
    }

    #[gpui::test]
    async fn creates_worktree_on_new_branch_and_records_it(cx: &mut TestAppContext) {
        init_test(cx);
        let (_project, repository) = repository_in_fake_project(cx).await;

        let worktree = create_session_worktree(repository.clone(), &mut cx.to_async())
            .await
            .expect("worktree is created");

        assert!(!worktree.branch.is_empty());
        assert_eq!(worktree.repository_root, PathBuf::from(path!("/root/project")));
        let listed = repository
            .update(cx, |repository, _| repository.worktrees())
            .await
            .expect("listing is not canceled")
            .expect("listing succeeds");
        assert!(listed.iter().any(|listed| listed.path == worktree.path));
        let recorded =
            cx.update(|cx| created_worktrees::recorded_created_at(&worktree.path, None, cx));
        assert!(recorded.is_some());
    }

    #[gpui::test]
    async fn names_do_not_collide_with_existing_worktrees(cx: &mut TestAppContext) {
        init_test(cx);
        let (_project, repository) = repository_in_fake_project(cx).await;

        let first = create_session_worktree(repository.clone(), &mut cx.to_async())
            .await
            .expect("first worktree is created");
        let second = create_session_worktree(repository, &mut cx.to_async())
            .await
            .expect("second worktree is created");

        assert_ne!(first.branch, second.branch);
        assert_ne!(first.path, second.path);
    }
}
