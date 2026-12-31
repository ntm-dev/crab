//! Creating an issue with a GitHub account the computer already has: the one git saved for
//! github.com, or the GitHub CLI's.

use anyhow::{Context as _, Result, ensure};
use futures::{AsyncReadExt as _, AsyncWriteExt as _, future::BoxFuture};
use gpui::{BackgroundExecutor, FutureExt as _};
use http_client::{
    AsyncBody, HttpClient, HttpRequestExt as _, Method, RedirectPolicy, Request, StatusCode,
    http::HeaderValue,
};
use serde::Deserialize;
use std::{sync::Arc, time::Duration};
use url::Url;
use util::{
    ResultExt as _,
    command::{Command, Stdio, new_command},
};

pub(crate) const REPOSITORY: &str = "ntm-dev/crab";
const SEND_TIMEOUT: Duration = Duration::from_secs(30);
/// Long enough to answer the system asking whether git may read its saved password.
const ACCOUNT_TIMEOUT: Duration = Duration::from_secs(60);
/// GitHub refuses longer addresses.
const LONGEST_URL: usize = 8000;

#[derive(Clone)]
pub(crate) struct Report {
    pub(crate) title: String,
    pub(crate) steps: String,
    pub(crate) behavior: String,
    pub(crate) specs: String,
}

impl Report {
    /// The text of the issue, laid out like GitHub lays out `10_bug_report.yml`.
    pub(crate) fn body(&self) -> String {
        let steps = if self.steps.is_empty() {
            "_No response_"
        } else {
            &self.steps
        };
        format!(
            "### Reproduction steps\n\n{steps}\n\n### Current vs. Expected behavior\n\n{}\n\n### Crab version and system specs\n\n{}\n",
            self.behavior, self.specs
        )
    }

    /// GitHub's form for a new issue, filled in; without the longer answers when they do not fit.
    pub(crate) fn browser_url(&self) -> Result<Url> {
        let form = |answers: &[(&str, &str)]| {
            Url::parse_with_params(
                &format!("https://github.com/{REPOSITORY}/issues/new"),
                [
                    ("template", "10_bug_report.yml"),
                    ("title", &self.title),
                    ("environment", &self.specs),
                ]
                .iter()
                .chain(answers),
            )
        };
        let url = form(&[("steps", &self.steps), ("behavior", &self.behavior)])?;
        if url.as_str().len() <= LONGEST_URL {
            return Ok(url);
        }
        Ok(form(&[])?)
    }
}

/// What signs in to GitHub. It has no `Debug`, so it cannot end up in a log.
pub(crate) struct Token(String);

#[derive(Deserialize)]
pub(crate) struct Issue {
    pub(crate) number: u64,
    pub(crate) html_url: String,
    pub(crate) user: Account,
}

#[derive(Deserialize)]
pub(crate) struct Account {
    pub(crate) login: String,
}

pub(crate) enum Outcome {
    Created(Issue),
    /// There is no account, or none that may create an issue.
    NoAccount,
    /// GitHub would not have the issue as it is.
    Rejected(String),
    /// Nobody knows whether the issue exists now, so it must not be sent again unasked.
    Unknown(String),
}

/// Creates the issue with the first of `accounts` GitHub lets do so. The later ones are only
/// looked up when the earlier ones do not do.
pub(crate) async fn create_issue(
    report: &Report,
    accounts: Vec<BoxFuture<'static, Option<Token>>>,
    http_client: Arc<dyn HttpClient>,
) -> Outcome {
    let content = serde_json::json!({ "title": report.title, "body": report.body() }).to_string();
    for account in accounts {
        let Some(token) = account.await else {
            continue;
        };
        let Some(request) = issue_request(content.clone(), &token).log_err() else {
            continue;
        };
        let (status, answer) = match answer_to(request, http_client.as_ref()).await {
            Ok(answer) => answer,
            Err(error) => return Outcome::Unknown(format!("{error:#}")),
        };
        match status.as_u16() {
            201 => {
                return match serde_json::from_slice(&answer) {
                    Ok(issue) => Outcome::Created(issue),
                    Err(error) => Outcome::Unknown(error.to_string()),
                };
            }
            401 | 403 | 404 | 410 | 429 => {
                log::warn!("a GitHub account may not create an issue: {status}");
            }
            500.. => return Outcome::Unknown(status.to_string()),
            _ => return Outcome::Rejected(reason(status, &answer)),
        }
    }
    Outcome::NoAccount
}

