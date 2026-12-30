//! The Claude Code sessions of the user's account that have a page on the web: those that run in
//! the cloud, and those on a computer that has Remote Control on.

use serde::Deserialize;
use serde_json::{Value, json};

use crate::{CloudSession, HarnessError, RunningState};

#[derive(Deserialize)]
struct Listed {
    id: String,
    #[serde(default)]
    title: String,
    status: Option<String>,
    environment_kind: Option<String>,
    connection_status: Option<String>,
    repository: Option<Repository>,
    branch: Option<String>,
    current_branch: Option<String>,
    updated_at: Option<String>,
    last_event_at: Option<String>,
    summary: Option<Summary>,
}

#[derive(Deserialize)]
struct Repository {
    owner: String,
    name: String,
}

#[derive(Deserialize)]
struct Summary {
    status_detail: Option<String>,
    #[serde(default)]
    needs_action: Value,
}

/// What the user is asked to do: `None` when nothing.
fn needed(action: &Value) -> Option<RunningState> {
    match action {
        Value::Bool(true) => Some(RunningState::Waiting { on: None }),
        Value::String(text) if !text.is_empty() => Some(RunningState::Waiting {
            on: Some(text.clone()),
        }),
        _ => None,
    }
}

impl Listed {
    fn into_session(self) -> Option<CloudSession> {
        web_url(&self.id)?;
        let archived = self.status.as_deref() == Some("archived");
        let waiting = self
            .summary
            .as_ref()
            .and_then(|summary| needed(&summary.needs_action));
        let state = match (self.status.as_deref(), waiting) {
            (Some("archived"), _) => RunningState::Idle,
            (_, Some(waiting)) => waiting,
            (Some("running"), None) => RunningState::Working,
            _ => RunningState::Idle,
        };
        let updated_at = self
            .last_event_at
            .or(self.updated_at)
            .and_then(|time| chrono::DateTime::parse_from_rfc3339(&time).ok())
            .map_or(0, |time| time.timestamp());
        Some(CloudSession {
            id: self.id,
            title: self.title,
            state,
            is_remote_control: self.environment_kind.as_deref() == Some("bridge"),
            // An archived one keeps the status it had, though nothing runs it any more.
            is_connected: !archived && self.connection_status.as_deref() == Some("connected"),
            repository: self
                .repository
                .map(|repository| (repository.owner, repository.name)),
            branch: self.current_branch.or(self.branch),
            detail: self.summary.and_then(|summary| summary.status_detail),
            archived,
            updated_at,
        })
    }
}

pub(crate) fn list_request() -> Value {
    json!({ "subtype": "list_cloud_sessions" })
}

pub(crate) fn archive_request(id: &str, archived: bool) -> Value {
    json!({
        "subtype": "update_cloud_session",
        "session_id": id,
        "action": if archived { "archive" } else { "unarchive" },
    })
}

/// What the service said in `response`, or why it did not do what it was asked to.
pub(crate) fn answer(response: &Value) -> Result<&Value, HarnessError> {
    let answer = response.get("response").unwrap_or(&Value::Null);
    match answer.get("status").and_then(Value::as_str) {
        Some("refused" | "unavailable") | None => Err(HarnessError::Protocol(
            answer
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Claude Code said nothing about its cloud sessions")
                .into(),
        )),
        Some(_) => Ok(answer),
    }
}

pub(crate) fn parse(response: &Value) -> Result<Vec<CloudSession>, HarnessError> {
    let listed = answer(response)?
        .get("sessions")
        .and_then(Value::as_array)
        .ok_or_else(|| HarnessError::Protocol("Claude Code listed no cloud sessions".into()))?;
    Ok(listed
        .iter()
        .filter_map(|entry| Listed::deserialize(entry).ok()?.into_session())
        .collect())
}

/// The page of session `id` on the web; `None` for what is not the id of one.
pub fn web_url(id: &str) -> Option<String> {
    let number = id.strip_prefix("session_")?;
    let is_id = !number.is_empty() && number.chars().all(|c| c.is_ascii_alphanumeric());
    is_id.then(|| format!("https://claude.ai/code/{id}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listed_sessions_are_read_with_what_they_do() {
        let response = json!({"subtype": "success", "response": {"status": "ok", "sessions": [
            {"id": "session_1", "title": "Fix the login", "status": "running",
             "environment_kind": "anthropic_cloud", "repository": {"owner": "me", "name": "app"},
             "branch": "main", "current_branch": "fix", "updated_at": "2026-12-29T07:49:02.837Z",
             "summary": {"status_category": "completed", "status_detail": "Done"}},
            {"id": "session_2", "title": "At home", "status": "idle", "environment_kind": "bridge",
             "connection_status": "connected", "summary": {"needs_action": "Pick a color"}},
            {"id": "session_3", "status": "archived", "environment_kind": "bridge",
             "connection_status": "connected",
             "summary": {"needs_action": true}},
            {"id": "../elsewhere", "status": "idle"},
            {"title": "no id"},
        ]}});
        let sessions = parse(&response).unwrap();
        assert_eq!(sessions.len(), 3);
        assert_eq!(
            sessions[0],
            CloudSession {
                id: "session_1".into(),
                title: "Fix the login".into(),
                state: RunningState::Working,
                is_remote_control: false,
                is_connected: false,
                repository: Some(("me".into(), "app".into())),
                branch: Some("fix".into()),
                detail: Some("Done".into()),
                archived: false,
                updated_at: 1_798_530_542,
            }
        );
        let on = Some("Pick a color".to_string());
        assert_eq!(sessions[1].state, RunningState::Waiting { on });
        assert!(sessions[1].is_remote_control && sessions[1].is_connected);
        assert!(sessions[2].archived && !sessions[2].is_connected);
        assert_eq!(sessions[2].state, RunningState::Idle);
    }

    #[test]
    fn what_the_service_refuses_is_an_error() {
        for status in ["refused", "unavailable"] {
            let response = json!({"response": {"status": status, "message": "Nothing changed."}});
            let error = answer(&response).unwrap_err();
            assert!(error.to_string().contains("Nothing changed."), "{error}");
            assert!(parse(&response).is_err());
        }
        assert!(answer(&json!({"subtype": "success"})).is_err());
        assert!(answer(&json!({"response": {"status": "ok"}})).is_ok());
    }

    #[test]
    fn only_the_id_of_a_session_has_a_page() {
        assert_eq!(
            web_url("session_01Ab").as_deref(),
            Some("https://claude.ai/code/session_01Ab")
        );
        for id in ["", "session_", "session_1/../x", "session_1?x", "01Ab", "--help"] {
            assert_eq!(web_url(id), None, "{id}");
        }
    }
}
