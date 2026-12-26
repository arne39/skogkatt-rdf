//! Turtle files as a readable copy of the store, one per graph.
//!
//! The store stays authoritative. [`Store::rebuild`] creates a new one from the
//! files and reaches the state of the last export.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::store::{Snapshot, Store, StoreError};
use crate::turtle::{self, TurtleError};

/// Lists all files of an export. It is written last, so files of different
/// states are noticed.
pub const MANIFEST: &str = "manifest.json";

const FORMAT: u32 = 1;

/// Why an export or a rebuild failed.
#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    /// The store could not be read or written.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// A file could not be read or written.
    #[error("{path}: {error}")]
    File {
        /// The file.
        path: PathBuf,
        /// The cause.
        error: io::Error,
    },
    /// A file is not valid Turtle.
    #[error("{path}: {error}")]
    Turtle {
        /// The file.
        path: PathBuf,
        /// The cause.
        error: TurtleError,
    },
    /// The manifest is damaged or from another version.
    #[error("{0} is not a manifest that this version can read")]
    Manifest(PathBuf),
    /// The file is not the one that the export wrote.
    #[error("{0} was changed after the export or belongs to another one")]
    Mismatch(PathBuf),
    /// Only a new store can be rebuilt.
    #[error("the store already contains data")]
    NotEmpty,
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    format: u32,
    /// The version of the data in the store that wrote the files.
    data_version: u64,
    /// Graph IRI to file.
    graphs: BTreeMap<String, File>,
}

#[derive(Serialize, Deserialize)]
struct File {
    file: String,
    blake3: String,
}

/// Writes all graphs of `snapshot` except the inferred ones to `directory`,
/// one Turtle file each. Unchanged files are not touched, and files of graphs
/// that became empty are deleted.
///
/// # Errors
///
/// Fails if the store cannot be read or a file cannot be written.
pub fn write(snapshot: &Snapshot, directory: &Path) -> Result<(), ExportError> {
    fs::create_dir_all(directory).map_err(at(directory))?;
    let previous = match read_manifest(directory) {
        Ok(manifest) => manifest.graphs,
        // A damaged manifest is replaced.
        Err(ExportError::Manifest(_)) => BTreeMap::new(),
        Err(ExportError::File { error, .. }) if error.kind() == io::ErrorKind::NotFound => {
            BTreeMap::new()
        }
        Err(error) => return Err(error),
    };

    let mut graphs = BTreeMap::new();
    let mut names = std::collections::HashSet::new();
    let mut written = Vec::new();
    for iri in snapshot.explicit_graphs()? {
        let data = snapshot.graph(&iri)?;
        if data.rdf_row_count() == 0 {
            continue;
        }
        let text = format!("# Graph <{iri}>\n{}", turtle::write(&data));
        let mut name = file_name(&iri, false);
        if !names.insert(name.to_lowercase()) {
            name = file_name(&iri, true);
            names.insert(name.to_lowercase());
        }
        let hash = blake3::hash(text.as_bytes()).to_hex().to_string();
        let path = directory.join(&name);
        let unchanged = fs::read(&path).is_ok_and(|old| old == text.as_bytes());
        if !unchanged {
            written.push((write_temporary(&path, text.as_bytes())?, path));
        }
        let file = File {
            file: name,
            blake3: hash,
        };
        graphs.insert(iri, file);
    }
    for (temporary, path) in written {
        fs::rename(temporary, &path).map_err(at(&path))?;
    }
    let manifest = Manifest {
        format: FORMAT,
        data_version: snapshot.version()?,
        graphs,
    };
    let mut text = serde_json::to_string_pretty(&manifest).expect("strings and numbers only");
    text.push('\n');
    let path = directory.join(MANIFEST);
    let temporary = write_temporary(&path, text.as_bytes())?;
    fs::rename(temporary, &path).map_err(at(&path))?;
    for old in previous.into_values().map(|file| file.file) {
        if is_plain_name(&old) && !names.contains(&old.to_lowercase()) {
            let path = directory.join(old);
            match fs::remove_file(&path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    return Err(ExportError::File { path, error });
                }
                _ => {}
            }
        }
    }
    // Makes the renames durable.
    fs::File::open(directory)
        .and_then(|directory| directory.sync_all())
        .map_err(at(directory))
}

/// The version of the data that the files in `directory` contain, if any.
#[must_use]
pub fn exported_version(directory: &Path) -> Option<u64> {
    read_manifest(directory).ok().map(|m| m.data_version)
}

impl Store {
    /// Creates a store in `path` from the files that an export wrote to
    /// `directory`, including the whole history. Inferences are not part of an
    /// export and have to be computed again.
    ///
    /// # Errors
    ///
    /// Fails if `path` already contains data, or if a file is missing or
    /// differs from the export.
    pub fn rebuild(path: impl AsRef<Path>, directory: &Path) -> Result<Self, ExportError> {
        let manifest = read_manifest(directory)?;
        let mut graphs = Vec::new();
        for (iri, File { file, blake3 }) in manifest.graphs {
            if !is_plain_name(&file) {
                return Err(ExportError::Manifest(directory.join(MANIFEST)));
            }
            let path = directory.join(file);
            let text = fs::read(&path).map_err(at(&path))?;
            if blake3::hash(&text).to_hex().as_str() != blake3 {
                return Err(ExportError::Mismatch(path));
            }
            let text = String::from_utf8(text).map_err(|_| ExportError::Mismatch(path.clone()))?;
            let data = turtle::parse(&text).map_err(|error| ExportError::Turtle { path, error })?;
            graphs.push((iri, data));
        }
        let store = Self::open(path)?;
        let snapshot = store.snapshot()?;
        if snapshot.version()? != 0 || !snapshot.explicit_graphs()?.is_empty() {
            return Err(ExportError::NotEmpty);
        }
        store.fill(&graphs)?;
        Ok(store)
    }
}

fn at(path: &Path) -> impl FnOnce(io::Error) -> ExportError {
    let path = path.to_owned();
    move |error| ExportError::File { path, error }
}

fn read_manifest(directory: &Path) -> Result<Manifest, ExportError> {
    let path = directory.join(MANIFEST);
    let text = fs::read(&path).map_err(at(&path))?;
    match serde_json::from_slice::<Manifest>(&text) {
        Ok(manifest) if manifest.format == FORMAT => Ok(manifest),
        _ => Err(ExportError::Manifest(path)),
    }
}

fn write_temporary(path: &Path, content: &[u8]) -> Result<PathBuf, ExportError> {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    let temporary = PathBuf::from(temporary);
    fs::File::create(&temporary)
        .and_then(|mut file| {
            file.write_all(content)?;
            file.sync_all()
        })
        .map_err(at(&temporary))?;
    Ok(temporary)
}

/// Whether `name` stays inside the directory.
fn is_plain_name(name: &str) -> bool {
    name.ends_with(".ttl") && !name.contains(['/', '\\', ':']) && !name.starts_with('.')
}

/// A readable file name for a graph.
fn file_name(iri: &str, unique: bool) -> String {
    const LONGEST: usize = 120;
    let mut name: String = iri
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let long = name.len() > LONGEST;
    name.truncate(LONGEST);
    if unique || long {
        name.push('-');
        name.push_str(&blake3::hash(iri.as_bytes()).to_hex()[..12]);
    }
    name + ".ttl"
}
