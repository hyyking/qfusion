use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MapChoice {
    pub input: PathBuf,
    pub entry: Option<String>,
    pub name: String,
}

#[derive(Debug, Default)]
pub(crate) struct MapCatalog {
    pub maps: Vec<MapChoice>,
    pub errors: Vec<String>,
}

impl MapCatalog {
    fn scan(defaults: &[PathBuf], explicit: &[PathBuf]) -> Self {
        let mut catalog = Self::default();
        let mut seen = HashSet::new();
        for (root, required) in defaults
            .iter()
            .map(|path| (path, false))
            .chain(explicit.iter().map(|path| (path, true)))
        {
            match std::fs::metadata(root) {
                Ok(metadata) if metadata.is_dir() => {}
                Ok(_) => {
                    if required {
                        catalog
                            .errors
                            .push(format!("Not a content directory: {}", root.display()));
                    }
                    continue;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound && !required => continue,
                Err(error) => {
                    if required {
                        catalog
                            .errors
                            .push(format!("Cannot inspect {}: {error}", root.display()));
                    } else {
                        tracing::warn!(directory = %root.display(), %error, "cannot inspect content directory");
                    }
                    continue;
                }
            }
            let key = match root.canonicalize() {
                Ok(path) => path,
                Err(error) => {
                    tracing::warn!(directory = %root.display(), %error, "cannot canonicalize content directory");
                    root.clone()
                }
            };
            if !seen.insert(key) {
                continue;
            }
            catalog.scan_root(root);
        }
        catalog.maps.sort_by(|left, right| {
            left.name
                .to_lowercase()
                .cmp(&right.name.to_lowercase())
                .then_with(|| left.input.cmp(&right.input))
                .then_with(|| left.entry.cmp(&right.entry))
        });
        catalog
    }

    fn scan_root(&mut self, root: &Path) {
        let entries = match std::fs::read_dir(root) {
            Ok(entries) => entries,
            Err(error) => {
                self.errors
                    .push(format!("Cannot scan {}: {error}", root.display()));
                return;
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    self.errors.push(format!(
                        "Cannot read an entry in {}: {error}",
                        root.display()
                    ));
                    continue;
                }
            };
            let path = entry.path();
            if path.is_file()
                && path
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("bsp"))
            {
                self.add_loose_map(path);
                continue;
            }
            if !path.is_file()
                || !path
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("pk3"))
            {
                continue;
            }
            match qf_content::bsp::list_pk3_bsp_entries(&path) {
                Ok(entries) => {
                    for entry in entries.into_iter().filter(|entry| safe_map_entry(entry)) {
                        let name = Path::new(&entry)
                            .file_stem()
                            .and_then(|name| name.to_str())
                            .unwrap_or(&entry)
                            .to_owned();
                        self.maps.push(MapChoice {
                            input: path.clone(),
                            entry: Some(entry),
                            name,
                        });
                    }
                }
                Err(error) => self
                    .errors
                    .push(format!("Cannot inspect {}: {error}", path.display())),
            }
        }

        let maps_dir = root.join("maps");
        match std::fs::read_dir(&maps_dir) {
            Ok(entries) => {
                for entry in entries {
                    match entry {
                        Ok(entry) => {
                            let path = entry.path();
                            if path.is_file()
                                && path
                                    .extension()
                                    .is_some_and(|extension| extension.eq_ignore_ascii_case("bsp"))
                            {
                                self.add_loose_map(path);
                            }
                        }
                        Err(error) => self.errors.push(format!(
                            "Cannot read an entry in {}: {error}",
                            maps_dir.display()
                        )),
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => self
                .errors
                .push(format!("Cannot scan {}: {error}", maps_dir.display())),
        }
    }

    fn add_loose_map(&mut self, input: PathBuf) {
        if let Some(name) = input
            .file_stem()
            .and_then(|name| name.to_str())
            .map(str::to_owned)
        {
            self.maps.push(MapChoice {
                input,
                entry: None,
                name,
            });
        } else {
            self.errors
                .push(format!("Map has no usable name: {}", input.display()));
        }
    }
}

fn safe_map_entry(entry: &str) -> bool {
    !entry.contains('\\')
        && entry
            .split('/')
            .all(|component| !component.is_empty() && component != "." && component != "..")
}

pub(crate) struct CatalogWorker {
    result: Receiver<MapCatalog>,
}

impl CatalogWorker {
    pub fn start(defaults: Vec<PathBuf>, explicit: Vec<PathBuf>) -> Result<Self, String> {
        let (sender, result) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("qf-client-map-catalog".into())
            .spawn(move || {
                let catalog = MapCatalog::scan(&defaults, &explicit);
                let _ = sender.send(catalog);
            })
            .map_err(|error| format!("Cannot start map scan: {error}"))?;
        Ok(Self { result })
    }

    pub fn try_take(&self) -> Option<Result<MapCatalog, String>> {
        match self.result.try_recv() {
            Ok(catalog) => Some(Ok(catalog)),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err("Map scan terminated unexpectedly".into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalogs_loose_maps_and_reports_invalid_content() {
        let root = std::env::temp_dir().join(format!(
            "qf-map-catalog-{}-{:?}",
            std::process::id(),
            thread::current().id()
        ));
        std::fs::create_dir_all(root.join("maps")).unwrap();
        std::fs::write(root.join("maps").join("Arena.bsp"), b"map").unwrap();
        std::fs::write(root.join("broken.pk3"), b"not a zip").unwrap();
        let catalog = MapCatalog::scan(&[], &[root.clone(), root.clone()]);
        assert_eq!(catalog.maps.len(), 1);
        assert_eq!(catalog.maps[0].name, "Arena");
        assert!(catalog.maps[0].entry.is_none());
        assert_eq!(catalog.errors.len(), 1);
        assert!(catalog.errors[0].contains("broken.pk3"));
        let missing = MapCatalog::scan(&[], &[root.join("missing")]);
        assert_eq!(missing.errors.len(), 1);
        assert!(missing.errors[0].contains("missing"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_unsafe_archive_paths() {
        assert!(safe_map_entry("Maps/Arena.BSP"));
        assert!(!safe_map_entry("maps/../arena.bsp"));
        assert!(!safe_map_entry("maps\\arena.bsp"));
    }
}
