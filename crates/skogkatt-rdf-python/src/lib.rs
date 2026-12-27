//! The native part of the Python package. `python/skogkatt_rdf/__init__.py`
//! turns its tuples into objects.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use purrdf::{RdfDataset, RdfTextDirection, SparqlResult, TermBox, TermValue};
use pyo3::create_exception;
use pyo3::exceptions::{PyException, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyString, PyTuple};
use skogkatt_rdf::export::ExportError;
use skogkatt_rdf::inference::InferenceOptions;
use skogkatt_rdf::service::{Config, Service, ServiceError, Timing};
use skogkatt_rdf::store::{Activity, Snapshot, Statement, Store, StoreError, Transaction};
use skogkatt_rdf::turtle;

create_exception!(
    _native,
    SkogkattError,
    PyException,
    "Any error of the store."
);
create_exception!(
    _native,
    InvalidError,
    SkogkattError,
    "Data, a query or an argument is not valid."
);
create_exception!(
    _native,
    ConflictError,
    SkogkattError,
    "The change does not fit to the current state."
);
create_exception!(
    _native,
    QueryTimeout,
    SkogkattError,
    "A query took too long."
);

fn store_error(error: StoreError) -> PyErr {
    let message = error.to_string();
    match error {
        StoreError::BlankNode(_)
        | StoreError::Managed(_)
        | StoreError::Invalid(_)
        | StoreError::Query(_) => InvalidError::new_err(message),
        StoreError::SharedPart { .. }
        | StoreError::NoRevision { .. }
        | StoreError::NothingToPublish(_) => ConflictError::new_err(message),
        StoreError::Timeout => QueryTimeout::new_err(message),
        StoreError::Read(_) | StoreError::Format(_) | StoreError::Locked(_) => {
            SkogkattError::new_err(message)
        }
    }
}

fn service_error(error: ServiceError) -> PyErr {
    match error {
        ServiceError::Store(error) => store_error(error),
        error => SkogkattError::new_err(error.to_string()),
    }
}

fn export_error(error: ExportError) -> PyErr {
    match error {
        ExportError::Store(error) => store_error(error),
        error => SkogkattError::new_err(error.to_string()),
    }
}

fn parse(text: &str) -> PyResult<Arc<RdfDataset>> {
    turtle::parse(text).map_err(|error| InvalidError::new_err(error.to_string()))
}

/// A term as a tuple: `("iri", iri)`, `("literal", text, datatype, language,
/// direction)` or `("triple", s, p, o)`.
struct Term(TermValue);

impl<'a, 'py> FromPyObject<'a, 'py> for Term {
    type Error = PyErr;

    fn extract(object: Borrowed<'a, 'py, PyAny>) -> PyResult<Self> {
        let tuple = object.cast::<PyTuple>()?;
        let kind: String = tuple.get_item(0)?.extract()?;
        Ok(Self(match kind.as_str() {
            "iri" => TermValue::Iri(tuple.get_item(1)?.extract()?),
            "literal" => {
                let direction: Option<String> = tuple.get_item(4)?.extract()?;
                TermValue::Literal {
                    lexical_form: tuple.get_item(1)?.extract()?,
                    datatype: tuple.get_item(2)?.extract()?,
                    language: tuple.get_item(3)?.extract()?,
                    direction: match direction.as_deref() {
                        None => None,
                        Some("ltr") => Some(RdfTextDirection::Ltr),
                        Some("rtl") => Some(RdfTextDirection::Rtl),
                        Some(other) => {
                            let message = format!("the direction is ltr or rtl, not {other}");
                            return Err(PyValueError::new_err(message));
                        }
                    },
                }
            }
            "triple" => {
                let part = |index| -> PyResult<TermBox> {
                    let Term(term) = tuple.get_item(index)?.extract()?;
                    Ok(TermBox::new(term))
                };
                TermValue::Triple {
                    s: part(1)?,
                    p: part(2)?,
                    o: part(3)?,
                }
            }
            other => return Err(PyValueError::new_err(format!("unknown term {other}"))),
        }))
    }
}

