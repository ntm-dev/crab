//! "Report an Issue": a form whose text becomes an issue on Crab's GitHub repository, created by
//! the GitHub account this computer already has. Without one that may, the browser opens
//! GitHub's own form instead.

mod github;

use editor::{
    Editor, EditorEvent,
    actions::{Backtab, Tab},
};
use futures::FutureExt as _;
use github::{Outcome, REPOSITORY, Report};
use gpui::{
    App, ClipboardItem, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Subscription,
    Task, WeakEntity, Window, actions,
};
use i18n::t;
use system_specs::{CopySystemSpecsIntoClipboard, SystemSpecs};
use ui::prelude::*;
use util::ResultExt as _;
use workspace::{DismissDecision, ModalView, Toast, Workspace, notifications::NotificationId};

actions!(
    crab,
    [
        /// Reports a problem with Crab as an issue on GitHub.
        ReportIssue,
    ]
);

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &ReportIssue, window, cx| {
            let handle = cx.entity().downgrade();
            workspace.toggle_modal(window, cx, |window, cx| {
                ReportIssueModal::new(handle, window, cx)
            });
        });
        workspace.register_action(|_, _: &CopySystemSpecsIntoClipboard, window, cx| {
            let specs = read_specs(window, cx);
            cx.spawn(async move |workspace, cx| {
                let Some(specs) = specs.await else {
                    return;
                };
                workspace
                    .update(cx, |workspace, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(specs));
                        workspace.show_toast(toast(t!("Copied the system specs.")), cx);
                    })
                    .log_err();
            })
            .detach();
        });
    })
    .detach();
}

/// Crab's version and what it runs on, as a report states them.
fn read_specs(window: &Window, cx: &App) -> Task<Option<String>> {
    window.spawn(cx, async move |cx| {
        // It may start a program and wait for it.
        let version = cx
            .background_spawn(async { client::os_info::os_version() })
            .await;
        let specs = cx
            .update(|window, cx| SystemSpecs::new(window, cx, client::os_info::os_name(), version))
            .log_err()?;
        Some(specs.await.to_string())
    })
}

struct ReportIssueModal {
    workspace: WeakEntity<Workspace>,
    title: Entity<Editor>,
    steps: Entity<Editor>,
    behavior: Entity<Editor>,
    /// Crab's version and what it runs on, once read.
    specs: Option<SharedString>,
    error: Option<SharedString>,
    sending: Option<Task<()>>,
    /// Whether it was closed on purpose; a click beside it does not throw away what was written.
    closing: bool,
    _reading_specs: Task<()>,
    _edits: [Subscription; 3],
}

impl EventEmitter<DismissEvent> for ReportIssueModal {}

impl ModalView for ReportIssueModal {
    fn on_before_dismiss(&mut self, _: &mut Window, cx: &mut Context<Self>) -> DismissDecision {
        let is_empty = self
            .fields()
            .into_iter()
            .all(|field| field.read(cx).text(cx).trim().is_empty());
        DismissDecision::Dismiss(self.closing || is_empty)
    }
}

impl Focusable for ReportIssueModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.title.focus_handle(cx)
    }
}

