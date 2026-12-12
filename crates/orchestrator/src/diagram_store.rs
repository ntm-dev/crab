//! Diagrams on disk: one `<id>.json` file each, in one directory. The file name is the id and
//! never changes, whatever the title becomes.

use crate::diagram::{Diagram, generate_id};
use anyhow::{Context as _, Result, anyhow, ensure};
use std::{
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
    time::SystemTime,
};

/// Every write to diagram files in this process holds this lock, so a read-modify-write
/// ([`DiagramStore::update`]) never interleaves with a rename, a delete or another save. It is
/// one lock for the whole process rather than one per store: the panel and every open tab each
/// own a store on the same directory, and they must exclude each other. Writes are small and
/// rare, so one lock costs nothing. Another process writing the same files is not covered.
static WRITES: Mutex<()> = Mutex::new(());

/// A panic while the lock was held leaves no half-written file (writes go through a rename), so
/// a poisoned lock is still safe to take.
fn write_lock() -> MutexGuard<'static, ()> {
    WRITES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where diagrams live under the app's data directory.
pub fn diagrams_directory(data: &Path) -> PathBuf {
    data.join("orchestrator").join("diagrams")
}

/// Where the runs of a project that is not a git repository keep their own repository and
/// worktrees (a scratchpad), under the app's data directory: one folder per diagram or per
/// workflow file, named by [`scratch_key`].
pub fn scratch_root(data: &Path) -> PathBuf {
    data.join("orchestrator").join("scratch")
}

/// The scratchpad folder name of the runs started from `source` ([`crate::Run::source`]), or,
/// for a run with none, of the run saved at `run_path`.
pub fn scratch_key(source: Option<&str>, run_path: &Path) -> String {
    match source.and_then(|source| source.strip_prefix("diagram:")) {
        Some(id) => diagram_scratch_key(id),
        None => format!(
            "run-{}",
            run_path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default()
        ),
    }
}

fn diagram_scratch_key(id: &str) -> String {
    format!("diagram-{id}")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiagramSummary {
    pub id: String,
    pub title: String,
    pub node_count: usize,
    pub modified: SystemTime,
    /// When the diagram was made, if it says (see [`Diagram::created`]).
    pub created: Option<SystemTime>,
}

/// A file in the directory that could not be read as a diagram.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadError {
    pub file_name: String,
    pub reason: String,
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.file_name, self.reason)
    }
}

impl std::error::Error for LoadError {}

pub struct DiagramStore {
    directory: PathBuf,
}

impl DiagramStore {
    pub fn new(directory: PathBuf) -> Self {
        Self { directory }
    }

    fn path(&self, id: &str) -> Result<PathBuf> {
        ensure!(valid_id(id), "`{id}` is not a valid diagram id");
        Ok(self.directory.join(format!("{id}.json")))
    }

