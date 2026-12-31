//! In which groups and in what order the panel lists chats, and the menu that sets it.

use super::{RowStatus, needs_attention, project_name};
use crate::{
    AgentChatSettings,
    session::{
        AgentStore, ChatActivity, ChatGrouping, ChatListPrefs, ChatSort, ChatStatusFilter,
        SessionSummary,
    },
};
use agent_harness::{CloudSession, RunningSession, RunningState};
use chrono::{DateTime, NaiveDate, TimeZone};
use collections::HashSet;
use gpui::{App, Entity, SharedString, Window};
use i18n::t;
use settings::Settings as _;
use std::{
    cmp::Reverse,
    path::{Path, PathBuf},
};
use ui::{ContextMenu, IconPosition};

/// How many chats a group shows while lists are not shown in full.
const SHORT_LIST: usize = 10;

pub(super) enum Source {
    Own(SessionSummary),
    Outside(RunningSession),
    Cloud(CloudSession),
}

pub(super) struct ListedChat {
    pub(super) source: Source,
    pub(super) folder: Folder,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Folder {
    Path(PathBuf),
    /// The repository of a cloud session that is not open here, as `owner/name`.
    Repository(String),
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum DateGroup {
    Today,
    Yesterday,
    Week,
    Month,
    Older,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Environment {
    Local,
    Worktree,
    Outside,
    Web,
}

/// Groups are listed in this order, except folders.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum GroupKind {
    Pinned,
    Chats,
    Date(DateGroup),
    Status(RowStatus),
    Environment(Environment),
    Folder(Folder),
}

pub(super) struct ListGroup<'a> {
    pub(super) kind: GroupKind,
    pub(super) total: usize,
    pub(super) collapsed: bool,
    pub(super) rows: Vec<ListRow<'a>>,
    /// How many chats are left out to keep the list short. `Some(0)` when it is long and the user
    /// asked for all of it; `None` when there is nothing to ask.
    pub(super) hidden: Option<usize>,
}

pub(super) struct ListRow<'a> {
    pub(super) chat: &'a ListedChat,
    pub(super) nested: bool,
}

/// What the layout depends on besides the chats.
pub(super) struct Listing<'a, Zone: TimeZone> {
    pub(super) prefs: &'a ChatListPrefs,
    pub(super) searching: bool,
    pub(super) active_id: Option<&'a str>,
    /// The keys of the groups the user asked to see all of.
    pub(super) in_full: &'a HashSet<String>,
    pub(super) now: DateTime<Zone>,
    pub(super) roots: &'a [PathBuf],
    pub(super) environments: &'a [Environment],
}

impl ListedChat {
    pub(super) fn own(session: SessionSummary) -> Self {
        Self {
            folder: Folder::Path(session.project_root.clone()),
            source: Source::Own(session),
        }
    }

    pub(super) fn id(&self) -> &str {
        match &self.source {
            Source::Own(session) => &session.id,
            Source::Outside(session) => &session.id,
            Source::Cloud(session) => &session.id,
        }
    }

    fn title(&self) -> &str {
        match &self.source {
            Source::Own(session) => &session.title,
            Source::Outside(session) => &session.title,
            Source::Cloud(session) => &session.title,
        }
    }

    /// When it was made; of a cloud session only its last update is known.
    fn created_at(&self) -> i64 {
        match &self.source {
            Source::Own(session) => session.created_at,
            Source::Outside(session) => session.started_at,
            Source::Cloud(session) => session.updated_at,
        }
    }

    /// When something last happened in it. A session outside counts as in use for as long as it
    /// is open: when it was last used is not known.
    fn updated_at(&self, now: i64) -> i64 {
        match &self.source {
            Source::Own(session) => session.updated_at,
            Source::Outside(_) => now,
            Source::Cloud(session) => session.updated_at,
        }
    }

    fn status(&self) -> RowStatus {
        let state = match &self.source {
            Source::Own(session) => return RowStatus::of(session),
            Source::Outside(session) => &session.state,
            Source::Cloud(session) => &session.state,
        };
        match state {
            RunningState::Working => RowStatus::Working,
            RunningState::Waiting { .. } => RowStatus::Input,
            RunningState::Idle => RowStatus::Idle,
        }
    }

