//! What fills the context window of a Claude Code session, as its `/context` command counts it.

use serde::Deserialize;
use serde_json::{Value, json};

use crate::{ContextBreakdown, ContextItem, ContextPart, ContextPartKind, HarnessError};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Usage {
    categories: Vec<Category>,
    total_tokens: u64,
    max_tokens: u64,
    #[serde(default)]
    memory_files: Vec<MemoryFile>,
    #[serde(default)]
    mcp_tools: Vec<McpTool>,
    skills: Option<Skills>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Category {
    id: Option<String>,
    name: String,
    tokens: u64,
    kind: Option<String>,
    #[serde(default)]
    is_deferred: bool,
}

#[derive(Deserialize)]
struct MemoryFile {
    path: String,
    tokens: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct McpTool {
    name: String,
    server_name: String,
    tokens: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Skills {
    #[serde(default)]
    skill_frontmatter: Vec<Skill>,
}

#[derive(Deserialize)]
struct Skill {
    name: String,
    tokens: u64,
}

impl Category {
    fn into_part(self) -> ContextPart {
        // Versions that send no kind are told apart by the names they show.
        let kind = match self.kind.as_deref() {
            Some("used") => ContextPartKind::Used,
            Some("deferred") => ContextPartKind::Deferred,
            Some("buffer") => ContextPartKind::Buffer,
            Some("free") => ContextPartKind::Free,
            _ if self.is_deferred => ContextPartKind::Deferred,
            _ if self.name == "Free space" => ContextPartKind::Free,
            _ if self.name.ends_with("buffer") => ContextPartKind::Buffer,
            _ => ContextPartKind::Used,
        };
        ContextPart {
            id: self.id.unwrap_or_default(),
            name: self.name,
            kind,
            tokens: self.tokens,
        }
    }
}

fn largest_first(items: impl Iterator<Item = ContextItem>) -> Vec<ContextItem> {
    let mut items: Vec<_> = items.collect();
    items.sort_by_key(|item| std::cmp::Reverse(item.tokens));
    items
}

pub(crate) fn usage_request() -> Value {
    json!({ "subtype": "get_context_usage" })
}

pub(crate) fn servers_request() -> Value {
    json!({ "subtype": "mcp_status" })
}

/// Whether an MCP server is still being connected to: its tools are not counted until then.
pub(crate) fn is_connecting(response: &Value) -> bool {
    response
        .pointer("/response/mcpServers")
        .and_then(Value::as_array)
        .is_some_and(|servers| {
            servers
                .iter()
                .any(|server| server.get("status").and_then(Value::as_str) == Some("pending"))
        })
}

pub(crate) fn breakdown(response: &Value) -> Result<ContextBreakdown, HarnessError> {
    let usage = response.get("response").cloned().unwrap_or(Value::Null);
    let usage: Usage =
        serde_json::from_value(usage).map_err(|error| HarnessError::Protocol(error.to_string()))?;
    Ok(ContextBreakdown {
        tokens: usage.total_tokens,
        window: usage.max_tokens,
        parts: usage.categories.into_iter().map(Category::into_part).collect(),
        mcp_tools: largest_first(usage.mcp_tools.into_iter().map(|tool| {
            let prefix = format!("mcp__{}__", tool.server_name);
            let name = tool.name.strip_prefix(&prefix).unwrap_or(&tool.name);
            ContextItem {
                name: format!("{} · {name}", tool.server_name),
                tokens: tool.tokens,
            }
        })),
        skills: largest_first(
            usage
                .skills
                .into_iter()
                .flat_map(|skills| skills.skill_frontmatter)
                .map(|skill| ContextItem {
                    name: skill.name,
                    tokens: skill.tokens,
                }),
        ),
        memory_files: largest_first(usage.memory_files.into_iter().map(|file| ContextItem {
            name: file.path,
            tokens: file.tokens,
        })),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_answer_is_read_with_its_lists_largest_first() {
        let answer = json!({"subtype": "success", "response": {
            "categories": [
                {"id": "messages", "name": "Messages", "tokens": 1195, "kind": "used"},
                {"id": "mcp_tools_deferred", "name": "MCP tools (deferred)", "tokens": 224,
                    "isDeferred": true, "kind": "deferred"},
                {"name": "Autocompact buffer", "tokens": 33000},
                {"name": "Free space", "tokens": 900}
            ],
            "totalTokens": 22546, "maxTokens": 1000000, "percentage": 2,
            "memoryFiles": [{"path": "/a/CLAUDE.md", "type": "User", "tokens": 395}],
            "mcpTools": [{"name": "mcp__docs__search", "serverName": "docs", "tokens": 224}],
            "skills": {"totalSkills": 2, "skillFrontmatter": [
                {"name": "small", "tokens": 63}, {"name": "large", "tokens": 482}
            ]}
        }});
        let breakdown = breakdown(&answer).expect("an answer");
        assert_eq!((breakdown.tokens, breakdown.window), (22_546, 1_000_000));
        let kinds: Vec<_> = breakdown.parts.iter().map(|part| part.kind).collect();
        assert_eq!(
            kinds,
            [
                ContextPartKind::Used,
                ContextPartKind::Deferred,
                ContextPartKind::Buffer,
                ContextPartKind::Free
            ]
        );
        assert_eq!(breakdown.mcp_tools[0].name, "docs · search");
        assert_eq!(breakdown.skills[0].name, "large");
        assert_eq!(breakdown.memory_files.len(), 1);
    }

    #[test]
    fn an_answer_without_numbers_is_an_error() {
        assert!(super::breakdown(&json!({"subtype": "success"})).is_err());
    }

    #[test]
    fn servers_are_waited_for_only_while_they_connect() {
        let status = |status: &str| {
            json!({"response": {"mcpServers": [
                {"name": "a", "status": "failed"}, {"name": "b", "status": status}
            ]}})
        };
        assert!(is_connecting(&status("pending")));
        assert!(!is_connecting(&status("connected")));
        assert!(!is_connecting(&json!({"subtype": "error"})));
    }
}
