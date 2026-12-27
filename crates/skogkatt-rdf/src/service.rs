//! Keeps the inferred graphs, the report and the Turtle files up to date.
//!
//! A [`Service`] owns a store and one background thread. The thread waits until
//! the data has been quiet for a while and then computes everything again.

use std::collections::BTreeSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use purrdf::shapes::engine::validate_dataset;
use purrdf::shapes::report::ValidationReport;
use purrdf::shapes::shapes::{Path as ShapePath, Shapes, from_dataset};
use purrdf::{DatasetView, GraphMatch, RdfDataset, TermRef, parse_dataset};
use serde::{Deserialize, Serialize};

use crate::export::{self, ExportError};
use crate::inference::{InferenceError, InferenceOptions, Inferred, infer};
use crate::store::{Snapshot, Store, StoreError};
use crate::vocab;

/// The author of changes that follow from the ontology files.
pub const FILES_AUTHOR: &str = "urn:sk:agent:files";

/// How many violations a report lists. It always counts all of them.
pub const LISTED_VIOLATIONS: usize = 10_000;

/// When the background thread starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    /// How long there must be no further change.
    pub quiet: Duration,
    /// How long changes wait at most if they keep coming.
    pub max_wait: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            quiet: Duration::from_secs(30),
            max_wait: Duration::from_secs(300),
        }
    }
}

/// What a [`Service`] does, and with which rules.
#[derive(Debug, Clone, Default)]
pub struct Config {
    /// Files with ontologies. Ontologies in data graphs always count.
    ///
    /// The format follows from the extension: `.nt`, `.rdf`, `.owl` and `.xml`
    /// for RDF/XML, Turtle otherwise. `owl:imports` is not followed.
    pub ontology_files: Vec<PathBuf>,
    /// Files with SHACL shapes and rules.
    pub shapes_files: Vec<PathBuf>,
    /// Data graphs with SHACL shapes and rules.
    pub shapes_graphs: Vec<String>,
    /// When to compute the inferences. Without it, only
    /// [`Service::infer_now`] does.
    pub inference: Option<Timing>,
    /// Limits of one computation.
    pub inference_options: InferenceOptions,
    /// Where to write the Turtle files.
    pub export_directory: Option<PathBuf>,
    /// When to write them. Without it, only [`Service::export_now`] does.
    pub export: Option<Timing>,
}

/// Why a [`Service`] could not do what was asked.
#[derive(Debug, thiserror::Error)]
pub enum ServiceError {
    /// The store could not be read or written.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// An ontology or shapes file could not be read.
    #[error("{path}: {message}")]
    File {
        /// The file.
        path: PathBuf,
        /// The cause.
        message: String,
    },
    /// The export failed.
    #[error(transparent)]
    Export(#[from] ExportError),
    /// The service has no export directory.
    #[error("no export directory is configured")]
    NoExport,
    /// The background thread could not be started or has ended.
    #[error("the background thread is not running: {0}")]
    Stopped(String),
}

/// Why a computation gave no new inferences, or no list of violations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FailureKind {
    /// The data contradicts the ontology.
    Contradiction,
    /// The reasoners did not settle within the allowed rounds.
    NoFixpoint,
    /// The shapes, the rules or the files are unusable.
    Rules,
    /// The inferences are new, but the data could not be validated.
    Validation,
    /// Anything else.
    Internal,
}

/// A failed computation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    /// The category.
    pub kind: FailureKind,
    /// The details.
    pub message: String,
}

/// One result of validating the data. Terms are in Turtle syntax.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Violation {
    /// The IRI of the severity, such as `sh:Violation`.
    pub severity: String,
    /// The node that was checked.
    pub focus_node: String,
    /// The property path, as in SPARQL.
    pub path: Option<String>,
    /// The offending value.
    pub value: Option<String>,
    /// The kind of constraint, an IRI.
    pub constraint: String,
    /// The shape with the constraint.
    pub shape: String,
    /// The messages of the shape.
    pub messages: Vec<String>,
}