impl ReportIssueModal {
    fn new(workspace: WeakEntity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let title = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text(&t!("The problem in a few words"), window, cx);
            editor
        });
        let mut paragraph = |placeholder: SharedString| {
            cx.new(|cx| {
                let mut editor = Editor::auto_height(3, 8, window, cx);
                editor.set_soft_wrap();
                editor.set_placeholder_text(&placeholder, window, cx);
                editor
            })
        };
        let behavior = paragraph(t!("What Crab did, and what it should have done"));
        let steps = paragraph(t!("1. Open…\n2. Click…"));
        let edits = [&title, &behavior, &steps].map(|field| {
            cx.subscribe(field, |_, _, event: &EditorEvent, cx| {
                if matches!(event, EditorEvent::BufferEdited) {
                    cx.notify();
                }
            })
        });
        let specs = read_specs(window, cx);
        let reading_specs = cx.spawn(async move |this, cx| {
            let Some(specs) = specs.await else {
                return;
            };
            this.update(cx, |this, cx| {
                this.specs = Some(specs.into());
                cx.notify();
            })
            .log_err();
        });
        Self {
            workspace,
            title,
            steps,
            behavior,
            specs: None,
            error: None,
            sending: None,
            closing: false,
            _reading_specs: reading_specs,
            _edits: edits,
        }
    }

    /// The fields from top to bottom.
    fn fields(&self) -> [&Entity<Editor>; 3] {
        [&self.title, &self.behavior, &self.steps]
    }

    /// What was written, once there is enough of it to send.
    fn report(&self, cx: &App) -> Option<Report> {
        let text = |field: &Entity<Editor>| field.read(cx).text(cx).trim().to_string();
        let report = Report {
            title: text(&self.title),
            steps: text(&self.steps),
            behavior: text(&self.behavior),
            specs: self.specs.as_ref()?.to_string(),
        };
        (!report.title.is_empty() && !report.behavior.is_empty()).then_some(report)
    }

    fn focus_field(&self, step: usize, window: &mut Window, cx: &mut Context<Self>) {
        let fields = self.fields();
        let focused = fields
            .iter()
            .position(|field| field.focus_handle(cx).is_focused(window))
            .unwrap_or(0);
        if let Some(field) = fields.get((focused + step) % fields.len()) {
            window.focus(&field.focus_handle(cx), cx);
        }
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        // An issue on its way may still be created: wait for the answer that says so.
        if self.sending.is_none() {
            self.closing = true;
            cx.emit(DismissEvent);
        }
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sending.is_some() {
            return;
        }
        let Some(report) = self.report(cx) else {
            return;
        };
        self.error = None;
        let executor = cx.background_executor().clone();
        let accounts = vec![
            github::account_of_git(executor.clone()).boxed(),
            github::account_of_github_cli(executor).boxed(),
        ];
        let http_client = cx.http_client();
        let sending = cx.background_spawn({
            let report = report.clone();
            async move { github::create_issue(&report, accounts, http_client).await }
        });
        self.sending = Some(cx.spawn_in(window, async move |this, cx| {
            let outcome = sending.await;
            this.update(cx, |this, cx| this.finish(outcome, &report, cx))
                .log_err();
        }));
        cx.notify();
    }

    fn finish(&mut self, outcome: Outcome, report: &Report, cx: &mut Context<Self>) {
        self.sending = None;
        match outcome {
            Outcome::Created(issue) => {
                let message = t!(
                    "Created issue #{number} as {account}",
                    number = issue.number,
                    account = issue.user.login
                );
                let toast = toast(message).on_click(t!("Open").to_string(), move |_, cx| {
                    cx.open_url(&issue.html_url)
                });
                self.show(toast, cx);
                self.close(cx);
            }
            Outcome::NoAccount => self.open_in_browser(
                report,
                t!(
                    "No GitHub account on this computer can create the issue, so it is opened in the browser. What you wrote is copied too, to paste if GitHub did not fill it in."
                ),
                cx,
            ),
            Outcome::Rejected(error) => {
                self.error = Some(t!("GitHub refused the issue: {error}", error = error));
            }
            Outcome::Unknown(error) => {
                self.error = Some(t!(
                    "GitHub did not confirm the issue, but may have created it: {error}. Look for it on GitHub before you try again.",
                    error = error
                ));
            }
        }
        cx.notify();
    }

    fn open_in_browser(&mut self, report: &Report, message: SharedString, cx: &mut Context<Self>) {
        match report.browser_url() {
            Ok(url) => {
                cx.write_to_clipboard(ClipboardItem::new_string(report.body()));
                cx.open_url(url.as_str());
                self.show(toast(message), cx);
                self.close(cx);
            }
            Err(error) => {
                self.error = Some(format!("{error:#}").into());
                cx.notify();
            }
        }
    }

    fn show(&self, toast: Toast, cx: &mut Context<Self>) {
        self.workspace
            .update(cx, |workspace, cx| workspace.show_toast(toast, cx))
            .log_err();
    }

    fn render_field(&self, label: SharedString, field: &Entity<Editor>, cx: &App) -> Div {
        let colors = cx.theme().colors();
        v_flex()
            .gap_1()
            .child(Label::new(label).size(LabelSize::Small))
            .child(
                div()
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.editor_background)
                    .child(field.clone()),
            )
    }
}