fn to_python<'py>(py: Python<'py>, term: &TermValue) -> PyResult<Bound<'py, PyTuple>> {
    match term {
        TermValue::Iri(iri) => ("iri", iri).into_pyobject(py),
        TermValue::Blank { label, .. } => ("blank", label).into_pyobject(py),
        TermValue::Literal {
            lexical_form,
            datatype,
            language,
            direction,
        } => {
            let direction = direction.map(|direction| match direction {
                RdfTextDirection::Ltr => "ltr",
                RdfTextDirection::Rtl => "rtl",
            });
            ("literal", lexical_form, datatype, language, direction).into_pyobject(py)
        }
        TermValue::Triple { s, p, o } => (
            "triple",
            to_python(py, s)?,
            to_python(py, p)?,
            to_python(py, o)?,
        )
            .into_pyobject(py),
    }
}

fn statements<'py>(
    py: Python<'py>,
    statements: &[Statement],
) -> PyResult<Vec<Bound<'py, PyTuple>>> {
    statements
        .iter()
        .map(|statement| {
            (
                &statement.graph,
                to_python(py, &statement.subject)?,
                to_python(py, &statement.predicate)?,
                to_python(py, &statement.object)?,
            )
                .into_pyobject(py)
        })
        .collect()
}

/// One step of a transaction, checked as far as possible without the store.
enum Step {
    Add(TermValue, TermValue, TermValue),
    Remove(TermValue, TermValue, TermValue),
    Load(Arc<RdfDataset>),
    Unload(Arc<RdfDataset>),
    Replace(Arc<RdfDataset>),
    ReplaceObject(String, Arc<RdfDataset>),
}

impl<'a, 'py> FromPyObject<'a, 'py> for Step {
    type Error = PyErr;

    fn extract(object: Borrowed<'a, 'py, PyAny>) -> PyResult<Self> {
        let tuple = object.cast::<PyTuple>()?;
        let kind: String = tuple.get_item(0)?.extract()?;
        let term = |index| -> PyResult<TermValue> {
            let Term(term) = tuple.get_item(index)?.extract()?;
            Ok(term)
        };
        let document = |index| parse(tuple.get_item(index)?.cast::<PyString>()?.to_str()?);
        Ok(match kind.as_str() {
            "add" => Self::Add(term(1)?, term(2)?, term(3)?),
            "remove" => Self::Remove(term(1)?, term(2)?, term(3)?),
            "load" => Self::Load(document(1)?),
            "unload" => Self::Unload(document(1)?),
            "replace" => Self::Replace(document(1)?),
            "replace_object" => Self::ReplaceObject(tuple.get_item(1)?.extract()?, document(2)?),
            other => return Err(PyValueError::new_err(format!("unknown step {other}"))),
        })
    }
}

impl Step {
    fn apply(&self, transaction: &mut Transaction<'_>, graph: &str) -> Result<(), StoreError> {
        match self {
            Self::Add(s, p, o) => transaction.add(graph, s, p, o),
            Self::Remove(s, p, o) => transaction.remove(graph, s, p, o),
            Self::Load(data) => transaction.load(graph, data),
            Self::Unload(data) => transaction.unload(graph, data),
            Self::Replace(data) => transaction.replace_graph(graph, data),
            Self::ReplaceObject(object, data) => transaction.replace_object(graph, object, data),
        }
    }
}

/// Seconds, or `None` for never.
type Seconds = Option<f64>;

fn duration(seconds: f64) -> PyResult<Duration> {
    Duration::try_from_secs_f64(seconds).map_err(|error| PyValueError::new_err(error.to_string()))
}

fn timing(quiet: Seconds, max_wait: f64) -> PyResult<Option<Timing>> {
    let max_wait = duration(max_wait)?;
    quiet
        .map(|quiet| {
            let quiet = duration(quiet)?;
            Ok(Timing { quiet, max_wait })
        })
        .transpose()
}

type ActivityTuple = (String, String, String, Option<String>);
type OriginTuple = (
    String,
    String,
    Option<String>,
    ActivityTuple,
    Option<ActivityTuple>,
);
type StatementTuples<'py> = Vec<Bound<'py, PyTuple>>;