    /// Every diagram file. A file that cannot be read shows up as an `Err` and the rest still
    /// appear. The newest-modified come first; the broken ones go last.
    pub fn list(&self) -> Vec<Result<DiagramSummary, LoadError>> {
        let Ok(entries) = std::fs::read_dir(&self.directory) else {
            return Vec::new();
        };
        let mut good = Vec::new();
        let mut broken = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
                continue;
            }
            let file_name = entry.file_name().to_string_lossy().into_owned();
            let stem = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or_default();
            // A name that is not a valid id could be listed but never opened, renamed or deleted.
            let read = if valid_id(stem) {
                read_diagram(&path, stem)
            } else {
                Err(anyhow!("`{stem}` is not a valid diagram id"))
            };
            let loaded = read.and_then(|diagram| {
                let modified = entry.metadata()?.modified()?;
                Ok(DiagramSummary {
                    id: diagram.id,
                    title: diagram.title,
                    node_count: diagram.nodes.len(),
                    modified,
                    created: diagram.created.map(|seconds| {
                        SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds)
                    }),
                })
            });
            match loaded {
                Ok(summary) => good.push(summary),
                Err(error) => broken.push(LoadError {
                    file_name,
                    reason: format!("{error:#}"),
                }),
            }
        }
        good.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| a.id.cmp(&b.id)));
        broken.sort_by(|a: &LoadError, b| a.file_name.cmp(&b.file_name));
        good.into_iter()
            .map(Ok)
            .chain(broken.into_iter().map(Err))
            .collect()
    }

    pub fn load(&self, id: &str) -> Result<Diagram> {
        read_diagram(&self.path(id)?, id)
    }

    /// Writes through a temporary file in the same directory, then renames it over the target, so
    /// a crash never leaves half a file.
    pub fn save(&self, diagram: &Diagram) -> Result<()> {
        let _writing = write_lock();
        self.write(diagram)
    }

    /// [`Self::save`] for a caller that already holds [`write_lock`].
    fn write(&self, diagram: &Diagram) -> Result<()> {
        let target = self.path(&diagram.id)?;
        std::fs::create_dir_all(&self.directory)
            .with_context(|| format!("cannot create {}", self.directory.display()))?;
        let text = serde_json::to_string_pretty(diagram)?;
        let temporary = self
            .directory
            .join(format!(".{}.{}.tmp", diagram.id, generate_id()));
        std::fs::write(&temporary, text)
            .with_context(|| format!("cannot write {}", temporary.display()))?;
        if let Err(error) = std::fs::rename(&temporary, &target) {
            std::fs::remove_file(&temporary).ok();
            return Err(error).with_context(|| format!("cannot write {}", target.display()));
        }
        Ok(())
    }

    /// Saves a diagram that is not on disk yet. If its id is already a file, it gets a new id
    /// first, so it never overwrites another diagram.
    pub fn save_new(&self, mut diagram: Diagram) -> Result<Diagram> {
        let _writing = write_lock();
        while self.path(&diagram.id)?.exists() {
            diagram.id = generate_id();
        }
        self.write(&diagram)?;
        Ok(diagram)
    }

    /// Saves a copy of diagram `id` as a new diagram titled `title` (see [`Diagram::duplicate`]).
    pub fn duplicate(&self, id: &str, title: &str) -> Result<Diagram> {
        let copy = self.load(id)?.duplicate(title);
        self.save_new(copy)
    }

    /// Deleting a diagram that is already gone is fine.
    /// Deletes the diagram's file, and its scratchpad (see [`scratch_root`]) if its runs made one.
    pub fn delete(&self, id: &str) -> Result<()> {
        let _writing = write_lock();
        match std::fs::remove_file(self.path(id)?) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("cannot delete diagram {id}"));
            }
        }
        if let Some(scratch) = self.scratch(id) {
            match std::fs::remove_dir_all(&scratch) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("cannot delete the scratchpad {}", scratch.display())
                    });
                }
            }
        }
        Ok(())
    }

    /// The scratchpad of diagram `id`: [`scratch_root`] beside the diagrams folder.
    fn scratch(&self, id: &str) -> Option<PathBuf> {
        let orchestrator = self.directory.parent()?;
        Some(
            orchestrator
                .join("scratch")
                .join(diagram_scratch_key(id)),
        )
    }

    /// Reads diagram `id`, applies `change` and writes the result back, with no other write
    /// from this process in between: a rename or a delete waits until the update is done. A
    /// diagram that is not on disk is an error and is not created.
    pub fn update(&self, id: &str, change: impl FnOnce(&mut Diagram)) -> Result<Diagram> {
        let _writing = write_lock();
        let mut diagram = self.load(id)?;
        change(&mut diagram);
        self.write(&diagram)?;
        Ok(diagram)
    }

    /// Changes the title only; the id and the file name stay.
    pub fn rename(&self, id: &str, title: &str) -> Result<()> {
        self.update(id, |diagram| diagram.title = title.to_string())
            .map(drop)
    }
}

/// Ids become file names, so they may hold only letters, digits, `_` and `-`.
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.chars().all(|character| {
            character.is_ascii_alphanumeric() || character == '_' || character == '-'
        })
}