/// The outcome of the last computation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    /// When it ended, as `xsd:dateTime`.
    pub finished_at: String,
    /// How long it took.
    pub duration_ms: u64,
    /// Rounds until the reasoners settled, or 0 after a failure.
    pub rounds: usize,
    /// Why there are no new inferences or violations.
    pub failure: Option<Failure>,
    /// Whether the data conforms to the shapes. `None` if it was not validated.
    pub conforms: Option<bool>,
    /// The number of violations, warnings and notes.
    pub violation_count: usize,
    /// The first [`LISTED_VIOLATIONS`] of them.
    pub violations: Vec<Violation>,
}

/// The state of the inferred graphs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    /// Whether the inferred graphs belong to older data or rules.
    pub stale: bool,
    /// Whether a computation is running.
    pub running: bool,
    /// The outcome of the last computation, if there was one.
    pub report: Option<Report>,
    /// Why the last automatic export failed.
    pub export_error: Option<String>,
}

/// What the store keeps next to the inferred graphs.
#[derive(Serialize, Deserialize)]
struct Record {
    /// The input of the current inferred graphs.
    basis: Option<Basis>,
    report: Report,
}

/// The input of a computation.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Basis {
    data_version: u64,
    rules: String,
}

enum Message {
    Changed(Instant),
    Infer(Sender<Result<(), StoreError>>),
    Export(Sender<Result<(), ServiceError>>),
    Stop,
}

#[derive(Default)]
struct Shared {
    running: bool,
    export_error: Option<String>,
}

/// A store whose inferences and files follow the data.
pub struct Service {
    store: Arc<Store>,
    config: Arc<Config>,
    shared: Arc<Mutex<Shared>>,
    worker: Sender<Message>,
    thread: Option<JoinHandle<()>>,
}

impl Service {
    /// Starts the background thread. Changes from before that were not
    /// processed yet count as new.
    ///
    /// Part properties from the ontology files are declared in the store
    /// before this function returns.
    ///
    /// # Errors
    ///
    /// Fails if an ontology file cannot be read or contradicts the data about
    /// parts, or if the store cannot be read.
    pub fn start(store: Store, config: Config) -> Result<Self, ServiceError> {
        let store = Arc::new(store);
        let config = Arc::new(config);
        let shared = Arc::new(Mutex::new(Shared::default()));
        let files = Files::read(&config)?;
        declare_parts(&store, &files.ontology)?;

        let (worker, messages) = mpsc::channel();
        let sender = worker.clone();
        store.notify(move || {
            // Without a receiver there is nothing to update.
            let _ = sender.send(Message::Changed(Instant::now()));
        });
        let worker_state = Worker {
            store: store.clone(),
            config: config.clone(),
            shared: shared.clone(),
        };
        let thread = std::thread::Builder::new()
            .name("skogkatt-rdf".to_owned())
            .spawn(move || worker_state.run(&messages))
            .map_err(|error| ServiceError::Stopped(error.to_string()))?;
        Ok(Self {
            store,
            config,
            shared,
            worker,
            thread: Some(thread),
        })
    }

    /// The store. Every change to it is noticed.
    #[must_use]
    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Computes the inferences and the report now, even if nothing changed,
    /// and waits for the result. A contradiction is not an error here but part
    /// of the report.
    ///
    /// # Errors
    ///
    /// Fails if the store cannot be read or written.
    pub fn infer_now(&self) -> Result<Status, ServiceError> {
        self.ask(Message::Infer)??;
        self.status()
    }

    /// Writes the Turtle files now and waits until they are complete.
    ///
    /// # Errors
    ///
    /// Fails without an export directory, or if a file cannot be written.
    pub fn export_now(&self) -> Result<(), ServiceError> {
        self.ask(Message::Export)?
    }

    /// The state of the inferences and the last report.
    ///
    /// # Errors
    ///
    /// Fails if the store cannot be read.
    pub fn status(&self) -> Result<Status, ServiceError> {
        let snapshot = self.store.snapshot()?;
        let record = read_record(&snapshot)?;
        let basis = Files::read(&self.config)
            .ok()
            .map(|files| files.basis(&self.config, &snapshot))
            .transpose()?;
        let shared = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(Status {
            stale: basis.is_none() || record.as_ref().and_then(|r| r.basis.clone()) != basis,
            running: shared.running,
            report: record.map(|record| record.report),
            export_error: shared.export_error.clone(),
        })
    }