fn activity(activity: Activity) -> ActivityTuple {
    (
        activity.iri,
        activity.author,
        activity.time,
        activity.reason,
    )
}

/// An open store with its background thread. `None` after closing.
#[pyclass(frozen)]
struct NativeStore(Mutex<Option<Arc<Service>>>);

impl NativeStore {
    /// Runs `work` without holding the interpreter.
    fn with<T: Send>(
        &self,
        py: Python<'_>,
        work: impl FnOnce(&Service) -> Result<T, ServiceError> + Send,
    ) -> PyResult<T> {
        let service = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or_else(|| SkogkattError::new_err("the store is closed"))?;
        // The last owner waits for the background thread.
        py.detach(move || work(&service)).map_err(service_error)
    }

    fn read<T: Send>(
        &self,
        py: Python<'_>,
        work: impl FnOnce(&Snapshot) -> Result<T, StoreError> + Send,
    ) -> PyResult<T> {
        self.with(py, |service| Ok(work(&service.store().snapshot()?)?))
    }
}

#[pymethods]
impl NativeStore {
    #[new]
    #[expect(clippy::too_many_arguments, reason = "keyword arguments in Python")]
    fn new(
        py: Python<'_>,
        path: PathBuf,
        ontology_files: Vec<PathBuf>,
        shapes_files: Vec<PathBuf>,
        shapes_graphs: Vec<String>,
        infer_after: Seconds,
        infer_at_latest: f64,
        max_rounds: usize,
        export_directory: Option<PathBuf>,
        export_after: Seconds,
        export_at_latest: f64,
    ) -> PyResult<Self> {
        let config = Config {
            ontology_files,
            shapes_files,
            shapes_graphs,
            inference: timing(infer_after, infer_at_latest)?,
            inference_options: InferenceOptions { max_rounds },
            export_directory,
            export: timing(export_after, export_at_latest)?,
        };
        py.detach(|| Service::start(Store::open(path)?, config))
            .map(|service| Self(Mutex::new(Some(Arc::new(service)))))
            .map_err(service_error)
    }

    #[staticmethod]
    fn rebuild(py: Python<'_>, path: PathBuf, directory: PathBuf) -> PyResult<()> {
        py.detach(|| Store::rebuild(path, &directory).map(drop))
            .map_err(export_error)
    }

    fn close(&self, py: Python<'_>) {
        let service = self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
        py.detach(move || drop(service));
    }

    fn change(
        &self,
        py: Python<'_>,
        graph: &str,
        steps: Vec<Step>,
        author: &str,
        reason: Option<&str>,
    ) -> PyResult<(usize, usize)> {
        self.with(py, |service| {
            let mut transaction = service.store().transaction(author, reason)?;
            for step in &steps {
                step.apply(&mut transaction, graph)?;
            }
            let summary = transaction.commit()?;
            Ok((summary.added, summary.removed))
        })
    }

    fn revert(
        &self,
        py: Python<'_>,
        object: &str,
        number: u64,
        author: &str,
        reason: Option<&str>,
    ) -> PyResult<(usize, usize)> {
        self.with(py, |service| {
            let mut transaction = service.store().transaction(author, reason)?;
            transaction.revert(object, number)?;
            let summary = transaction.commit()?;
            Ok((summary.added, summary.removed))
        })
    }

    fn publish(
        &self,
        py: Python<'_>,
        objects: Vec<String>,
        author: &str,
        reason: Option<&str>,
    ) -> PyResult<()> {
        self.with(py, |service| {
            let objects: Vec<&str> = objects.iter().map(String::as_str).collect();
            Ok(service.store().publish(&objects, author, reason)?)
        })
    }

