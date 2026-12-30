//! Turning Remote Control on and off for a running Claude Code, and what it says of it.

use crate::{RemoteControl, RemoteControlState};
use serde_json::{Value, json};

const REQUEST_PREFIX: &str = "crab-remote-control-";
const PAGE_PREFIX: &str = "https://claude.ai/";

#[derive(Default)]
pub(super) struct RemoteLink {
    /// The latest request, and whether it was to turn it on. Answers to earlier ones are stale.
    asked: Option<(String, bool)>,
    now: RemoteControl,
}

impl RemoteLink {
    /// The line that turns Remote Control on under `name`, or off without one.
    pub fn request_line(&mut self, name: Option<&str>) -> String {
        let id = format!("{REQUEST_PREFIX}{}", uuid::Uuid::new_v4());
        let mut request = json!({ "subtype": "remote_control", "enabled": name.is_some() });
        if let Some(name) = name.filter(|name| !name.is_empty()) {
            request["name"] = name.into();
        }
        if name.is_some() {
            self.now = RemoteControl {
                state: RemoteControlState::Connecting,
                url: None,
                problem: None,
            };
        }
        self.asked = Some((id.clone(), name.is_some()));
        json!({ "type": "control_request", "request_id": id, "request": request }).to_string()
    }

    /// Whether messages may come from elsewhere.
    pub fn is_on(&self) -> bool {
        matches!(
            self.now.state,
            RemoteControlState::Connecting | RemoteControlState::Connected
        )
    }

    /// How Remote Control is after `line`, or `None` when the line is about something else.
    pub fn read(&mut self, line: &str) -> Option<RemoteControl> {
        if !line.contains(REQUEST_PREFIX) && !line.contains("\"bridge_state\"") {
            return None;
        }
        let frame: Value = serde_json::from_str(line).ok()?;
        let text = |value: &Value, key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
        match text(&frame, "type")?.as_str() {
            "control_response" => {
                let response = frame.get("response")?;
                let id = text(response, "request_id").filter(|id| id.starts_with(REQUEST_PREFIX))?;
                let turned_on = match &self.asked {
                    Some((asked, turned_on)) if *asked == id => *turned_on,
                    _ => return Some(self.now.clone()),
                };
                if text(response, "subtype").as_deref() == Some("error") {
                    self.now.problem = text(response, "error");
                    if turned_on {
                        self.now.state = RemoteControlState::Failed;
                    }
                } else if turned_on {
                    self.now.url = response
                        .get("response")
                        .and_then(|answer| text(answer, "session_url"))
                        .filter(|url| url.starts_with(PAGE_PREFIX));
                } else {
                    self.now = RemoteControl::default();
                }
            }
            "system" if text(&frame, "subtype").as_deref() == Some("bridge_state") => {
                if matches!(self.asked, Some((_, true))) {
                    self.now.state = match text(&frame, "state").as_deref() {
                        Some("connected") => RemoteControlState::Connected,
                        Some("failed") => RemoteControlState::Failed,
                        _ => RemoteControlState::Connecting,
                    };
                    self.now.problem = text(&frame, "detail");
                }
            }
            _ => return None,
        }
        Some(self.now.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(request: &str, answer: Value) -> String {
        let request: Value = serde_json::from_str(request).expect("a request");
        let mut response = answer;
        response["request_id"] = request["request_id"].clone();
        json!({ "type": "control_response", "response": response }).to_string()
    }

    fn bridge(state: &str, detail: Option<&str>) -> String {
        json!({ "type": "system", "subtype": "bridge_state", "state": state, "detail": detail })
            .to_string()
    }

    #[test]
    fn it_is_connected_only_once_claude_says_so() {
        let mut link = RemoteLink::default();
        assert!(!link.is_on());
        assert_eq!(link.read(r#"{"type":"assistant","text":"\"bridge_state\""}"#), None);

        let on = link.request_line(Some("My chat"));
        let request: Value = serde_json::from_str(&on).expect("a request");
        assert_eq!(
            request["request"],
            json!({ "subtype": "remote_control", "enabled": true, "name": "My chat" })
        );
        let page = "https://claude.ai/code/session_1";
        let turned_on = link
            .read(&answer(&on, json!({ "subtype": "success", "response": { "session_url": page } })))
            .expect("an answer");
        assert_eq!(turned_on.state, RemoteControlState::Connecting);
        assert_eq!(turned_on.url.as_deref(), Some(page));
        let state = |link: &mut RemoteLink, name| link.read(&bridge(name, None)).expect("a state");
        assert_eq!(state(&mut link, "connected").state, RemoteControlState::Connected);
        assert_eq!(state(&mut link, "something new").state, RemoteControlState::Connecting);
        assert_eq!(state(&mut link, "connected").url.as_deref(), Some(page));

        let off = link.request_line(None);
        assert!(off.contains(r#""enabled":false"#));
        let turned_off = link.read(&answer(&off, json!({ "subtype": "success" })));
        assert_eq!(turned_off, Some(RemoteControl::default()));
        assert_eq!(state(&mut link, "connected").state, RemoteControlState::Off);
    }

    #[test]
    fn problems_are_told_and_stale_answers_are_not_heeded() {
        let mut link = RemoteLink::default();
        let first = link.request_line(Some(""));
        assert!(!first.contains("name"));
        let off = link.request_line(None);
        link.read(&answer(&off, json!({ "subtype": "success" })));
        let stale = json!({ "subtype": "success", "response": { "session_url": "https://claude.ai/x" } });
        assert_eq!(link.read(&answer(&first, stale)), Some(RemoteControl::default()));

        let refused = link.request_line(Some("x"));
        let refusal = json!({ "subtype": "error", "error": "your organization's policy" });
        let now = link.read(&answer(&refused, refusal)).expect("an answer");
        assert_eq!(now.state, RemoteControlState::Failed);
        assert_eq!(now.problem.as_deref(), Some("your organization's policy"));
        assert!(!link.is_on());

        let elsewhere = link.request_line(Some("x"));
        let page = json!({ "subtype": "success", "response": { "session_url": "https://evil.example" } });
        assert_eq!(link.read(&answer(&elsewhere, page)).and_then(|now| now.url), None);
        let ended = link.read(&bridge("failed", Some("ended from another device")));
        assert_eq!(
            ended.and_then(|now| now.problem).as_deref(),
            Some("ended from another device")
        );
    }
}
