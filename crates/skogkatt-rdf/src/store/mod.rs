//! Durable quad store on fjall.
//!
//! All triples live in named graphs. Reading happens on a [`Snapshot`], which
//! purrdf can query directly. Writing happens in a [`Transaction`], one at a
//! time.
//!
//! An object with the type `sk:RevisionedObject` has a history. Its first
//! change opens a revision, which collects all further changes until
//! [`Store::publish`] fixes it. Every triple of the object has a reifier that
//! names the revision it is valid from and, once removed, the revision it is
//! valid until.

mod batch;
mod blank;
mod history;
mod snapshot;
mod term;
mod transaction;

use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use fjall::{Database, Keyspace, KeyspaceCreateOptions};
use purrdf::{RdfDataset, TermValue};

use crate::vocab::RDF_REIFIES;
use batch::Batch;

pub use batch::Summary;
pub use history::{Activity, Diff, Origin, Revision, Statement};
pub use snapshot::{QueryLimits, QueryResult, Snapshot};
pub use term::{NodeId, StoredTerm};
pub use transaction::Transaction;

/// Graphs whose IRI starts like this hold derived triples. They are visible
/// only when a query names them.
pub const INFERRED_PREFIX: &str = "urn:inferred:";
/// The graph with the conclusions of OWL-RL.
pub const OWL_GRAPH: &str = "urn:inferred:owl";
/// The graph with the conclusions of the SHACL rules.
pub const SHACL_GRAPH: &str = "urn:inferred:shacl";

/// Graphs whose IRI starts like this are written by the store only.
pub const MANAGED_PREFIX: &str = "urn:sk:";
/// The graph with all revisions and transactions.
pub const REVISIONS_GRAPH: &str = "urn:sk:revisions";

/// The graph with the part properties that [`Store::declare_parts`] received.
pub const PARTS_GRAPH: &str = "urn:sk:parts";

/// Counts the changes to explicit data.
const VERSION_KEY: &str = "version";
/// The random name of the store.
const ID_KEY: &str = "id";
/// The random name of the current state of the explicit data.
const STATE_KEY: &str = "state";
/// What is known about the inferred graphs.
const INFERENCE_KEY: &str = "inference";

/// The id of `rdf:reifies`, the first term of every store.
const REIFIES: NodeId = NodeId(1);

/// How much of a keyspace may exist only in the journal. Opening a store writes
/// that part again.
const MEMTABLE_BYTES: u64 = 8 << 20;

/// How large the journal may grow, the smallest value fjall accepts. Opening a
/// store reads all of it, including what the keyspaces already contain.
const JOURNAL_BYTES: u64 = 64 << 20;

/// How much table data stays in memory. With fjall's default of 32 MiB a join
/// over 300,000 rows took 18 times as long.
const CACHE_BYTES: u64 = 512 << 20;

const FORMAT_VERSION: &[u8] = b"2";

