use super::{ChatView, side_pane::SidePaneContent};
use crate::{AgentChatSettings, session::AgentStore};
use anyhow::{Context as _, Result, anyhow};
use db::{query, sqlez::domain::Domain, sqlez_macros::sql};
use gpui::{App, AppContext as _, Context, Entity, Task, WeakEntity, Window};
use project::Project;
use settings::Settings as _;
use std::time::Duration;
use util::ResultExt as _;
use workspace::{
    ItemId, Workspace, WorkspaceDb, WorkspaceId, delete_unloaded_items, item::SerializableItem,
};

pub struct ChatTabsDb(db::sqlez::thread_safe_connection::ThreadSafeConnection);

impl Domain for ChatTabsDb {
    const NAME: &str = stringify!(ChatTabsDb);

    const MIGRATIONS: &[&str] = &[sql!(
        CREATE TABLE agent_chat_tabs (
            workspace_id INTEGER,
            item_id INTEGER UNIQUE,
            chat_id TEXT NOT NULL,

            PRIMARY KEY(workspace_id, item_id),
            FOREIGN KEY(workspace_id) REFERENCES workspaces(workspace_id)
            ON DELETE CASCADE
        ) STRICT;
    )];
}

db::static_connection!(ChatTabsDb, [WorkspaceDb]);

impl ChatTabsDb {
    query! {
        pub async fn save_chat_tab(
            item_id: ItemId,
            workspace_id: WorkspaceId,
            chat_id: String
        ) -> Result<()> {
            INSERT OR REPLACE INTO agent_chat_tabs(item_id, workspace_id, chat_id)
            VALUES (?, ?, ?)
        }
    }

    query! {
        pub fn get_chat_tab(item_id: ItemId, workspace_id: WorkspaceId) -> Result<Option<String>> {
            SELECT chat_id
            FROM agent_chat_tabs
            WHERE item_id = ? AND workspace_id = ?
        }
    }
}

/// How often to look whether the images being attached to a chat that moves are there.
const ATTACHING_INTERVAL: Duration = Duration::from_millis(50);