    fn environment(&self) -> Environment {
        match &self.source {
            Source::Own(session) if session.worktree.is_some() => Environment::Worktree,
            Source::Own(_) => Environment::Local,
            Source::Outside(_) => Environment::Outside,
            Source::Cloud(_) => Environment::Web,
        }
    }

    fn is_pinned(&self) -> bool {
        matches!(&self.source, Source::Own(session) if session.pinned)
    }

    /// The chat it is a side chat of.
    fn side_chat_of(&self) -> Option<&str> {
        match &self.source {
            Source::Own(session) if session.side_chat => session.parent_id.as_deref(),
            _ => None,
        }
    }

    /// Whether it is listed even in a collapsed group.
    fn shows_when_collapsed(&self) -> bool {
        matches!(&self.source, Source::Own(session) if needs_attention(session))
    }

    fn is_in_use(&self) -> bool {
        self.shows_when_collapsed() || matches!(self.status(), RowStatus::Working | RowStatus::Input)
    }

    /// Whether the search for `query`, in lower case, finds it.
    pub(super) fn matches(&self, query: &str) -> bool {
        let has = |text: &str| text.to_lowercase().contains(query);
        let (project, branch) = match &self.source {
            Source::Own(session) => (
                session.project_root.file_name().map(|name| name.to_string_lossy()),
                session.branch.as_deref(),
            ),
            Source::Outside(_) => (None, None),
            Source::Cloud(session) => (None, session.branch.as_deref()),
        };
        query.is_empty()
            || has(self.title())
            || project.is_some_and(|project| has(&project))
            || branch.is_some_and(has)
    }

    /// Whether something happened in it as recently as the user wants, or happens now.
    pub(super) fn is_recent(&self, activity: ChatActivity, now: i64) -> bool {
        activity.days().is_none_or(|days| {
            self.is_in_use() || self.updated_at(now) >= now - days * 24 * 60 * 60
        })
    }
}

impl DateGroup {
    const ALL: [Self; 5] = [Self::Today, Self::Yesterday, Self::Week, Self::Month, Self::Older];

    fn of(day: NaiveDate, today: NaiveDate) -> Self {
        match (today - day).num_days() {
            ..=0 => Self::Today,
            1 => Self::Yesterday,
            2..=7 => Self::Week,
            8..=30 => Self::Month,
            _ => Self::Older,
        }
    }

    fn label(self) -> SharedString {
        match self {
            Self::Today => t!("Today"),
            Self::Yesterday => t!("Yesterday"),
            Self::Week => t!("Previous 7 Days"),
            Self::Month => t!("Previous 30 Days"),
            Self::Older => t!("Older"),
        }
    }
}

impl GroupKind {
    pub(super) fn key(&self) -> String {
        match self {
            Self::Pinned => "agent-pinned".into(),
            Self::Chats => "agent-chats".into(),
            Self::Date(date) => format!("agent-date:{date:?}"),
            Self::Status(status) => format!("agent-status:{status:?}"),
            Self::Environment(Environment::Outside) => "outside".into(),
            Self::Environment(Environment::Web) => "cloud".into(),
            Self::Environment(environment) => format!("agent-environment:{environment:?}"),
            Self::Folder(Folder::Path(path)) => format!("agent-project:{}", path.to_string_lossy()),
            Self::Folder(Folder::Repository(name)) => format!("agent-repository:{name}"),
            Self::Folder(Folder::Unknown) => "agent-no-folder".into(),
        }
    }

    pub(super) fn label(&self) -> SharedString {
        match self {
            Self::Pinned => t!("Pinned"),
            Self::Chats => t!("Chats"),
            Self::Date(date) => date.label(),
            Self::Status(RowStatus::Input) => t!("Needs input"),
            Self::Status(status) => status.label().unwrap_or_else(|| t!("Idle")),
            Self::Environment(Environment::Local) => t!("In the Project Folder"),
            Self::Environment(Environment::Worktree) => t!("In a Worktree"),
            Self::Environment(Environment::Outside) => t!("Running outside"),
            Self::Environment(Environment::Web) => t!("On claude.ai"),
            Self::Folder(Folder::Path(path)) => project_name(path).into(),
            Self::Folder(Folder::Repository(name)) => name.clone().into(),
            Self::Folder(Folder::Unknown) => t!("No Folder"),
        }
    }
}