/// A failure while reading. It ends the query that hit it.
#[derive(Debug, Clone, thiserror::Error)]
pub enum ReadError {
    /// fjall could not read.
    #[error("storage: {0}")]
    Storage(Arc<fjall::Error>),
    /// The stored bytes make no sense.
    #[error("the store is damaged: invalid {0}")]
    Corrupt(&'static str),
}

impl From<fjall::Error> for ReadError {
    fn from(error: fjall::Error) -> Self {
        Self::Storage(Arc::new(error))
    }
}

/// A failure of a store operation.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// Reading or writing failed.
    #[error(transparent)]
    Read(#[from] ReadError),
    /// Only one process can open a store at a time.
    #[error("another process or object has the store in {0} open")]
    Locked(std::path::PathBuf),
    /// The directory holds a store of another format.
    #[error("unknown store format {0:?}")]
    Format(String),
    /// Blank nodes have no identity outside their document.
    #[error("blank node _:{0} cannot be stored, use an IRI instead")]
    BlankNode(String),
    /// Only the store itself may write this.
    #[error("{0} is managed by the store")]
    Managed(String),
    /// A part must belong to exactly one object.
    #[error("{part} is a part of both {first} and {second}")]
    SharedPart {
        /// The part.
        part: String,
        /// One of its objects.
        first: String,
        /// Another one.
        second: String,
    },
    /// The object has no revision with this number.
    #[error("{object} has no revision {number}")]
    NoRevision {
        /// The object.
        object: String,
        /// The missing number.
        number: u64,
    },
    /// Only an open revision can be published.
    #[error("{0} has no open revision")]
    NothingToPublish(String),
    /// The data is not valid RDF for this store.
    #[error("{0}")]
    Invalid(String),
    /// The query took longer than allowed.
    #[error("the query took too long")]
    Timeout,
    /// The caller of the query gave up.
    #[error("the query was cancelled")]
    Cancelled,
    /// The query is invalid or could not be evaluated.
    #[error("query: {0}")]
    Query(String),
}

impl From<fjall::Error> for StoreError {
    fn from(error: fjall::Error) -> Self {
        Self::Read(error.into())
    }
}

/// The fjall keyspaces. Index names give the order of the ids in the key.
#[derive(Clone)]
struct Keyspaces {
    meta: Keyspace,
    /// Term id to encoded term.
    terms: Keyspace,
    /// Encoded term, or its hash, to term id.
    ids: Keyspace,
    /// Graph id to one byte: 1 if the graph is inferred.
    graphs: Keyspace,
    spog: Keyspace,
    posg: Keyspace,
    ospg: Keyspace,
    gspo: Keyspace,
    /// `r rdf:reifies t` in graph `g`, where `t` is the triple term `s p o`.
    /// These rows are in no quad index.
    reifier_rtg: Keyspace,
    reifier_grt: Keyspace,
    reifier_spotrg: Keyspace,
    reifier_osptrg: Keyspace,
}

/// An open store. Only one process can open a directory at a time.
pub struct Store {
    db: Database,
    keyspaces: Keyspaces,
    /// The next free term id. Holding the lock is the right to write.
    writer: Mutex<u64>,
    /// Called after every change to explicit data.
    on_change: OnceLock<Box<dyn Fn() + Send + Sync>>,
}

impl Store {
    /// Opens the store in `path` or creates it.
    ///
    /// # Errors
    ///
    /// Fails if another process has the store open, or if it is unreadable.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let path = path.as_ref();
        let db = Database::builder(path)
            .max_journaling_size(JOURNAL_BYTES)
            .cache_size(CACHE_BYTES)
            .open()
            .map_err(|error| match error {
                fjall::Error::Locked => StoreError::Locked(path.to_owned()),
                error => error.into(),
            })?;
        let keyspace = |name| {
            db.keyspace(name, || {
                KeyspaceCreateOptions::default().max_memtable_size(MEMTABLE_BYTES)
            })
        };
        let keyspaces = Keyspaces {
            meta: keyspace("meta")?,
            terms: keyspace("terms")?,
            ids: keyspace("ids")?,
            graphs: keyspace("graphs")?,
            spog: keyspace("spog")?,
            posg: keyspace("posg")?,
            ospg: keyspace("ospg")?,
            gspo: keyspace("gspo")?,
            reifier_rtg: keyspace("reifier_rtg")?,
            reifier_grt: keyspace("reifier_grt")?,
            reifier_spotrg: keyspace("reifier_spotrg")?,
            reifier_osptrg: keyspace("reifier_osptrg")?,
        };
        let next_id = match keyspaces.meta.get("format")? {
            Some(version) if *version == *FORMAT_VERSION => {
                let next = keyspaces
                    .meta
                    .get("next_id")?
                    .ok_or(ReadError::Corrupt("next term id"))?;
                NodeId::from_bytes(&next)?.0
            }
            Some(version) => {
                return Err(StoreError::Format(
                    String::from_utf8_lossy(&version).into_owned(),
                ));
            }
            None => {
                let next = REIFIES.0 + 1;
                let reifies =
                    term::encode::<StoreError>(&TermValue::Iri(RDF_REIFIES.to_owned()), |_| {
                        Ok(None)
                    })?
                    .expect("an IRI contains no other term");
                let mut batch = db.batch().durability(Some(fjall::PersistMode::SyncAll));
                batch.insert(
                    &keyspaces.ids,
                    term::lookup_key(&reifies),
                    REIFIES.0.to_be_bytes(),
                );
                batch.insert(&keyspaces.terms, REIFIES.0.to_be_bytes(), reifies);
                batch.insert(&keyspaces.meta, "next_id", next.to_be_bytes());
                batch.insert(&keyspaces.meta, "format", FORMAT_VERSION);
                let id = uuid::Uuid::now_v7().to_string();
                batch.insert(&keyspaces.meta, ID_KEY, id);
                batch.commit()?;
                next
            }
        };
        Ok(Self {
            db,
            keyspaces,
            writer: Mutex::new(next_id),
            on_change: OnceLock::new(),
        })
    }

