use agent_harness::SlashCommand;
use i18n::{SharedString, t};
use std::ops::Range;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CommandToken {
    pub range: Range<usize>,
    pub query: String,
}

fn is_name_char(character: char) -> bool {
    character.is_alphanumeric() || matches!(character, '-' | '_' | ':' | '.')
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TokenKind {
    Command,
    Mention,
    Skill,
}

impl TokenKind {
    fn prefix(self) -> char {
        match self {
            TokenKind::Command => '/',
            TokenKind::Mention => '@',
            TokenKind::Skill => '$',
        }
    }

    fn accepts(self, character: char) -> bool {
        match self {
            TokenKind::Mention => !character.is_whitespace() && !matches!(character, '@' | '`'),
            TokenKind::Command | TokenKind::Skill => is_name_char(character),
        }
    }
}

#[cfg(test)]
pub(crate) fn command_token(text: &str, cursor: usize) -> Option<CommandToken> {
    token_of_kind(text, cursor, TokenKind::Command)
}

pub(crate) fn completion_token(text: &str, cursor: usize) -> Option<(TokenKind, CommandToken)> {
    [TokenKind::Command, TokenKind::Mention, TokenKind::Skill]
        .into_iter()
        .find_map(|kind| token_of_kind(text, cursor, kind).map(|token| (kind, token)))
}

fn token_of_kind(text: &str, cursor: usize, kind: TokenKind) -> Option<CommandToken> {
    if cursor > text.len() || !text.is_char_boundary(cursor) {
        return None;
    }
    let start = text[..cursor]
        .char_indices()
        .rev()
        .find(|(_, character)| {
            character.is_whitespace() || matches!(character, '(' | '[' | '{' | '>')
        })
        .map_or(0, |(index, character)| index + character.len_utf8());
    let query = text[start..cursor].strip_prefix(kind.prefix())?;
    if !query.chars().all(|character| kind.accepts(character))
        || (kind == TokenKind::Skill && query.starts_with(|character: char| character.is_numeric()))
    {
        return None;
    }
    let end = text[start + 1..]
        .char_indices()
        .find(|(_, character)| !kind.accepts(*character))
        .map_or(text.len(), |(offset, _)| start + 1 + offset);
    // A slash right after the name means a path like /usr/bin.
    if kind == TokenKind::Command && text[end..].starts_with('/') {
        return None;
    }
    Some(CommandToken {
        range: start..end,
        query: query.to_string(),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AppCommand {
    Model,
    New,
    Resume,
    Settings,
    Diff,
    Files,
    Terminal,
    Stop,
    Notes,
    SideQuestion,
    Permissions,
    Context,
    Usage,
    Tasks,
    Copy,
    Rename,
    Branch,
    RemoteControl,
    Plan,
    Rewind,
    Memory,
}

impl AppCommand {
    const ALL: [AppCommand; 21] = [
        AppCommand::Model,
        AppCommand::New,
        AppCommand::Resume,
        AppCommand::Settings,
        AppCommand::Diff,
        AppCommand::Files,
        AppCommand::Terminal,
        AppCommand::Stop,
        AppCommand::Notes,
        AppCommand::SideQuestion,
        AppCommand::Permissions,
        AppCommand::Context,
        AppCommand::Usage,
        AppCommand::Tasks,
        AppCommand::Copy,
        AppCommand::Rename,
        AppCommand::Branch,
        AppCommand::RemoteControl,
        AppCommand::Plan,
        AppCommand::Rewind,
        AppCommand::Memory,
    ];

    /// Stands in for a command of Claude Code that only works in its own app.
    pub fn is_claudes(self) -> bool {
        matches!(
            self,
            AppCommand::SideQuestion
                | AppCommand::Permissions
                | AppCommand::Context
                | AppCommand::Usage
                | AppCommand::Tasks
                | AppCommand::Copy
                | AppCommand::Rename
                | AppCommand::Branch
                | AppCommand::RemoteControl
                | AppCommand::Plan
                | AppCommand::Rewind
                | AppCommand::Memory
        )
    }

    fn name(self) -> &'static str {
        match self {
            AppCommand::Model => "model",
            AppCommand::New => "new",
            AppCommand::Resume => "resume",
            AppCommand::Settings => "settings",
            AppCommand::Diff => "diff",
            AppCommand::Files => "files",
            AppCommand::Terminal => "terminal",
            AppCommand::Stop => "stop",
            AppCommand::Notes => "notes",
            AppCommand::SideQuestion => "btw",
            AppCommand::Permissions => "permissions",
            AppCommand::Context => "context",
            AppCommand::Usage => "usage",
            AppCommand::Tasks => "tasks",
            AppCommand::Copy => "copy",
            AppCommand::Rename => "rename",
            AppCommand::Branch => "branch",
            AppCommand::RemoteControl => "remote-control",
            AppCommand::Plan => "plan",
            AppCommand::Rewind => "rewind",
            AppCommand::Memory => "memory",
        }
    }

    fn description(self) -> SharedString {
        match self {
            AppCommand::Model => t!("Crab: choose model and reasoning"),
            AppCommand::New => t!("Crab: start a new chat"),
            AppCommand::Resume => t!("Crab: open chat history"),
            AppCommand::Settings => t!("Crab: open settings"),
            AppCommand::Diff => t!("Crab: open changes"),
            AppCommand::Files => t!("Crab: open project files"),
            AppCommand::Terminal => t!("Crab: open a terminal"),
            AppCommand::Stop => t!("Crab: stop the agent"),
            AppCommand::Notes => t!("Crab: add my open notes on the code to the message"),
            AppCommand::SideQuestion => {
                t!("Crab: ask a side question, also while the agent works, without adding it to the chat")
            }
            AppCommand::Permissions => t!("Crab: choose what the agent may do"),
            AppCommand::Context => t!("Crab: show what fills the context window"),
            AppCommand::Usage => t!("Crab: show how much of your plan is used"),
            AppCommand::Tasks => t!("Crab: show what runs in the background"),
            AppCommand::Copy => t!("Crab: copy the last reply"),
            AppCommand::Rename => t!("Crab: rename this chat"),
            AppCommand::Branch => t!("Crab: go on in a copy of this chat"),
            AppCommand::RemoteControl => {
                t!("Crab: go on with this chat on claude.ai or in the Claude app too")
            }
            AppCommand::Plan => t!("Crab: have Claude plan first, and work once you approve"),
            AppCommand::Rewind => t!("Crab: go back to before a message, with the files too"),
            AppCommand::Memory => t!("Crab: open what Claude reads at the start of every chat"),
        }
    }

    /// Dispatched by name so this crate needn't depend on every panel crate.
    pub fn action_name(self) -> Option<&'static str> {
        match self {
            AppCommand::Settings => Some("crab::OpenSettings"),
            AppCommand::Diff => Some("git_panel::ToggleFocus"),
            AppCommand::Files => Some("project_panel::ToggleFocus"),
            AppCommand::Terminal => Some("terminal_panel::ToggleFocus"),
            AppCommand::Model
            | AppCommand::New
            | AppCommand::Resume
            | AppCommand::Stop
            | AppCommand::Notes
            | AppCommand::SideQuestion
            | AppCommand::Permissions
            | AppCommand::Context
            | AppCommand::Usage
            | AppCommand::Tasks
            | AppCommand::Copy
            | AppCommand::Rename
            | AppCommand::Branch
            | AppCommand::RemoteControl
            | AppCommand::Plan
            | AppCommand::Rewind
            | AppCommand::Memory => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum CommandTarget {
    Agent,
    App(AppCommand),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CommandItem {
    pub name: String,
    pub detail: String,
    pub target: CommandTarget,
    pub is_skill: bool,
}

pub(crate) fn command_items(agent_commands: &[SlashCommand]) -> Vec<CommandItem> {
    let mut items: Vec<CommandItem> = agent_commands
        .iter()
        .map(|command| CommandItem {
            name: command.name.clone(),
            detail: match (command.description.is_empty(), &command.input_hint) {
                (_, None) => command.description.clone(),
                (true, Some(hint)) => format!("<{hint}>"),
                (false, Some(hint)) => format!("{} · <{hint}>", command.description),
            },
            target: CommandTarget::Agent,
            is_skill: command.is_skill,
        })
        .collect();
    for command in AppCommand::ALL {
        let mut name = command.name().to_string();
        while items.iter().any(|item| item.name == name) {
            name = format!("crab:{name}");
        }
        items.push(CommandItem {
            name,
            detail: command.description().to_string(),
            target: CommandTarget::App(command),
            is_skill: false,
        });
    }
    items
}

pub(crate) fn filter_commands(query: &str, items: Vec<CommandItem>) -> Vec<CommandItem> {
    let query = query.to_lowercase();
    let mut ranked: Vec<(usize, usize, CommandItem)> = items
        .into_iter()
        .enumerate()
        .filter_map(|(index, item)| {
            let name = item.name.to_lowercase();
            let rank = if name.starts_with(&query) {
                0
            } else if name.contains(&query) {
                1
            } else {
                return None;
            };
            Some((rank, index, item))
        })
        .collect();
    ranked.sort_by_key(|(rank, index, _)| (*rank, *index));
    ranked.into_iter().map(|(_, _, item)| item).collect()
}

pub(crate) fn app_command_for_text(text: &str, items: &[CommandItem]) -> Option<AppCommand> {
    let name = text.trim().strip_prefix('/')?;
    items.iter().find_map(|item| match item.target {
        CommandTarget::App(command) if item.name == name => Some(command),
        _ => None,
    })
}

/// What `text` asks beside the chat; empty when only the command is there.
pub(crate) fn side_question_in<'a>(text: &'a str, items: &[CommandItem]) -> Option<&'a str> {
    let (name, question) = agent_harness::leading_command(text)?;
    items
        .iter()
        .any(|item| {
            item.target == CommandTarget::App(AppCommand::SideQuestion) && item.name == name
        })
        .then_some(question)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(text: &str) -> Option<(Range<usize>, String)> {
        command_token(text, text.len()).map(|token| (token.range, token.query))
    }

    #[test]
    fn tokens_start_at_word_boundaries() {
        assert_eq!(token("/"), Some((0..1, String::new())));
        assert_eq!(token("/rev"), Some((0..4, "rev".into())));
        assert_eq!(token("please /rev"), Some((7..11, "rev".into())));
        assert_eq!(token("(/rev"), Some((1..5, "rev".into())));
        assert_eq!(token("a/rev"), None);
        assert_eq!(token("/rev iew"), None);
        assert_eq!(token("/usr/bin"), None);
        assert_eq!(token("/a+b"), None);
    }

    #[test]
    fn mentions_and_skills_have_their_own_rules() {
        let kind = |text: &str| completion_token(text, text.len()).map(|(kind, token)| (kind, token.query));
        assert_eq!(kind("see @src/ma"), Some((TokenKind::Mention, "src/ma".into())));
        assert_eq!(kind("mail me@example.com"), None);
        assert_eq!(kind("use $review"), Some((TokenKind::Skill, "review".into())));
        assert_eq!(kind("costs $5"), None);
        assert_eq!(kind("/comp"), Some((TokenKind::Command, "comp".into())));
    }

    #[test]
    fn token_covers_the_whole_name_around_the_cursor() {
        let text = "/review now";
        assert_eq!(
            command_token(text, 3),
            Some(CommandToken {
                range: 0..7,
                query: "re".into()
            })
        );
        assert_eq!(command_token("/usr/bin", 4), None);
        assert_eq!(command_token("é/x", 1), None);
    }

    fn agent(name: &str) -> SlashCommand {
        SlashCommand {
            name: name.into(),
            description: String::new(),
            input_hint: None,
            is_skill: false,
        }
    }

    #[test]
    fn crab_commands_step_aside_for_agent_commands() {
        let items = command_items(&[agent("review"), agent("model")]);
        let names: Vec<&str> = items.iter().map(|item| item.name.as_str()).collect();
        assert_eq!(&names[..3], ["review", "model", "crab:model"]);
        assert_eq!(
            app_command_for_text(" /crab:model ", &items),
            Some(AppCommand::Model)
        );
        assert_eq!(app_command_for_text("/model", &items), None);
        assert_eq!(app_command_for_text("/new", &items), Some(AppCommand::New));
        assert_eq!(app_command_for_text("/new chat", &items), None);
    }

    #[test]
    fn a_side_question_is_all_that_follows_its_command() {
        let items = command_items(&[]);
        assert_eq!(side_question_in("/btw why this\nway?", &items), Some("why this\nway?"));
        assert_eq!(side_question_in("/btw", &items), Some(""));
        assert_eq!(side_question_in("/btwice", &items), None);
        assert_eq!(side_question_in("see /btw why", &items), None);

        let items = command_items(&[agent("btw")]);
        assert_eq!(side_question_in("/btw why", &items), None);
        assert_eq!(side_question_in("/crab:btw why", &items), Some("why"));
    }

    #[test]
    fn details_show_argument_hints() {
        let command = SlashCommand {
            name: "review".into(),
            description: "Review a pull request".into(),
            input_hint: Some("[pr number]".into()),
            is_skill: false,
        };
        assert_eq!(
            command_items(&[command])[0].detail,
            "Review a pull request · <[pr number]>"
        );
    }

    #[test]
    fn prefix_matches_come_first() {
        let items = command_items(&[agent("compact"), agent("pr-comments"), agent("compress")]);
        let names: Vec<String> = filter_commands("COM", items)
            .into_iter()
            .map(|item| item.name)
            .collect();
        assert_eq!(names, ["compact", "compress", "pr-comments"]);
    }
}