impl<Zone: TimeZone> Listing<'_, Zone> {
    fn kind_of(&self, chat: &ListedChat) -> GroupKind {
        match self.prefs.group_by {
            ChatGrouping::None => match chat.environment() {
                Environment::Local | Environment::Worktree => GroupKind::Chats,
                elsewhere => GroupKind::Environment(elsewhere),
            },
            ChatGrouping::Date => {
                let at = match self.prefs.sort {
                    ChatSort::Created => chat.created_at(),
                    ChatSort::Updated | ChatSort::Name => chat.updated_at(self.now.timestamp()),
                };
                let day = self.now.timezone().timestamp_opt(at, 0).single();
                GroupKind::Date(day.map_or(DateGroup::Older, |day| {
                    DateGroup::of(day.date_naive(), self.now.date_naive())
                }))
            }
            ChatGrouping::Status => GroupKind::Status(chat.status()),
            ChatGrouping::Folder => GroupKind::Folder(chat.folder.clone()),
            ChatGrouping::Environment => GroupKind::Environment(chat.environment()),
        }
    }

    /// The groups there can be, whether or not a chat is in them.
    fn known_groups(&self) -> Vec<GroupKind> {
        match self.prefs.group_by {
            ChatGrouping::None => Vec::new(),
            ChatGrouping::Date => DateGroup::ALL.map(GroupKind::Date).to_vec(),
            ChatGrouping::Status => RowStatus::ALL.map(GroupKind::Status).to_vec(),
            ChatGrouping::Folder => self
                .roots
                .iter()
                .map(|root| GroupKind::Folder(Folder::Path(root.clone())))
                .collect(),
            ChatGrouping::Environment => self
                .environments
                .iter()
                .copied()
                .map(GroupKind::Environment)
                .collect(),
        }
    }

    fn group<'a>(
        &self,
        kind: GroupKind,
        members: &[&'a ListedChat],
        chats: &'a [ListedChat],
    ) -> ListGroup<'a> {
        let key = kind.key();
        let collapsed = !self.searching && self.prefs.collapsed_sections.contains(&key);
        let can_shorten = self.prefs.shorten_lists
            && !self.searching
            && !collapsed
            && members.len() > SHORT_LIST;
        let is_short = can_shorten && !self.in_full.contains(&key);
        let stays = |chat: &ListedChat| chat.is_in_use() || self.active_id == Some(chat.id());
        let mut hidden = 0;
        let mut rows = Vec::new();
        for (position, &chat) in members.iter().enumerate() {
            let mut children: Vec<&ListedChat> = chats
                .iter()
                .filter(|child| child.side_chat_of() == Some(chat.id()))
                .collect();
            if collapsed {
                children.retain(|child| child.shows_when_collapsed());
                if !chat.shows_when_collapsed() && children.is_empty() {
                    continue;
                }
            }
            if is_short
                && position >= SHORT_LIST
                && !stays(chat)
                && !children.iter().any(|child| stays(child))
            {
                hidden += 1;
                continue;
            }
            rows.push(ListRow {
                chat,
                nested: false,
            });
            rows.extend(children.into_iter().map(|chat| ListRow { chat, nested: true }));
        }
        ListGroup {
            kind,
            total: members.len(),
            collapsed,
            rows,
            hidden: (can_shorten && (hidden > 0 || !is_short)).then_some(hidden),
        }
    }
}

/// Puts `chats` in the order the user chose; those that are equal in it stay as they are.
pub(super) fn sort_chats(chats: &mut [ListedChat], prefs: &ChatListPrefs, now: i64) {
    let key = |chat: &ListedChat| match prefs.sort {
        ChatSort::Updated => (chat.updated_at(now), chat.created_at(), String::new()),
        ChatSort::Created => (chat.created_at(), chat.updated_at(now), String::new()),
        ChatSort::Name => (0, 0, chat.title().to_lowercase()),
    };
    if prefs.ascending {
        chats.sort_by_cached_key(key);
    } else {
        chats.sort_by_cached_key(|chat| Reverse(key(chat)));
    }
}