impl ChatView {
    /// Makes the chat again for `window`, with what was being written: its editors only work in
    /// the window they were made in.
    pub(super) fn remade_in(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Option<Entity<Self>>> {
        cx.spawn_in(window, async move |this, cx| {
            // An image still being copied would only reach this view, which goes away.
            while this
                .read_with(cx, |this, _| this.staging_count > 0)
                .ok()?
            {
                cx.background_executor().timer(ATTACHING_INTERVAL).await;
            }
            let this = this.upgrade()?;
            cx.update(|window, cx| this.update(cx, |this, cx| this.hand_over(window, cx)))
                .log_err()
        })
    }

    fn hand_over(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<Self> {
        self.cancel_dictation(cx);
        let view = cx.new(|cx| {
            Self::build(
                self.session.clone(),
                self.subagent.clone(),
                self.store.clone(),
                self.project.clone(),
                self.workspace.clone(),
                window,
                cx,
            )
        });
        let draft = self.composer.read(cx).text(cx);
        let answers: Vec<_> = self
            .answer_editors
            .iter()
            .map(|(id, (editor, _))| (id.clone(), editor.read(cx).text(cx)))
            .collect();
        let queued_edit = self.editing_queued.take();
        view.update(cx, |view, cx| {
            view.composer.update(cx, |editor, cx| {
                editor.set_text(draft, window, cx);
                editor.move_to_end(&Default::default(), window, cx);
            });
            view.details_width = self.details_width;
            view.composer_skills = std::mem::take(&mut self.composer_skills);
            view.attachments = std::mem::take(&mut self.attachments);
            view.attachment_error = self.attachment_error.take();
            view.dismissed_command = self.dismissed_command.take();
            view.take_over_queued_edit(queued_edit, cx);
            for (id, answer) in answers {
                if let Some((editor, _)) = view.answer_editors.get(&id) {
                    editor.update(cx, |editor, cx| editor.set_text(answer, window, cx));
                }
            }
            view.selected_options = std::mem::take(&mut self.selected_options);
            view.question_pages = std::mem::take(&mut self.question_pages);
            view.expanded_rows = std::mem::take(&mut self.expanded_rows);
            view.group_overrides = std::mem::take(&mut self.group_overrides);
            view.expanded_users = std::mem::take(&mut self.expanded_users);
            view.expanded_questions = std::mem::take(&mut self.expanded_questions);
            view.expanded_work = std::mem::take(&mut self.expanded_work);
            view.full_output = std::mem::take(&mut self.full_output);
            view.diagram_sources_shown = std::mem::take(&mut self.diagram_sources_shown);
            if !self.list.is_following_tail() {
                view.list.scroll_to(self.list.logical_scroll_top());
            }
            match self.side_pane_content() {
                Some(SidePaneContent::Subagent { subagent, .. }) => {
                    view.open_subagent_in_side_pane(subagent.clone(), window, cx)
                }
                Some(SidePaneContent::File { target, .. }) => {
                    view.open_file_in_side_pane(target.clone(), window, cx)
                }
                Some(SidePaneContent::Details { .. }) => view.toggle_details(window, cx),
                None => {}
            }
        });
        view
    }

    /// Follows the chat to the window it was added to.
    pub(super) fn set_workspace(&mut self, workspace: WeakEntity<Workspace>, cx: &mut App) {
        if let Some(SidePaneContent::Subagent { view, .. }) = self.side_pane_content() {
            view.update(cx, |view, _| view.workspace = workspace.clone());
        }
        let moved = self.workspace != workspace;
        self.workspace = workspace;
        if moved {
            self.remake_details(cx);
        }
    }
}

impl SerializableItem for ChatView {
    fn serialized_item_kind() -> &'static str {
        "AgentChat"
    }

    fn cleanup(
        workspace_id: WorkspaceId,
        alive_items: Vec<ItemId>,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<()>> {
        let db = ChatTabsDb::global(cx);
        delete_unloaded_items(alive_items, workspace_id, "agent_chat_tabs", &db, cx)
    }

    fn deserialize(
        project: Entity<Project>,
        workspace: WeakEntity<Workspace>,
        workspace_id: WorkspaceId,
        item_id: ItemId,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Entity<Self>>> {
        if !AgentChatSettings::get_global(cx).enabled {
            return Task::ready(Err(anyhow!("agent chat is turned off")));
        }
        let db = ChatTabsDb::global(cx);
        let store = AgentStore::global(project.read(cx).languages().clone(), cx);
        window.spawn(cx, async move |cx| {
            let chat_id = db
                .get_chat_tab(item_id, workspace_id)?
                .context("no chat to restore")?;
            let session = store
                .update(cx, |store, cx| store.open_saved_session(chat_id.into(), cx))
                .await?;
            cx.update(|window, cx| {
                let kind = session.read(cx).kind();
                store.update(cx, |store, cx| store.update_agent_if_due(kind, cx));
                cx.new(|cx| ChatView::new(session, store, project, workspace, window, cx))
            })
        })
    }

    fn serialize(
        &mut self,
        workspace: &mut Workspace,
        item_id: ItemId,
        _closing: bool,
        cx: &mut Context<Self>,
    ) -> Option<Task<Result<()>>> {
        if self.is_subagent() || self.is_outside(cx) {
            return None;
        }
        let workspace_id = workspace.database_id()?;
        let chat_id = self.session.read(cx).metadata().id.to_string();
        let db = ChatTabsDb::global(cx);
        Some(cx.background_spawn(
            async move { db.save_chat_tab(item_id, workspace_id, chat_id).await },
        ))
    }

    fn should_serialize(&self, _event: &Self::Event) -> bool {
        false
    }
}