fn toast(message: SharedString) -> Toast {
    Toast::new(
        NotificationId::unique::<ReportIssueModal>(),
        message.to_string(),
    )
}

impl Render for ReportIssueModal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_sending = self.sending.is_some();
        let is_ready = !is_sending && self.report(cx).is_some();
        v_flex()
            .key_context("ReportIssueModal")
            .on_action(cx.listener(|this, _: &menu::Cancel, _, cx| this.close(cx)))
            // The issue is public, so Enter in the title does not send it.
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                this.focus_field(1, window, cx)
            }))
            .on_action(cx.listener(|this, _: &menu::SecondaryConfirm, window, cx| {
                this.send(window, cx)
            }))
            .capture_action(cx.listener(|this, _: &Tab, window, cx| {
                cx.stop_propagation();
                this.focus_field(1, window, cx)
            }))
            .capture_action(cx.listener(|this, _: &Backtab, window, cx| {
                cx.stop_propagation();
                this.focus_field(2, window, cx)
            }))
            .elevation_3(cx)
            .w(rems(36.))
            .p_4()
            .gap_3()
            .child(Headline::new(t!("Report an Issue")).size(HeadlineSize::Small))
            .child(self.render_field(t!("Title"), &self.title, cx))
            .child(self.render_field(
                t!("What happened, and what you expected"),
                &self.behavior,
                cx,
            ))
            .child(self.render_field(t!("Steps to reproduce (optional)"), &self.steps, cx))
            .when_some(self.specs.clone(), |this, specs| {
                this.child(
                    v_flex()
                        .gap_1()
                        .child(Label::new(t!("Sent along")).size(LabelSize::Small))
                        .children(specs.lines().map(|line| {
                            Label::new(line.to_string())
                                .size(LabelSize::XSmall)
                                .color(Color::Muted)
                        })),
                )
            })
            .child(
                Label::new(t!(
                    "The issue is public, on github.com/{repository}, and is created by the GitHub account saved on this computer. Leave out passwords, keys and anything private.",
                    repository = REPOSITORY
                ))
                .size(LabelSize::Small)
                .color(Color::Muted),
            )
            .when_some(self.error.clone(), |this, error| {
                this.child(Label::new(error).size(LabelSize::Small).color(Color::Error))
            })
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("report-issue-cancel", t!("Cancel"))
                            .disabled(is_sending)
                            .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                    )
                    .child(
                        Button::new("report-issue-browser", t!("Open in Browser"))
                            .disabled(!is_ready)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(report) = this.report(cx) {
                                    let message = t!(
                                        "The issue is opened in the browser. What you wrote is copied too, to paste if GitHub did not fill it in."
                                    );
                                    this.open_in_browser(&report, message, cx);
                                }
                            })),
                    )
                    .child(
                        Button::new(
                            "report-issue-create",
                            if is_sending {
                                t!("Creating Issue…")
                            } else {
                                t!("Create Issue")
                            },
                        )
                        .style(ButtonStyle::Filled)
                        .disabled(!is_ready)
                        .on_click(cx.listener(|this, _, window, cx| this.send(window, cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, VisualTestContext};

    async fn open(
        cx: &mut TestAppContext,
    ) -> (
        Entity<Workspace>,
        Entity<ReportIssueModal>,
        &mut VisualTestContext,
    ) {
        let files = cx.update(|cx| {
            let files = workspace::AppState::test(cx).fs.clone();
            release_channel::init(semver::Version::new(1, 0, 0), cx);
            editor::init(cx);
            init(cx);
            files
        });
        let project = project::Project::test(files, [], cx).await;
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project, window, cx)
        });
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
        cx.dispatch_action(ReportIssue);
        cx.run_until_parked();
        let modal = workspace.read_with(cx, |workspace, cx| {
            workspace.active_modal::<ReportIssueModal>(cx).unwrap()
        });
        (workspace, modal, cx)
    }

    fn write(field: &Entity<Editor>, text: &str, cx: &mut VisualTestContext) {
        field.update_in(cx, |field, window, cx| field.set_text(text, window, cx));
    }

    #[gpui::test]
    async fn a_report_needs_a_title_and_what_happened(cx: &mut TestAppContext) {
        let (_workspace, modal, cx) = open(cx).await;
        let (title, behavior) = modal.read_with(cx, |modal, _| {
            (modal.title.clone(), modal.behavior.clone())
        });
        write(&title, "It quits", cx);
        assert!(modal.read_with(cx, |modal, cx| modal.report(cx).is_none()));
        write(&behavior, " It should save ", cx);
        let report = modal
            .read_with(cx, |modal, cx| modal.report(cx))
            .expect("it can be sent");
        assert_eq!(report.behavior, "It should save");
        assert!(report.specs.contains("Crab: v"), "{}", report.specs);
    }

    #[gpui::test]
    async fn the_system_specs_are_copied(cx: &mut TestAppContext) {
        let (_workspace, _modal, cx) = open(cx).await;
        cx.dispatch_action(CopySystemSpecsIntoClipboard);
        cx.run_until_parked();
        let copied = cx.read_from_clipboard().and_then(|item| item.text());
        let copied = copied.expect("they are copied");
        assert!(copied.contains("Crab: v1.0.0"), "{copied}");
    }

    #[gpui::test]
    async fn only_closing_it_on_purpose_drops_what_was_written(cx: &mut TestAppContext) {
        let (workspace, modal, cx) = open(cx).await;
        let title = modal.read_with(cx, |modal, _| modal.title.clone());
        write(&title, "It quits", cx);
        workspace.update_in(cx, |workspace, window, cx| workspace.hide_modal(window, cx));
        cx.run_until_parked();
        let is_open = |cx: &mut VisualTestContext| {
            workspace.read_with(cx, |workspace, cx| {
                workspace.active_modal::<ReportIssueModal>(cx).is_some()
            })
        };
        assert!(is_open(cx));
        cx.dispatch_action(menu::Cancel);
        cx.run_until_parked();
        assert!(!is_open(cx));
    }

    #[gpui::test]
    async fn an_error_keeps_the_form_and_a_missing_account_opens_the_browser(
        cx: &mut TestAppContext,
    ) {
        let (workspace, modal, cx) = open(cx).await;
        let (title, behavior) = modal.read_with(cx, |modal, _| {
            (modal.title.clone(), modal.behavior.clone())
        });
        write(&title, "It quits", cx);
        write(&behavior, "It should save", cx);
        let report = modal.read_with(cx, |modal, cx| modal.report(cx)).unwrap();
        modal.update(cx, |modal, cx| {
            modal.finish(Outcome::Unknown("timed out".into()), &report, cx)
        });
        cx.run_until_parked();
        modal.read_with(cx, |modal, cx| {
            assert!(modal.error.as_ref().unwrap().contains("timed out"));
            assert!(modal.report(cx).is_some(), "it can be sent again");
        });
        assert_eq!(cx.opened_url(), None);

        modal.update(cx, |modal, cx| modal.finish(Outcome::NoAccount, &report, cx));
        cx.run_until_parked();
        assert_eq!(
            cx.opened_url(),
            Some(report.browser_url().unwrap().to_string())
        );
        let copied = cx.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(copied, Some(report.body()));
        assert!(workspace.read_with(cx, |workspace, cx| {
            workspace.active_modal::<ReportIssueModal>(cx).is_none()
        }));
    }
}