/// The groups of `chats`, which are sorted already.
pub(super) fn layout_list<'a, Zone: TimeZone>(
    chats: &'a [ListedChat],
    listing: &Listing<Zone>,
) -> Vec<ListGroup<'a>> {
    let prefs = listing.prefs;
    let ids: HashSet<&str> = chats.iter().map(ListedChat::id).collect();
    let (pinned, rest): (Vec<&ListedChat>, Vec<&ListedChat>) = chats
        .iter()
        .filter(|chat| chat.side_chat_of().is_none_or(|parent| !ids.contains(parent)))
        .partition(|chat| chat.is_pinned());
    let mut groups: Vec<(GroupKind, Vec<&ListedChat>)> = Vec::new();
    for chat in rest {
        let kind = listing.kind_of(chat);
        match groups.iter_mut().find(|(known, _)| *known == kind) {
            Some((_, members)) => members.push(chat),
            None => groups.push((kind, vec![chat])),
        }
    }
    if prefs.show_empty_groups && !listing.searching {
        for kind in listing.known_groups() {
            if !groups.iter().any(|(known, _)| *known == kind) {
                groups.push((kind, Vec::new()));
            }
        }
    }
    // Folders stay in the order of their first chats.
    if prefs.group_by != ChatGrouping::Folder {
        groups.sort_by(|(left, _), (right, _)| left.cmp(right));
    }
    if prefs.group_by == ChatGrouping::Date && prefs.ascending && prefs.sort != ChatSort::Name {
        groups.reverse();
    }
    if !pinned.is_empty() {
        groups.insert(0, (GroupKind::Pinned, pinned));
    }
    groups
        .into_iter()
        .map(|(kind, members)| listing.group(kind, &members, chats))
        .collect()
}

/// The folder of a cloud session: the one open here whose repository it works in, if any.
/// `repositories` are the folders, owners and names of those of the project.
pub(super) fn cloud_folder(
    session: &CloudSession,
    repositories: &[(PathBuf, (String, String))],
    roots: &[PathBuf],
) -> Folder {
    let Some((owner, name)) = &session.repository else {
        return Folder::Unknown;
    };
    let here = repositories.iter().find(|(_, (own_owner, own_name))| {
        own_owner.eq_ignore_ascii_case(owner) && own_name.eq_ignore_ascii_case(name)
    });
    let Some((directory, _)) = here else {
        return Folder::Repository(format!("{owner}/{name}"));
    };
    let is_same = |root: &&PathBuf| root.starts_with(directory) || directory.starts_with(root);
    let root: &Path = roots.iter().find(is_same).unwrap_or(directory);
    Folder::Path(root.to_path_buf())
}

/// Adds a choice to `menu` that changes how chats are listed.
fn choice(
    menu: ContextMenu,
    store: &Entity<AgentStore>,
    label: SharedString,
    chosen: bool,
    change: impl Fn(&mut ChatListPrefs) + 'static,
) -> ContextMenu {
    let store = store.clone();
    menu.toggleable_entry(label, chosen, IconPosition::Start, None, move |_, cx| {
        store.update(cx, |store, cx| store.update_list_prefs(&change, cx))
    })
}

/// Adds a submenu to `menu`, whose `build` is given how chats are listed at that moment.
fn choices(
    menu: ContextMenu,
    store: &Entity<AgentStore>,
    label: SharedString,
    build: impl Fn(ContextMenu, &Entity<AgentStore>, &ChatListPrefs) -> ContextMenu + 'static,
) -> ContextMenu {
    let store = store.clone();
    menu.submenu(label, move |menu, _, cx| {
        let prefs = store.read(cx).list_prefs().clone();
        build(menu, &store, &prefs)
    })
}

