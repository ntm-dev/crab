//! Diagrams on disk: one `<id>.json` file each, in one directory. The file name is the id and
//! never changes, whatever the title becomes.

use crate::diagram::{Diagram, generate_id};
use anyhow::{Context as _, Result, ensure};
use std::{
    path::{Path, PathBuf},
    time::SystemTime,
};

/// Where diagrams live under the app's data directory.
pub fn diagrams_directory(data: &Path) -> PathBuf {
    data.join("orchestrator").join("diagrams")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiagramSummary {
    pub id: String,
    pub title: String,
    pub node_count: usize,
    pub modified: SystemTime,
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
            let loaded = read_diagram(&path, stem).and_then(|diagram| {
                let modified = entry.metadata()?.modified()?;
                Ok(DiagramSummary {
                    id: diagram.id,
                    title: diagram.title,
                    node_count: diagram.nodes.len(),
                    modified,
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
        while self.path(&diagram.id)?.exists() {
            diagram.id = generate_id();
        }
        self.save(&diagram)?;
        Ok(diagram)
    }

    /// Deleting a diagram that is already gone is fine.
    pub fn delete(&self, id: &str) -> Result<()> {
        match std::fs::remove_file(self.path(id)?) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error).with_context(|| format!("cannot delete diagram {id}")),
        }
    }

    /// Changes the title only; the id and the file name stay.
    pub fn rename(&self, id: &str, title: &str) -> Result<()> {
        let mut diagram = self.load(id)?;
        diagram.title = title.to_string();
        self.save(&diagram)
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
    let diagram: Diagram = serde_json::from_str(&text)
        .with_context(|| format!("{} is not a diagram", path.display()))?;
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
        std::thread::sleep(std::time::Duration::from_millis(50));
        let newer = Diagram::new("Newer");
        store.save(&newer).unwrap();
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
    fn the_directory_is_under_orchestrator() {
        assert_eq!(
            diagrams_directory(Path::new("/data")),
            PathBuf::from("/data/orchestrator/diagrams")
        );
    }
}
