use language::BufferEvent;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum EditOrigin {
    Disk,
    Human,
}

/// A buffer reports edits applied from a changed file on disk as `User` edits, so the origin
/// is taken from what follows the edit: a `Reloaded` before the next edit means it came from disk.
pub(crate) fn classify_edits(events: &[BufferEvent]) -> Vec<EditOrigin> {
    events
        .iter()
        .enumerate()
        .filter(|(_, event)| matches!(event, BufferEvent::Edited { .. }))
        .map(|(index, _)| {
            let following = events[index + 1..]
                .iter()
                .take_while(|event| !matches!(event, BufferEvent::Edited { .. }));
            if following
                .into_iter()
                .any(|event| matches!(event, BufferEvent::Reloaded))
            {
                EditOrigin::Disk
            } else {
                EditOrigin::Human
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use fs::FakeFs;
    use gpui::TestAppContext;
    use project::Project;
    use serde_json::json;
    use settings::SettingsStore;
    use std::{cell::RefCell, rc::Rc};
    use util::path;

    #[gpui::test]
    async fn disk_write_is_distinguishable_from_human_edit(cx: &mut TestAppContext) {
        zlog::init_test();
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
        });
        let fs = FakeFs::new(cx.background_executor.clone());
        fs.insert_tree(path!("/root"), json!({ "a.rs": "fn main() {}\n" }))
            .await;
        let project = Project::test(fs.clone(), [path!("/root").as_ref()], cx).await;
        let buffer = project
            .update(cx, |project, cx| {
                project.open_local_buffer(path!("/root/a.rs"), cx)
            })
            .await
            .expect("buffer opens");
        let events = Rc::new(RefCell::new(Vec::new()));
        let _subscription = cx.update(|cx| {
            let events = events.clone();
            cx.subscribe(&buffer, move |_, event: &BufferEvent, _| {
                events.borrow_mut().push(event.clone())
            })
        });

        fs.insert_file(path!("/root/a.rs"), b"fn changed() {}\n".to_vec())
            .await;
        cx.run_until_parked();
        let disk_events = std::mem::take(&mut *events.borrow_mut());
        assert_eq!(
            classify_edits(&disk_events),
            [EditOrigin::Disk],
            "{disk_events:?}"
        );

        buffer.update(cx, |buffer, cx| {
            buffer.edit([(0..0, "// human\n")], None, cx)
        });
        project
            .update(cx, |project, cx| project.save_buffer(buffer.clone(), cx))
            .await
            .expect("buffer saves");
        cx.run_until_parked();
        let human_events = std::mem::take(&mut *events.borrow_mut());
        assert_eq!(
            classify_edits(&human_events),
            [EditOrigin::Human],
            "{human_events:?}"
        );
    }
}