    fn query<'py>(
        &self,
        py: Python<'py>,
        sparql: &str,
        timeout: Seconds,
    ) -> PyResult<Bound<'py, PyAny>> {
        let limit = timeout.map(duration).transpose()?;
        let result = self.read(py, |snapshot| match limit {
            Some(limit) => snapshot.query_within(sparql, limit),
            None => snapshot.query(sparql),
        })?;
        match result {
            SparqlResult::Boolean(answer) => Ok(PyBool::new(py, answer).to_owned().into_any()),
            SparqlResult::Graph(graph) => {
                let text = py.detach(|| turtle::write(&graph));
                Ok(PyString::new(py, &text).into_any())
            }
            SparqlResult::Solutions {
                variables, rows, ..
            } => {
                let rows = rows
                    .iter()
                    .map(|row| {
                        row.iter()
                            .map(|term| term.as_ref().map(|term| to_python(py, term)).transpose())
                            .collect::<PyResult<Vec<_>>>()
                    })
                    .collect::<PyResult<Vec<_>>>()?;
                Ok((variables, rows).into_pyobject(py)?.into_any())
            }
        }
    }

    fn graphs(&self, py: Python<'_>) -> PyResult<Vec<String>> {
        self.read(py, Snapshot::explicit_graphs)
    }

    fn turtle(&self, py: Python<'_>, graph: &str) -> PyResult<String> {
        self.read(py, |snapshot| Ok(turtle::write(&*snapshot.graph(graph)?)))
    }

    fn revisions(&self, py: Python<'_>, object: &str) -> PyResult<Vec<(String, u64, bool)>> {
        let revisions = self.read(py, |snapshot| snapshot.revisions(object))?;
        Ok(revisions
            .into_iter()
            .map(|r| (r.iri, r.number, r.published))
            .collect())
    }

    fn state<'py>(
        &self,
        py: Python<'py>,
        object: &str,
        number: u64,
    ) -> PyResult<StatementTuples<'py>> {
        let state = self.read(py, |snapshot| snapshot.state(object, number))?;
        statements(py, &state)
    }

    fn published_state<'py>(
        &self,
        py: Python<'py>,
        object: &str,
    ) -> PyResult<Option<(u64, StatementTuples<'py>)>> {
        self.read(py, |snapshot| snapshot.published_state(object))?
            .map(|(number, state)| Ok((number, statements(py, &state)?)))
            .transpose()
    }

    fn diff<'py>(
        &self,
        py: Python<'py>,
        object: &str,
        old: u64,
        new: u64,
    ) -> PyResult<(StatementTuples<'py>, StatementTuples<'py>)> {
        let diff = self.read(py, |snapshot| snapshot.diff(object, old, new))?;
        Ok((statements(py, &diff.removed)?, statements(py, &diff.added)?))
    }

    fn reifier(
        &self,
        py: Python<'_>,
        graph: &str,
        s: Term,
        p: Term,
        o: Term,
    ) -> PyResult<Option<String>> {
        self.read(py, |snapshot| snapshot.reifier(graph, &s.0, &p.0, &o.0))
    }

    fn origins(
        &self,
        py: Python<'_>,
        graph: &str,
        s: Term,
        p: Term,
        o: Term,
    ) -> PyResult<Vec<OriginTuple>> {
        let origins = self.read(py, |snapshot| snapshot.origins(graph, &s.0, &p.0, &o.0))?;
        Ok(origins
            .into_iter()
            .map(|origin| {
                (
                    origin.reifier,
                    origin.valid_from,
                    origin.valid_until,
                    activity(origin.added),
                    origin.removed.map(activity),
                )
            })
            .collect())
    }

    /// The status as JSON.
    fn status(&self, py: Python<'_>) -> PyResult<String> {
        let status = self.with(py, Service::status)?;
        Ok(serde_json::to_string(&status).expect("strings and numbers only"))
    }

    fn infer_now(&self, py: Python<'_>) -> PyResult<String> {
        let status = self.with(py, Service::infer_now)?;
        Ok(serde_json::to_string(&status).expect("strings and numbers only"))
    }

    fn export_now(&self, py: Python<'_>) -> PyResult<()> {
        self.with(py, Service::export_now)
    }
}

#[pymodule]
fn _native(module: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = module.py();
    module.add_class::<NativeStore>()?;
    module.add("SkogkattError", py.get_type::<SkogkattError>())?;
    module.add("InvalidError", py.get_type::<InvalidError>())?;
    module.add("ConflictError", py.get_type::<ConflictError>())?;
    module.add("QueryTimeout", py.get_type::<QueryTimeout>())
}