fn issue_request(content: String, token: &Token) -> Result<Request<AsyncBody>> {
    let mut authorization = HeaderValue::from_str(&format!("Bearer {}", token.0))?;
    authorization.set_sensitive(true);
    Ok(Request::builder()
        .method(Method::POST)
        .uri(format!("https://api.github.com/repos/{REPOSITORY}/issues"))
        .header("Authorization", authorization)
        .header("Accept", "application/vnd.github+json")
        .header("Content-Type", "application/json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .follow_redirects(RedirectPolicy::NoFollow)
        .timeout(SEND_TIMEOUT)
        .body(content.into())?)
}

async fn answer_to(
    request: Request<AsyncBody>,
    http_client: &dyn HttpClient,
) -> Result<(StatusCode, Vec<u8>)> {
    let mut response = http_client.send(request).await?;
    let mut answer = Vec::new();
    response.body_mut().read_to_end(&mut answer).await?;
    Ok((response.status(), answer))
}

/// Why GitHub answered `status`, in its own words when it has any.
fn reason(status: StatusCode, answer: &[u8]) -> String {
    #[derive(Deserialize)]
    struct Refusal {
        message: String,
    }
    match serde_json::from_slice::<Refusal>(answer) {
        Ok(refusal) => format!("{} ({status})", refusal.message),
        Err(_) => status.to_string(),
    }
}

/// The account git signs in to github.com with, from wherever it saved it (the Keychain, the
/// Windows Credential Manager…). Git may not ask for one: the browser is the way out then.
pub(crate) async fn account_of_git(executor: BackgroundExecutor) -> Option<Token> {
    let mut command = new_command("git");
    command
        .args(["credential", "fill"])
        .env("GIT_TERMINAL_PROMPT", "0")
        // Set but empty, it keeps git from any other program that asks.
        .env("GIT_ASKPASS", "")
        .env("GCM_INTERACTIVE", "never");
    let answer = output_of(command, b"protocol=https\nhost=github.com\n\n", &executor)
        .await
        .context("git has no GitHub account")
        .log_err()?;
    password_in(&answer)
}

/// The account the GitHub CLI signed in to, if it is installed.
pub(crate) async fn account_of_github_cli(executor: BackgroundExecutor) -> Option<Token> {
    let mut command = new_command("gh");
    command.args(["auth", "token", "--hostname", "github.com"]);
    let answer = output_of(command, b"", &executor)
        .await
        .context("the GitHub CLI has no account")
        .log_err()?;
    let token = answer.trim();
    (!token.is_empty()).then(|| Token(token.to_string()))
}

fn password_in(answer: &str) -> Option<Token> {
    answer
        .lines()
        .find_map(|line| line.strip_prefix("password="))
        .filter(|password| !password.is_empty())
        .map(|password| Token(password.to_string()))
}

/// What `command` prints when given `input`. It runs in the home folder, so the settings of an
/// open project have no say in it. Errors never hold what it printed.
async fn output_of(
    mut command: Command,
    input: &'static [u8],
    executor: &BackgroundExecutor,
) -> Result<String> {
    let running = async move {
        let mut child = command
            .current_dir(paths::home_dir())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(input).await?;
            stdin.flush().await?;
        }
        anyhow::Ok(child.output().await?)
    };
    let output = running.with_timeout(ACCOUNT_TIMEOUT, executor).await??;
    ensure!(output.status.success(), "{}", output.status);
    String::from_utf8(output.stdout)
        .ok()
        .context("its answer is not text")
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::FutureExt as _;
    use http_client::{FakeHttpClient, Response};
    use std::sync::Mutex;

    fn report() -> Report {
        Report {
            title: "It quits & \"dies\"".into(),
            steps: String::new(),
            behavior: "Dòng một\nline #2".into(),
            specs: "Crab: v1.0.0\nOS: macOS".into(),
        }
    }

    fn account(token: &'static str) -> BoxFuture<'static, Option<Token>> {
        async move { Some(Token(token.into())) }.boxed()
    }

    fn nobody() -> BoxFuture<'static, Option<Token>> {
        async { None }.boxed()
    }

    /// What comes of sending to a GitHub that gives `answers`, each to one account, and the
    /// accounts that tried.
    fn send(
        accounts: Vec<BoxFuture<'static, Option<Token>>>,
        answers: &'static [(&'static str, u16, &'static str)],
    ) -> (Outcome, Vec<String>) {
        let tried = Arc::new(Mutex::new(Vec::new()));
        let http_client = FakeHttpClient::create({
            let tried = tried.clone();
            move |request| {
                assert_eq!(request.method(), Method::POST);
                assert_eq!(
                    request.uri(),
                    "https://api.github.com/repos/ntm-dev/crab/issues"
                );
                let authorization = &request.headers()["Authorization"];
                assert!(!format!("{authorization:?}").contains("Bearer"));
                let token = authorization.to_str().unwrap().replace("Bearer ", "");
                tried.lock().unwrap().push(token.clone());
                async move {
                    let (_, status, body) = answers
                        .iter()
                        .find(|(account, ..)| *account == token)
                        .context("no connection")?;
                    Ok(Response::builder()
                        .status(*status)
                        .body(body.to_string().into())?)
                }
            }
        });
        let outcome =
            futures::executor::block_on(create_issue(&report(), accounts, http_client));
        let tried = tried.lock().unwrap().clone();
        (outcome, tried)
    }

    const CREATED: &str =
        r#"{"number": 7, "html_url": "https://github.com/x/7", "user": {"login": "mona"}}"#;

    #[test]
    fn the_first_account_that_may_creates_the_issue() {
        let answers = &[("old", 401, "{}"), ("good", 201, CREATED)];
        let accounts = vec![nobody(), account("old"), account("good"), account("spare")];
        let (outcome, tried) = send(accounts, answers);
        let Outcome::Created(issue) = outcome else {
            panic!("it is created");
        };
        assert_eq!((issue.number, issue.user.login.as_str()), (7, "mona"));
        assert_eq!(tried, ["old", "good"]);
    }

    #[test]
    fn without_an_account_that_may_there_is_no_issue() {
        let (outcome, tried) = send(vec![nobody(), nobody()], &[]);
        assert!(matches!(outcome, Outcome::NoAccount));
        assert!(tried.is_empty());
        let (outcome, _) = send(vec![account("old")], &[("old", 403, "{}")]);
        assert!(matches!(outcome, Outcome::NoAccount));
    }

    #[test]
    fn an_issue_that_may_exist_is_not_sent_again() {
        let accounts = || vec![account("secret"), account("spare")];
        for answers in [&[][..], &[("secret", 502, "oops")], &[("secret", 201, "{")]] {
            let (outcome, tried) = send(accounts(), answers);
            let Outcome::Unknown(error) = outcome else {
                panic!("nobody knows");
            };
            assert!(!error.contains("secret"), "{error}");
            assert_eq!(tried, ["secret"]);
        }
    }

    #[test]
    fn a_refused_issue_says_why() {
        let answers = &[("good", 422, r#"{"message": "Validation Failed"}"#)];
        let (outcome, tried) = send(vec![account("good"), account("spare")], answers);
        let Outcome::Rejected(reason) = outcome else {
            panic!("it is refused");
        };
        assert!(reason.contains("Validation Failed"), "{reason}");
        assert_eq!(tried, ["good"]);
    }

    #[test]
    fn the_password_is_found_in_what_git_answers() {
        let answer = "protocol=https\nhost=github.com\nusername=mona\npassword=abc=1\n";
        assert_eq!(password_in(answer).unwrap().0, "abc=1");
        assert!(password_in("username=mona\npassword=\n").is_none());
        assert!(password_in("").is_none());
    }

    #[test]
    fn the_browser_form_is_filled_in_as_far_as_it_fits() {
        let mut report = report();
        let answers = |report: &Report| {
            let url = report.browser_url().unwrap();
            assert!(url.as_str().len() <= LONGEST_URL);
            url.query_pairs()
                .into_owned()
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        let short = answers(&report);
        assert_eq!(short["template"], "10_bug_report.yml");
        assert_eq!(short["title"], report.title);
        assert_eq!(short["behavior"], report.behavior);
        assert_eq!(short["environment"], report.specs);

        report.behavior = "dài ".repeat(LONGEST_URL);
        let long = answers(&report);
        assert_eq!(long["title"], report.title);
        assert!(!long.contains_key("behavior"));
        assert!(report.body().contains(&report.behavior), "it is copied whole");
    }
}