/// Reads a diagram file whose name says it is `expected_id`. The body must agree.
fn read_diagram(path: &Path, expected_id: &str) -> Result<Diagram> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    let mut diagram: Diagram = serde_json::from_str(&text)
        .with_context(|| format!("{} is not a diagram", path.display()))?;
    diagram.sanitize();
    ensure!(
        diagram.id == expected_id,
        "id does not match file name ({} in {}.json)",
        diagram.id,
        expected_id
    );
    Ok(diagram)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagram::Viewport;

    fn store() -> (tempfile::TempDir, DiagramStore) {
        let directory = tempfile::tempdir().unwrap();
        let store = DiagramStore::new(directory.path().join("diagrams"));
        (directory, store)
    }

    #[test]
    fn deleting_a_diagram_deletes_its_scratchpad_and_no_other() {
        let directory = tempfile::tempdir().unwrap();
        let store = DiagramStore::new(diagrams_directory(directory.path()));
        let diagram = Diagram::new("Scratch");
        store.save(&diagram).unwrap();
        let other = Diagram::new("Other");
        store.save(&other).unwrap();
        let scratch = |id: &str| {
            scratch_root(directory.path()).join(scratch_key(
                Some(&crate::diagram::run_source(id)),
                Path::new("/runs/x.json"),
            ))
        };
        for id in [&diagram.id, &other.id] {
            std::fs::create_dir_all(scratch(id).join("repo.git")).unwrap();
        }

        store.delete(&diagram.id).unwrap();
        assert!(!scratch(&diagram.id).exists());
        assert!(scratch(&other.id).exists(), "another diagram's scratchpad stays");
        // A diagram whose runs never needed a scratchpad deletes fine too.
        store.delete(&other.id).unwrap();
        store.delete(&other.id).unwrap();
        assert_eq!(
            scratch_key(None, Path::new("/runs/1234.json")),
            "run-1234",
            "a workflow file's run has its own"
        );
    }

    #[test]
    fn loading_sanitizes_a_hand_edited_file() {
        let (directory, store) = store();
        let mut diagram = Diagram::new("Edited");
        diagram.add_node("a", 0., 0.);
        diagram.nodes[0].width = Some(300.);
        store.save(&diagram).unwrap();
        let path = directory
            .path()
            .join("diagrams")
            .join(format!("{}.json", diagram.id));
        let text = std::fs::read_to_string(&path)
            .unwrap()
            .replace("\"width\": 300.0", "\"width\": 99999.0");
        std::fs::write(&path, text).unwrap();
        assert_eq!(store.load(&diagram.id).unwrap().nodes[0].width, None);
    }

    #[test]
    fn update_keeps_a_title_changed_on_disk() {
        let (_directory, store) = store();
        let diagram = Diagram::new("Old");
        store.save(&diagram).unwrap();
        store.rename(&diagram.id, "New").unwrap();
        let moved = Viewport {
            x: 40.,
            y: 50.,
            zoom: 2.,
        };

        let updated = store
            .update(&diagram.id, |on_disk| on_disk.viewport = moved)
            .unwrap();

        assert_eq!(updated.title, "New");
        assert_eq!(updated.viewport, moved);
        assert_eq!(store.load(&diagram.id).unwrap(), updated);
    }

    #[test]
    fn update_of_a_missing_diagram_fails_and_writes_nothing() {
        let (_directory, store) = store();
        let diagram = Diagram::new("Gone");
        store.save(&diagram).unwrap();
        store.delete(&diagram.id).unwrap();

        assert!(store.update(&diagram.id, |_| {}).is_err());
        assert!(store.load(&diagram.id).is_err(), "the file was recreated");
    }

    #[test]
    fn a_rename_during_an_update_waits_for_it_and_is_not_lost() {
        use std::{sync::mpsc, thread, time::Duration};

        let (directory, store) = store();
        let diagram = Diagram::new("Old");
        let id = diagram.id.clone();
        store.save(&diagram).unwrap();
        let moved = Viewport {
            x: 40.,
            y: 50.,
            zoom: 2.,
        };
        let (inside_sender, inside) = mpsc::channel();
        let (go, go_receiver) = mpsc::channel::<()>();
        let updating = thread::spawn({
            let id = id.clone();
            move || {
                store
                    .update(&id, |on_disk| {
                        inside_sender.send(()).unwrap();
                        go_receiver.recv().unwrap();
                        on_disk.viewport = moved;
                    })
                    .unwrap();
            }
        });
        inside.recv().unwrap();
        // A second store on the same directory, as the panel and a tab each have one.
        let other = DiagramStore::new(directory.path().join("diagrams"));
        let (renamed_sender, renamed) = mpsc::channel();
        let renaming = thread::spawn({
            let id = id.clone();
            move || {
                other.rename(&id, "Renamed").unwrap();
                renamed_sender.send(()).unwrap();
            }
        });
        assert!(
            renamed.recv_timeout(Duration::from_millis(200)).is_err(),
            "the rename finished while the update held the diagram"
        );
        go.send(()).unwrap();
        updating.join().unwrap();
        renaming.join().unwrap();

        let on_disk = DiagramStore::new(directory.path().join("diagrams"))
            .load(&id)
            .unwrap();
        assert_eq!(on_disk.title, "Renamed");
        assert_eq!(on_disk.viewport, moved);
    }

    #[test]
    fn a_saved_diagram_loads_back_equal() {
        let (_directory, store) = store();
        let mut diagram = Diagram::new("Login");
        let a = diagram.add_node("api", 10., 20.);
        let b = diagram.add_node("ui", 30., 40.);
        diagram.connect(&a, &b).unwrap();
        diagram.viewport = Viewport {
            x: 5.,
            y: 6.,
            zoom: 1.5,
        };
        store.save(&diagram).unwrap();
        assert_eq!(store.load(&diagram.id).unwrap(), diagram);
    }

    #[test]
    fn list_reports_a_broken_file_without_hiding_the_others() {
        let (_directory, store) = store();
        let diagram = Diagram::new("Good");
        store.save(&diagram).unwrap();
        std::fs::write(store.directory.join("bad.json"), "{").unwrap();
        let listed = store.list();
        assert_eq!(listed.len(), 2);
        let good: Vec<_> = listed
            .iter()
            .filter_map(|item| item.as_ref().ok())
            .collect();
        assert_eq!(good.len(), 1);
        assert_eq!(good[0].title, "Good");
        let broken: Vec<_> = listed
            .iter()
            .filter_map(|item| item.as_ref().err())
            .collect();
        assert_eq!(broken.len(), 1);
        assert_eq!(broken[0].file_name, "bad.json");
    }

    #[test]
    fn two_diagrams_with_the_same_title_do_not_overwrite_each_other() {
        let (_directory, store) = store();
        let first = Diagram::new("Same");
        let second = Diagram::new("Same");
        store.save(&first).unwrap();
        store.save(&second).unwrap();
        assert_ne!(first.id, second.id);
        assert_eq!(store.list().len(), 2);
    }

    #[test]
    fn a_new_diagram_never_takes_an_id_already_on_disk() {
        let (_directory, store) = store();
        let mut taken = Diagram::new("Taken");
        taken.id = "deadbeef".into();
        store.save(&taken).unwrap();
        let mut fresh = Diagram::new("Fresh");
        fresh.id = "deadbeef".into();
        let saved = store.save_new(fresh).unwrap();
        assert_ne!(saved.id, "deadbeef");
        assert_eq!(store.load("deadbeef").unwrap().title, "Taken");
    }

    #[test]
    fn renaming_changes_the_title_but_not_the_file_name_or_id() {
        let (_directory, store) = store();
        let diagram = Diagram::new("Old");
        store.save(&diagram).unwrap();
        store.rename(&diagram.id, "New").unwrap();
        let loaded = store.load(&diagram.id).unwrap();
        assert_eq!(loaded.title, "New");
        assert_eq!(loaded.id, diagram.id);
        let files: Vec<_> = std::fs::read_dir(&store.directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(files, vec![format!("{}.json", diagram.id)]);
    }

    #[test]
    fn duplicating_saves_a_copy_under_a_new_id_and_title_and_keeps_the_original() {
        let (_directory, store) = store();
        let mut diagram = Diagram::new("Release");
        diagram.add_node("Plan", 0., 0.);
        diagram.created = Some(1);
        store.save(&diagram).unwrap();

        let copy = store.duplicate(&diagram.id, "Release copy").unwrap();
        assert_ne!(copy.id, diagram.id);
        assert_eq!(copy.title, "Release copy");
        assert_eq!(copy.nodes, diagram.nodes);
        assert!(copy.created > diagram.created, "the copy is made now");
        assert_eq!(store.load(&copy.id).unwrap(), copy);
        assert_eq!(store.load(&diagram.id).unwrap(), diagram);
        assert!(store.duplicate("missing", "x").is_err());
    }

    #[test]
    fn the_list_says_when_each_diagram_was_made() {
        let (_directory, store) = store();
        let mut old = Diagram::new("Old");
        old.created = None;
        store.save(&old).unwrap();
        let made = Diagram::new("Made");
        store.save(&made).unwrap();
        let created: Vec<_> = store
            .list()
            .into_iter()
            .map(|entry| {
                let summary = entry.unwrap();
                (summary.title, summary.created.is_some())
            })
            .collect();
        assert!(created.contains(&("Old".to_string(), false)), "{created:?}");
        assert!(created.contains(&("Made".to_string(), true)), "{created:?}");
    }

    #[test]
    fn deleting_removes_the_file_and_is_not_an_error_twice() {
        let (_directory, store) = store();
        let diagram = Diagram::new("Gone");
        store.save(&diagram).unwrap();
        store.delete(&diagram.id).unwrap();
        assert!(store.load(&diagram.id).is_err());
        store.delete(&diagram.id).unwrap();
    }

    #[test]
    fn a_file_missing_new_fields_still_loads() {
        let (_directory, store) = store();
        std::fs::create_dir_all(&store.directory).unwrap();
        std::fs::write(
            store.directory.join("abcd1234.json"),
            r#"{"id": "abcd1234", "title": "Old file"}"#,
        )
        .unwrap();
        let loaded = store.load("abcd1234").unwrap();
        assert_eq!(loaded.title, "Old file");
        assert!(loaded.nodes.is_empty());
        assert_eq!(
            loaded.viewport,
            Viewport {
                x: 0.,
                y: 0.,
                zoom: 1.
            }
        );
    }

    #[test]
    fn list_puts_the_newest_first() {
        let (_directory, store) = store();
        let older = Diagram::new("Older");
        store.save(&older).unwrap();
        let newer = Diagram::new("Newer");
        store.save(&newer).unwrap();
        // Backdated, so the order does not depend on how fast the two saves follow each other.
        std::fs::File::options()
            .write(true)
            .open(store.directory.join(format!("{}.json", older.id)))
            .unwrap()
            .set_modified(SystemTime::now() - std::time::Duration::from_secs(60 * 60))
            .unwrap();
        let titles: Vec<_> = store
            .list()
            .into_iter()
            .map(|item| item.unwrap().title)
            .collect();
        assert_eq!(titles, vec!["Newer", "Older"]);
    }

    #[test]
    fn load_refuses_an_id_that_leaves_the_store() {
        let (directory, store) = store();
        std::fs::write(
            directory.path().join("x.json"),
            r#"{"id":"x","title":"Outside"}"#,
        )
        .unwrap();
        assert!(store.load("../x").is_err());
        assert!(directory.path().join("x.json").exists());
    }

    #[test]
    fn delete_refuses_an_id_that_leaves_the_store() {
        let (directory, store) = store();
        std::fs::write(directory.path().join("x.json"), "{}").unwrap();
        assert!(store.delete("../x").is_err());
        assert!(directory.path().join("x.json").exists());
    }

    #[test]
    fn save_refuses_an_id_that_leaves_the_store() {
        let (directory, store) = store();
        let mut diagram = Diagram::new("Escape");
        diagram.id = "../x".into();
        assert!(store.save(&diagram).is_err());
        assert!(!directory.path().join("x.json").exists());
        assert!(store.rename("../x", "New").is_err());
    }

    #[test]
    fn a_file_whose_body_id_differs_from_its_name_is_an_error() {
        let (_directory, store) = store();
        std::fs::create_dir_all(&store.directory).unwrap();
        std::fs::write(
            store.directory.join("a.json"),
            r#"{"id": "b", "title": "Mismatch"}"#,
        )
        .unwrap();
        let listed = store.list();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].as_ref().unwrap_err().file_name, "a.json");
        assert!(store.load("a").is_err());
    }

    #[test]
    fn a_file_whose_name_is_not_a_valid_id_is_listed_as_broken() {
        let (_directory, store) = store();
        std::fs::create_dir_all(&store.directory).unwrap();
        std::fs::write(
            store.directory.join("a.b.json"),
            r#"{"id": "a.b", "title": "Dotted"}"#,
        )
        .unwrap();
        let listed = store.list();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].as_ref().unwrap_err().file_name, "a.b.json");
        assert!(store.load("a.b").is_err(), "it could not be opened either");
    }

    #[test]
    fn the_directory_is_under_orchestrator() {
        assert_eq!(
            diagrams_directory(Path::new("/data")),
            PathBuf::from("/data/orchestrator/diagrams")
        );
    }
}