/// Which chats are listed and how, for the list's options button and a right click beside the
/// chats.
pub(super) fn build_list_menu(
    store: Entity<AgentStore>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ContextMenu> {
    let agents = AgentChatSettings::get_global(cx).agents().to_vec();
    // The system's own menus close at every choice, and several can be made under Show.
    ContextMenu::build(window, cx, move |menu, _, cx| {
        let mut menu = choices(menu.custom_drawn(), &store, t!("Status"), |menu, store, prefs| {
            [
                (t!("All"), ChatStatusFilter::All),
                (t!("Working"), ChatStatusFilter::Working),
                (t!("Needs input"), ChatStatusFilter::NeedsInput),
                (t!("Archived"), ChatStatusFilter::Archived),
            ]
            .into_iter()
            .fold(menu, |menu, (label, status)| {
                let chosen = prefs.status_filter == status;
                choice(menu, store, label, chosen, move |prefs| prefs.status_filter = status)
            })
        });
        if agents.len() > 1 {
            menu = choices(menu, &store, t!("Agent"), move |menu, store, prefs| {
                let all = prefs.agent_filter.is_none();
                let menu = choice(menu, store, t!("All Agents"), all, |prefs| {
                    prefs.agent_filter = None
                });
                agents.iter().fold(menu, |menu, &kind| {
                    let chosen = prefs.agent_filter == Some(kind);
                    choice(menu, store, kind.label().into(), chosen, move |prefs| {
                        prefs.agent_filter = Some(kind)
                    })
                })
            });
        }
        menu = choices(menu, &store, t!("Project"), |menu, store, prefs| {
            [(t!("This Project"), false), (t!("All Projects"), true)]
                .into_iter()
                .fold(menu, |menu, (label, all_projects)| {
                    let chosen = prefs.all_projects == all_projects;
                    choice(menu, store, label, chosen, move |prefs| {
                        prefs.all_projects = all_projects
                    })
                })
        })
        .separator();
        menu = choices(menu, &store, t!("Group by"), |menu, store, prefs| {
            let group = |menu, label, group_by| {
                choice(menu, store, label, prefs.group_by == group_by, move |prefs| {
                    prefs.group_by = group_by
                })
            };
            let menu = group(menu, t!("Date"), ChatGrouping::Date);
            let menu = group(menu, t!("Status"), ChatGrouping::Status);
            let menu = group(menu, t!("Folder"), ChatGrouping::Folder);
            let menu = group(menu, t!("Environment"), ChatGrouping::Environment);
            group(menu.separator(), t!("None"), ChatGrouping::None)
        });
        menu = choices(menu, &store, t!("Sort by"), |menu, store, prefs| {
            let menu = [
                (t!("Last updated"), ChatSort::Updated),
                (t!("Date created"), ChatSort::Created),
                (t!("Name"), ChatSort::Name),
            ]
            .into_iter()
            .fold(menu, |menu, (label, sort)| {
                choice(menu, store, label, prefs.sort == sort, move |prefs| prefs.sort = sort)
            });
            [(t!("Descending"), false), (t!("Ascending"), true)]
                .into_iter()
                .fold(menu.separator(), |menu, (label, ascending)| {
                    let chosen = prefs.ascending == ascending;
                    choice(menu, store, label, chosen, move |prefs| prefs.ascending = ascending)
                })
        });
        menu = choices(menu, &store, t!("Last activity"), |menu, store, prefs| {
            [
                (t!("1d"), ChatActivity::OneDay),
                (t!("2d"), ChatActivity::TwoDays),
                (t!("3d"), ChatActivity::ThreeDays),
                (t!("7d"), ChatActivity::SevenDays),
                (t!("30d"), ChatActivity::ThirtyDays),
                (t!("All"), ChatActivity::All),
            ]
            .into_iter()
            .fold(menu, |menu, (label, activity)| {
                let chosen = prefs.last_activity == activity;
                choice(menu, store, label, chosen, move |prefs| prefs.last_activity = activity)
            })
        });
        menu = choices(menu, &store, t!("Show"), |menu, store, prefs| {
            let menu = menu.keep_open_on_confirm(true);
            let menu = choice(menu, store, t!("Metadata"), !prefs.compact_rows, |prefs| {
                prefs.compact_rows = !prefs.compact_rows
            })
            .separator();
            let menu = choice(menu, store, t!("Schedule"), prefs.show_scheduled, |prefs| {
                prefs.show_scheduled = !prefs.show_scheduled
            });
            let menu = choice(menu, store, t!("Empty Groups"), prefs.show_empty_groups, |prefs| {
                prefs.show_empty_groups = !prefs.show_empty_groups
            });
            choice(menu, store, t!("Lists in Full"), !prefs.shorten_lists, |prefs| {
                prefs.shorten_lists = !prefs.shorten_lists
            })
        })
        .separator();
        let view = |menu: ContextMenu, label, status| {
            let store = store.clone();
            menu.entry(label, None, move |_, cx| {
                store.update(cx, |store, cx| {
                    store.update_list_prefs(
                        |prefs| {
                            prefs.clear_filters();
                            prefs.status_filter = status;
                        },
                        cx,
                    )
                })
            })
        };
        let menu = view(menu, t!("View All"), ChatStatusFilter::All);
        let menu = view(menu, t!("View Archived"), ChatStatusFilter::Archived);
        super::elsewhere_choices(menu.separator(), store, cx)
    })
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::AgentKind;
    use agent_harness::SessionProcess;
    use chrono::FixedOffset;

    const DAY: i64 = 24 * 60 * 60;
    /// 2026-12-31 10:00 in Hanoi.
    const NOW: i64 = 1_798_686_000;

    fn session(id: &str, project: &str) -> SessionSummary {
        SessionSummary {
            id: id.to_string(),
            kind: AgentKind::Claude,
            title: SharedString::from(id.to_string()),
            created_at: NOW,
            updated_at: NOW,
            working: false,
            needs_input: false,
            pinned: false,
            parent_id: None,
            side_chat: false,
            outcome: None,
            unseen: false,
            project_root: PathBuf::from(project),
            branch: None,
            worktree: None,
            native_session_id: None,
            workflow: false,
            scheduled: false,
            archived: false,
            busy: false,
            has_agent: false,
            in_terminal: false,
            web_id: None,
        }
    }

    fn own(id: &str) -> ListedChat {
        ListedChat::own(session(id, "/a"))
    }

    fn updated(id: &str, updated_at: i64) -> ListedChat {
        ListedChat::own(SessionSummary {
            updated_at,
            ..session(id, "/a")
        })
    }

    fn outside(id: &str, state: RunningState) -> ListedChat {
        ListedChat {
            source: Source::Outside(RunningSession {
                id: id.into(),
                agent: AgentKind::Claude.harness_id(),
                title: id.into(),
                cwd: "/a".into(),
                state,
                process: SessionProcess::Foreground(1),
                started_at: NOW - 3 * DAY,
                web_id: None,
            }),
            folder: Folder::Path("/a".into()),
        }
    }

    fn cloud(id: &str, repository: Option<(&str, &str)>) -> CloudSession {
        CloudSession {
            id: id.into(),
            title: id.into(),
            state: RunningState::Idle,
            is_remote_control: false,
            is_connected: false,
            repository: repository.map(|(owner, name)| (owner.into(), name.into())),
            branch: None,
            detail: None,
            archived: false,
            updated_at: NOW - DAY,
        }
    }

    #[derive(Default)]
    struct Given<'a> {
        searching: bool,
        active_id: Option<&'a str>,
        in_full: HashSet<String>,
    }

    fn layout<'a>(
        chats: &'a mut [ListedChat],
        prefs: &ChatListPrefs,
        given: Given,
    ) -> Vec<ListGroup<'a>> {
        sort_chats(chats, prefs, NOW);
        let hanoi = FixedOffset::east_opt(7 * 60 * 60).unwrap();
        layout_list(
            chats,
            &Listing {
                prefs,
                searching: given.searching,
                active_id: given.active_id,
                in_full: &given.in_full,
                now: hanoi.timestamp_opt(NOW, 0).unwrap(),
                roots: &["/a".into(), "/empty".into()],
                environments: &[Environment::Local, Environment::Worktree],
            },
        )
    }

    fn ids(group: &ListGroup) -> Vec<String> {
        group.rows.iter().map(|row| row.chat.id().to_string()).collect()
    }

    fn named(groups: &[ListGroup]) -> Vec<(GroupKind, Vec<String>)> {
        groups.iter().map(|group| (group.kind.clone(), ids(group))).collect()
    }

    fn grouped_by(group_by: ChatGrouping) -> ChatListPrefs {
        ChatListPrefs {
            group_by,
            ..ChatListPrefs::default()
        }
    }

    #[test]
    fn a_collapsed_group_keeps_chats_that_need_attention() {
        let mut chats = vec![
            ListedChat::own(SessionSummary {
                working: true,
                ..session("working", "/a")
            }),
            own("idle"),
            ListedChat::own(SessionSummary {
                needs_input: true,
                ..session("waiting", "/a")
            }),
            ListedChat::own(SessionSummary {
                unseen: true,
                ..session("unseen", "/a")
            }),
            outside("outside", RunningState::Working),
        ];
        let prefs = ChatListPrefs {
            collapsed_sections: vec![GroupKind::Chats.key(), "outside".into()],
            // Only a search opens groups, not this filter, which stays set.
            last_activity: ChatActivity::SevenDays,
            ..ChatListPrefs::default()
        };
        let groups = layout(&mut chats, &prefs, Given::default());
        let [own, elsewhere] = groups.as_slice() else {
            panic!("expected two groups");
        };
        assert_eq!(own.kind, GroupKind::Chats);
        assert!(own.collapsed);
        assert_eq!(own.total, 4);
        assert_eq!(ids(own), ["working", "waiting", "unseen"]);
        assert_eq!(elsewhere.kind, GroupKind::Environment(Environment::Outside));
        assert!(elsewhere.rows.is_empty());

        let given = Given {
            searching: true,
            ..Given::default()
        };
        let groups = layout(&mut chats, &prefs, given);
        assert!(!groups[0].collapsed);
        assert_eq!(ids(&groups[0]), ["working", "idle", "waiting", "unseen"]);
        assert_eq!(ids(&groups[1]), ["outside"]);
        assert!(layout(&mut [], &prefs, Given::default()).is_empty());
    }

    #[test]
    fn dates_are_days_on_the_clock_of_the_user() {
        // Midnight in Hanoi is ten hours ago.
        let chats = || {
            vec![
                updated("last month", NOW - 20 * DAY),
                updated("just after midnight", NOW - 10 * 3_600),
                updated("just before midnight", NOW - 10 * 3_600 - 1),
                updated("last year", NOW - 400 * DAY),
                updated("last week", NOW - 7 * DAY),
                outside("open", RunningState::Idle),
            ]
        };
        let mut prefs = grouped_by(ChatGrouping::Date);
        let expected = [
            (DateGroup::Today, vec!["open", "just after midnight"]),
            (DateGroup::Yesterday, vec!["just before midnight"]),
            (DateGroup::Week, vec!["last week"]),
            (DateGroup::Month, vec!["last month"]),
            (DateGroup::Older, vec!["last year"]),
        ]
        .map(|(date, ids)| {
            let ids: Vec<String> = ids.into_iter().map(str::to_string).collect();
            (GroupKind::Date(date), ids)
        });
        assert_eq!(named(&layout(&mut chats(), &prefs, Given::default())), expected);

        prefs.ascending = true;
        let mut reversed = expected.to_vec();
        reversed.reverse();
        for (_, ids) in &mut reversed {
            ids.reverse();
        }
        assert_eq!(named(&layout(&mut chats(), &prefs, Given::default())), reversed);

        prefs.sort = ChatSort::Created;
        let groups = layout(&mut chats()[..1], &prefs, Given::default()).len();
        assert_eq!(groups, 1);
        let mut chats = chats();
        let groups = named(&layout(&mut chats, &prefs, Given::default()));
        assert_eq!(groups[0], (GroupKind::Date(DateGroup::Week), vec!["open".into()]));
        assert_eq!(groups[1].0, GroupKind::Date(DateGroup::Today), "all others were made now");
    }

    #[test]
    fn chats_are_grouped_by_what_they_do_and_where() {
        let mut chats = vec![
            ListedChat::own(SessionSummary {
                worktree: Some("/w".into()),
                ..session("worktree", "/b")
            }),
            own("local"),
            outside("outside", RunningState::Waiting { on: None }),
            ListedChat {
                folder: Folder::Unknown,
                source: Source::Cloud(cloud("web", None)),
            },
            ListedChat::own(SessionSummary {
                pinned: true,
                ..session("pinned", "/a")
            }),
        ];
        let kinds = |group_by, chats: &mut [ListedChat]| {
            let groups = layout(chats, &grouped_by(group_by), Given::default());
            assert_eq!(groups[0].kind, GroupKind::Pinned);
            named(&groups[1..])
        };
        let group = |kind, ids: &[&str]| (kind, ids.iter().map(|id| id.to_string()).collect());
        assert_eq!(
            kinds(ChatGrouping::Status, &mut chats),
            [
                group(GroupKind::Status(RowStatus::Input), &["outside"]),
                group(GroupKind::Status(RowStatus::Idle), &["worktree", "local", "web"]),
            ]
        );
        assert_eq!(
            kinds(ChatGrouping::Environment, &mut chats),
            [
                group(GroupKind::Environment(Environment::Local), &["local"]),
                group(GroupKind::Environment(Environment::Worktree), &["worktree"]),
                group(GroupKind::Environment(Environment::Outside), &["outside"]),
                group(GroupKind::Environment(Environment::Web), &["web"]),
            ]
        );
        assert_eq!(
            kinds(ChatGrouping::Folder, &mut chats),
            [
                group(GroupKind::Folder(Folder::Path("/b".into())), &["worktree"]),
                group(GroupKind::Folder(Folder::Path("/a".into())), &["local", "outside"]),
                group(GroupKind::Folder(Folder::Unknown), &["web"]),
            ]
        );
    }

    #[test]
    fn names_are_sorted_in_both_directions_whatever_their_case() {
        let mut chats = vec![own("beta"), own("Alpha"), own("Gamma")];
        let mut prefs = ChatListPrefs {
            sort: ChatSort::Name,
            ..ChatListPrefs::default()
        };
        let groups = layout(&mut chats, &prefs, Given::default());
        assert_eq!(ids(&groups[0]), ["Gamma", "beta", "Alpha"]);
        prefs.ascending = true;
        let groups = layout(&mut chats, &prefs, Given::default());
        assert_eq!(ids(&groups[0]), ["Alpha", "beta", "Gamma"]);
    }

    #[test]
    fn only_quiet_chats_are_too_old_to_list() {
        let old = NOW - 8 * DAY;
        let quiet = updated("quiet", old);
        assert!(quiet.is_recent(ChatActivity::All, NOW));
        assert!(quiet.is_recent(ChatActivity::ThirtyDays, NOW));
        assert!(!quiet.is_recent(ChatActivity::SevenDays, NOW));
        let working = ListedChat::own(SessionSummary {
            working: true,
            updated_at: old,
            ..session("working", "/a")
        });
        assert!(working.is_recent(ChatActivity::OneDay, NOW));
        assert!(outside("open", RunningState::Idle).is_recent(ChatActivity::OneDay, NOW));
    }

    #[test]
    fn empty_groups_are_shown_on_request_but_not_in_a_search() {
        let mut chats = vec![own("a")];
        for (group_by, count) in [
            (ChatGrouping::None, 1),
            (ChatGrouping::Date, 5),
            (ChatGrouping::Status, 5),
            (ChatGrouping::Folder, 2),
            (ChatGrouping::Environment, 2),
        ] {
            let mut prefs = grouped_by(group_by);
            assert_eq!(layout(&mut chats, &prefs, Given::default()).len(), 1);
            prefs.show_empty_groups = true;
            assert_eq!(layout(&mut chats, &prefs, Given::default()).len(), count);
            let given = Given {
                searching: true,
                ..Given::default()
            };
            assert_eq!(layout(&mut chats, &prefs, given).len(), 1);
        }
    }

    #[test]
    fn a_short_list_keeps_the_open_chat_and_those_in_use() {
        let mut chats: Vec<ListedChat> =
            (0..15).map(|number| updated(&number.to_string(), NOW - number)).collect();
        chats.push(ListedChat::own(SessionSummary {
            working: true,
            updated_at: NOW - 100,
            ..session("working", "/a")
        }));
        let mut prefs = ChatListPrefs::default();
        let groups = layout(&mut chats, &prefs, Given::default());
        assert_eq!((groups[0].rows.len(), groups[0].hidden), (16, None));

        prefs.shorten_lists = true;
        let given = Given {
            active_id: Some("12"),
            ..Given::default()
        };
        let groups = layout(&mut chats, &prefs, given);
        assert_eq!(groups[0].hidden, Some(4));
        assert_eq!(ids(&groups[0])[9..], ["9", "12", "working"]);

        let given = Given {
            in_full: HashSet::from_iter([GroupKind::Chats.key()]),
            ..Given::default()
        };
        let groups = layout(&mut chats, &prefs, given);
        assert_eq!((groups[0].rows.len(), groups[0].hidden), (16, Some(0)));
    }

    #[test]
    fn a_cloud_session_is_in_the_folder_of_its_repository() {
        let repositories = [(PathBuf::from("/a"), ("Me".to_string(), "App".to_string()))];
        let roots = [PathBuf::from("/a/crate")];
        let folder = |repository| cloud_folder(&cloud("web", repository), &repositories, &roots);
        assert_eq!(folder(Some(("me", "app"))), Folder::Path("/a/crate".into()));
        assert_eq!(folder(Some(("me", "other"))), Folder::Repository("me/other".into()));
        assert_eq!(folder(None), Folder::Unknown);
    }
}