    fn ask<T>(&self, message: impl FnOnce(Sender<T>) -> Message) -> Result<T, ServiceError> {
        let stopped = || ServiceError::Stopped("it ended early".to_owned());
        let (answer, receiver) = mpsc::channel();
        self.worker.send(message(answer)).map_err(|_| stopped())?;
        receiver.recv().map_err(|_| stopped())
    }
}

impl Drop for Service {
    /// Waits for a running computation. Changes that were not processed yet
    /// are processed after the next start.
    fn drop(&mut self) {
        let _ = self.worker.send(Message::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Decides when collected changes are due.
struct Debounce {
    timing: Option<Timing>,
    /// The first and the last change.
    pending: Option<(Instant, Instant)>,
}

impl Debounce {
    fn new(timing: Option<Timing>) -> Self {
        Self {
            timing,
            pending: None,
        }
    }

    fn changed(&mut self, at: Instant) {
        let first = self.pending.map_or(at, |(first, _)| first);
        self.pending = Some((first, at));
    }

    fn due(&self) -> Option<Instant> {
        let (timing, (first, last)) = (self.timing?, self.pending?);
        Some((last + timing.quiet).min(first + timing.max_wait))
    }

    /// Whether the changes are due. They count as processed then.
    fn take(&mut self, now: Instant) -> bool {
        let due = self.due().is_some_and(|due| due <= now);
        if due {
            self.pending = None;
        }
        due
    }
}

struct Worker {
    store: Arc<Store>,
    config: Arc<Config>,
    shared: Arc<Mutex<Shared>>,
}

impl Worker {
    fn run(&self, messages: &Receiver<Message>) {
        let mut inference = Debounce::new(self.config.inference);
        let directory = self.config.export_directory.as_deref();
        let mut export = Debounce::new(directory.and(self.config.export));
        let now = Instant::now();
        if self.needs_inference() {
            inference.changed(now);
        }
        if self.needs_export() {
            export.changed(now);
        }
        loop {
            let due = [inference.due(), export.due()].into_iter().flatten().min();
            let message = match due {
                Some(due) => messages.recv_timeout(due.saturating_duration_since(Instant::now())),
                None => messages.recv().map_err(RecvTimeoutError::from),
            };
            match message {
                Ok(Message::Changed(at)) => {
                    inference.changed(at);
                    export.changed(at);
                    // More changes may be waiting, which postpones the start.
                    continue;
                }
                Ok(Message::Infer(answer)) => {
                    inference.pending = None;
                    let _ = answer.send(self.infer());
                }
                Ok(Message::Export(answer)) => {
                    export.pending = None;
                    let _ = answer.send(self.export());
                }
                Ok(Message::Stop) | Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => {}
            }
            // The files come first because they take less time.
            if export.take(Instant::now()) && self.needs_export() && self.export().is_err() {
                export.changed(Instant::now());
            }
            if inference.take(Instant::now()) && self.needs_inference() {
                // The status stays stale if the result cannot be stored.
                let _ = self.infer();
            }
        }
    }

    fn needs_inference(&self) -> bool {
        let current = || -> Result<bool, ServiceError> {
            let snapshot = self.store.snapshot()?;
            let basis = Files::read(&self.config)?.basis(&self.config, &snapshot)?;
            let empty = basis.data_version == 0;
            let record = read_record(&snapshot)?;
            Ok(!empty && record.and_then(|record| record.basis) != Some(basis))
        };
        // The computation reports the error.
        current().unwrap_or(true)
    }

    fn needs_export(&self) -> bool {
        let Some(directory) = &self.config.export_directory else {
            return false;
        };
        let version = self.store.snapshot().and_then(|s| s.version());
        version.map_or(true, |version| {
            version != export::exported_version(directory).unwrap_or(0)
        })
    }

    fn export(&self) -> Result<(), ServiceError> {
        let directory = self.config.export_directory.as_deref();
        let directory = directory.ok_or(ServiceError::NoExport)?;
        let result = catch_unwind(AssertUnwindSafe(|| -> Result<(), ServiceError> {
            Ok(export::write(&self.store.snapshot()?, directory)?)
        }))
        .unwrap_or_else(|_| Err(ServiceError::Stopped("the export panicked".to_owned())));
        self.shared().export_error = result.as_ref().err().map(ToString::to_string);
        result
    }

    fn shared(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn infer(&self) -> Result<(), StoreError> {
        self.shared().running = true;
        // A panic in a reasoner must not end the thread.
        let result = catch_unwind(AssertUnwindSafe(|| self.compute()));
        let result = result.unwrap_or_else(|_| {
            let failure = Failure {
                kind: FailureKind::Internal,
                message: "the computation panicked".to_owned(),
            };
            self.keep_inferences(Instant::now(), failure)
        });
        self.shared().running = false;
        result
    }

    fn compute(&self) -> Result<(), StoreError> {
        let start = Instant::now();
        let (basis, computed) = match self.prepare() {
            Ok(input) => {
                let options = self.config.inference_options;
                match infer(&input.explicit, &input.shapes, options) {
                    Ok(inferred) => (input.basis.clone(), (input, inferred)),
                    Err(error) => return self.keep_inferences(start, error.into()),
                }
            }
            Err(Unprepared::Store(error)) => return Err(error),
            Err(Unprepared::Rules(message)) => {
                let kind = FailureKind::Rules;
                return self.keep_inferences(start, Failure { kind, message });
            }
        };
        let (input, inferred) = computed;
        let validated = validate(&input, &inferred);
        let mut report = report(start);
        report.rounds = inferred.rounds.len();
        match validated {
            Ok(result) => {
                report.conforms = Some(result.conforms);
                report.violation_count = result.results.len();
                report.violations = violations(&result);
            }
            Err(message) => {
                let kind = FailureKind::Validation;
                report.failure = Some(Failure { kind, message });
            }
        }
        let record = Record {
            basis: Some(basis),
            report,
        };
        let graphs = Some((&*inferred.owl, &*inferred.shacl));
        self.store
            .finish_inference(graphs, Some(&encode(&record)))?;
        Ok(())
    }

    /// Reports a failure. The inferred graphs stay and become stale.
    fn keep_inferences(&self, start: Instant, failure: Failure) -> Result<(), StoreError> {
        let mut report = report(start);
        report.failure = Some(failure);
        // Even if the input is the same as before, for example because only the
        // limits changed, the graphs are not the result of this computation.
        let record = Record {
            basis: None,
            report,
        };
        self.store.finish_inference(None, Some(&encode(&record)))?;
        Ok(())
    }

    fn prepare(&self) -> Result<Input, Unprepared> {
        let unusable = |error: &dyn std::fmt::Display| Unprepared::Rules(error.to_string());
        let files = Files::read(&self.config).map_err(|error| unusable(&error))?;
        match declare_parts(&self.store, &files.ontology) {
            Err(error @ (StoreError::SharedPart { .. } | StoreError::Invalid(_))) => {
                return Err(unusable(&error));
            }
            result => result?,
        }
        let snapshot = self.store.snapshot()?;
        let basis = files.basis(&self.config, &snapshot)?;

        let explicit = snapshot.explicit()?;
        let mut sources = vec![&*explicit];
        sources.extend(files.ontology.iter().map(|data| &**data));
        let explicit = union(&sources).map_err(|error| unusable(&error))?;

        let graphs = self
            .config
            .shapes_graphs
            .iter()
            .map(|graph| snapshot.graph(graph))
            .collect::<Result<Vec<_>, _>>()?;
        let sources: Vec<&RdfDataset> = files
            .shapes
            .iter()
            .chain(&graphs)
            .map(|data| &**data)
            .collect();
        let shapes = union(&sources)
            .and_then(|data| without(&data, OWL_IMPORTS))
            .map_err(|error| unusable(&error))?;
        let shapes = from_dataset(&Arc::new(shapes)).map_err(|error| unusable(&error))?;
        // purrdf would refuse data that names shapes of its own.
        let explicit = without(&explicit, SHAPES_GRAPH_LINK).map_err(|error| unusable(&error))?;
        Ok(Input {
            basis,
            explicit,
            shapes,
        })
    }
}

const OWL_IMPORTS: &str = "http://www.w3.org/2002/07/owl#imports";
const SHAPES_GRAPH_LINK: &str = "http://www.w3.org/ns/shacl#shapesGraph";

struct Input {
    basis: Basis,
    explicit: RdfDataset,
    shapes: Shapes,
}

enum Unprepared {
    Store(StoreError),
    Rules(String),
}

impl From<StoreError> for Unprepared {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl From<InferenceError> for Failure {
    fn from(error: InferenceError) -> Self {
        let kind = match error {
            InferenceError::Contradiction { .. } => FailureKind::Contradiction,
            InferenceError::NoFixpoint(_) => FailureKind::NoFixpoint,
            InferenceError::Shacl(_) => FailureKind::Rules,
            InferenceError::Owl(_) | InferenceError::Dataset(_) => FailureKind::Internal,
        };
        Self {
            kind,
            message: error.to_string(),
        }
    }
}

/// The content of the configured files.
struct Files {
    ontology: Vec<Arc<RdfDataset>>,
    shapes: Vec<Arc<RdfDataset>>,
    hasher: blake3::Hasher,
}

impl Files {
    fn read(config: &Config) -> Result<Self, ServiceError> {
        let mut hasher = blake3::Hasher::new();
        let mut read = |paths: &[PathBuf]| -> Result<Vec<_>, ServiceError> {
            hasher.update(&paths.len().to_be_bytes());
            paths
                .iter()
                .map(|path| read_file(path, &mut hasher))
                .collect()
        };
        Ok(Self {
            ontology: read(&config.ontology_files)?,
            shapes: read(&config.shapes_files)?,
            hasher,
        })
    }

    fn basis(&self, config: &Config, snapshot: &Snapshot) -> Result<Basis, StoreError> {
        let mut hasher = self.hasher.clone();
        for graph in &config.shapes_graphs {
            hasher.update(graph.as_bytes());
            hasher.update(b"\n");
        }
        Ok(Basis {
            data_version: snapshot.version()?,
            rules: hasher.finalize().to_hex().to_string(),
        })
    }
}

fn read_file(path: &Path, hasher: &mut blake3::Hasher) -> Result<Arc<RdfDataset>, ServiceError> {
    let failed = |message: String| ServiceError::File {
        path: path.to_owned(),
        message,
    };
    let bytes = std::fs::read(path).map_err(|error| failed(error.to_string()))?;
    hasher.update(blake3::hash(&bytes).as_bytes());
    let media_type = match path.extension().and_then(|extension| extension.to_str()) {
        Some("nt") => "application/n-triples",
        Some("rdf" | "owl" | "xml") => "application/rdf+xml",
        _ => "text/turtle",
    };
    parse_dataset(&bytes, media_type, None).map_err(|error| failed(error.to_string()))
}

/// Copies the part properties of the ontology files to the store.
fn declare_parts(store: &Store, ontology: &[Arc<RdfDataset>]) -> Result<(), StoreError> {
    let mut properties = BTreeSet::new();
    for data in ontology {
        let data: &RdfDataset = data;
        let ids = (
            data.term_id_by_iri(vocab::RDF_TYPE),
            data.term_id_by_iri(vocab::PART_PROPERTY),
        );
        let (Some(p), Some(o)) = ids else { continue };
        for quad in data.quads_for_pattern(None, Some(p), Some(o), GraphMatch::Default) {
            if let TermRef::Iri(iri) = data.resolve(quad.s) {
                properties.insert(iri);
            }
        }
    }
    let properties: Vec<&str> = properties.into_iter().collect();
    let reason = "part properties in the ontology files";
    store.declare_parts(&properties, FILES_AUTHOR, Some(reason))?;
    Ok(())
}

fn union(sources: &[&RdfDataset]) -> Result<RdfDataset, String> {
    RdfDataset::union(sources).map_err(|error| error.to_string())
}

/// A copy of `data` without the triples that have the predicate `p`.
fn without(data: &RdfDataset, p: &str) -> Result<RdfDataset, String> {
    use purrdf::RdfDatasetBuilder;
    let Some(p) = data.term_id_by_iri(p) else {
        return union(&[data]);
    };
    let mut builder = RdfDatasetBuilder::new();
    let mut copy = |id| {
        builder
            .intern_owned_term(&data.to_owned_term(id))
            .map_err(|error| error.to_string())
    };
    let mut rows = Vec::new();
    for quad in data.quads().chain(data.annotation_quads()) {
        if quad.p != p {
            rows.push((copy(quad.s)?, Some(copy(quad.p)?), copy(quad.o)?));
        }
    }
    for quad in data.reifier_quads() {
        rows.push((copy(quad.s)?, None, copy(quad.o)?));
    }
    for (s, p, o) in rows {
        match p {
            Some(p) => builder.push_quad(s, p, o, None),
            None => builder.push_reifier(s, o),
        }
        .map_err(|error| error.to_string())?;
    }
    let data = builder.freeze().map_err(|error| error.to_string())?;
    union(&[&data])
}

fn validate(input: &Input, inferred: &Inferred) -> Result<ValidationReport, String> {
    let data = union(&[&input.explicit, &inferred.owl, &inferred.shacl])?;
    validate_dataset(&data, &input.shapes).map_err(|error| error.to_string())
}

fn violations(report: &ValidationReport) -> Vec<Violation> {
    let listed = report.results.iter().take(LISTED_VIOLATIONS);
    listed
        .map(|result| Violation {
            severity: result.severity.iri().to_owned(),
            focus_node: result.focus_node.to_string(),
            path: match (&result.path_structure, &result.result_path) {
                (Some(path), _) => Some(show_path(path)),
                (None, path) => path.as_ref().map(ToString::to_string),
            },
            value: result.value.as_ref().map(ToString::to_string),
            constraint: result.source_constraint_component.as_str().to_owned(),
            shape: result.source_shape.to_string(),
            messages: result
                .messages
                .iter()
                .map(|message| message.value().to_owned())
                .collect(),
        })
        .collect()
}

fn show_path(path: &ShapePath) -> String {
    let join = |paths: &[ShapePath], separator| {
        let paths: Vec<_> = paths.iter().map(show_path).collect();
        format!("({})", paths.join(separator))
    };
    match path {
        ShapePath::Predicate(iri) => format!("<{}>", iri.as_str()),
        ShapePath::Inverse(path) => format!("^{}", show_path(path)),
        ShapePath::Sequence(paths) => join(paths, "/"),
        ShapePath::Alternative(paths) => join(paths, "|"),
        ShapePath::ZeroOrMore(path) => format!("({})*", show_path(path)),
        ShapePath::OneOrMore(path) => format!("({})+", show_path(path)),
        ShapePath::ZeroOrOne(path) => format!("({})?", show_path(path)),
    }
}

fn report(start: Instant) -> Report {
    Report {
        finished_at: jiff::Timestamp::now().to_string(),
        duration_ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
        rounds: 0,
        failure: None,
        conforms: None,
        violation_count: 0,
        violations: Vec::new(),
    }
}

fn encode(record: &Record) -> Vec<u8> {
    serde_json::to_vec(record).expect("strings and numbers only")
}

/// A record of another version counts as missing, which leads to a new
/// computation.
fn read_record(snapshot: &Snapshot) -> Result<Option<Record>, StoreError> {
    let bytes = snapshot.inference_record()?;
    Ok(bytes.and_then(|bytes| serde_json::from_slice(&bytes).ok()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_are_due_after_a_pause_or_the_longest_wait() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut debounce = Debounce::new(Some(Timing::default()));
        assert_eq!(debounce.due(), None);
        debounce.changed(at(0));
        assert_eq!(debounce.due(), Some(at(30)));
        debounce.changed(at(20));
        assert_eq!(debounce.due(), Some(at(50)));
        assert!(!debounce.take(at(49)));
        for second in 21..=290 {
            debounce.changed(at(second));
        }
        assert_eq!(debounce.due(), Some(at(300)));
        assert!(debounce.take(at(300)));
        assert_eq!(debounce.due(), None);
        debounce.changed(at(301));
        assert_eq!(debounce.due(), Some(at(331)));

        let mut never = Debounce::new(None);
        never.changed(at(0));
        assert_eq!(never.due(), None);
    }
}