    /// The current state. Later changes do not affect it.
    ///
    /// # Errors
    ///
    /// Fails if the list of graphs cannot be read.
    pub fn snapshot(&self) -> Result<Snapshot, StoreError> {
        Ok(Snapshot::new(self.db.snapshot(), self.keyspaces.clone())?)
    }

    /// Starts a transaction in the name of `author`, an IRI. Waits until no
    /// other transaction is open.
    ///
    /// # Errors
    ///
    /// Fails if `author` is not an IRI or the store cannot be read.
    pub fn transaction(
        &self,
        author: &str,
        reason: Option<&str>,
    ) -> Result<Transaction<'_>, StoreError> {
        Transaction::new(self.batch()?, author, reason)
    }

    /// Publishes the open revisions of `objects` together. They never change
    /// again; the next change to an object opens a new revision.
    ///
    /// # Errors
    ///
    /// Fails if one of the objects has no open revision. Nothing is published
    /// then.
    pub fn publish(
        &self,
        objects: &[&str],
        author: &str,
        reason: Option<&str>,
    ) -> Result<(), StoreError> {
        transaction::publish(self.batch()?, objects, author, reason)
    }

    /// Declares exactly `properties` as part properties, in addition to those
    /// that the data graphs declare. This is for an ontology that is not in the
    /// store itself.
    ///
    /// # Errors
    ///
    /// Fails if a part would belong to several objects, or if the store cannot
    /// be read or written.
    pub fn declare_parts(
        &self,
        properties: &[&str],
        author: &str,
        reason: Option<&str>,
    ) -> Result<Summary, StoreError> {
        let mut transaction = self.transaction(author, reason)?;
        transaction.declare_parts(properties)?;
        transaction.commit()
    }

    /// Fills an empty store with exported graphs, including their history. It
    /// continues the exported store `id`, which had the state `state`.
    pub(crate) fn fill(
        &self,
        id: &str,
        state: Option<&str>,
        graphs: &[(String, Arc<RdfDataset>)],
    ) -> Result<(), StoreError> {
        let mut batch = self.batch()?;
        batch.continue_from(id, state);
        for (iri, data) in graphs {
            for (row, _) in batch.read(iri, data)? {
                batch.set(row, true);
            }
        }
        batch.commit()?;
        Ok(())
    }

    /// Sets the function that is called after every change to explicit data.
    /// Only the first call has an effect.
    pub(crate) fn notify(&self, changed: impl Fn() + Send + Sync + 'static) {
        let _ = self.on_change.set(Box::new(changed));
    }

    /// Exchanges both inferred graphs in one step.
    ///
    /// # Errors
    ///
    /// Fails if the store cannot be read or written. The old graphs stay then.
    pub fn replace_inferred(
        &self,
        owl: &RdfDataset,
        shacl: &RdfDataset,
    ) -> Result<Summary, StoreError> {
        self.finish_inference(Some((owl, shacl)), None)
    }

    /// Exchanges the inferred graphs, if there are new ones, and stores a
    /// record about them in the same step.
    pub(crate) fn finish_inference(
        &self,
        graphs: Option<(&RdfDataset, &RdfDataset)>,
        record: Option<&[u8]>,
    ) -> Result<Summary, StoreError> {
        let mut batch = self.batch()?;
        batch.record_inference(record);
        let graphs = graphs.map(|(owl, shacl)| [(OWL_GRAPH, owl), (SHACL_GRAPH, shacl)]);
        for (iri, data) in graphs.into_iter().flatten() {
            let graph = batch.intern_graph(iri)?;
            for row in batch.stored_in(graph)? {
                batch.set(row, false);
            }
            for (row, _) in batch.read(iri, data)? {
                batch.set(row, true);
            }
        }
        batch.commit()
    }

    fn batch(&self) -> Result<Batch<'_>, StoreError> {
        // The counter is only changed after a successful commit, so it is
        // still right after a panic in another transaction.
        let next_id = self
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(Batch::new(self, next_id, self.snapshot()?))
    }
}

fn invalid(error: impl std::fmt::Display) -> StoreError {
    StoreError::Invalid(error.to_string())
}
