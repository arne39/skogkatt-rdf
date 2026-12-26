//! Durable quad store on fjall.
//!
//! All triples live in named graphs. Reading happens on a [`Snapshot`], which
//! purrdf can query directly. Writing happens in a [`Transaction`], one at a
//! time.

mod snapshot;
mod term;
mod transaction;

use std::path::Path;
use std::sync::{Arc, Mutex};

use fjall::{Database, Keyspace, KeyspaceCreateOptions};
use purrdf::TermValue;

pub use snapshot::{QueryResult, Snapshot};
pub use term::{NodeId, StoredTerm};
pub use transaction::{Summary, Transaction};

/// Graphs whose IRI starts like this hold derived triples. They are visible
/// only when a query names them.
pub const INFERRED_PREFIX: &str = "urn:inferred:";

const RDF_REIFIES: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies";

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

const FORMAT_VERSION: &[u8] = b"1";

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
    /// The directory holds a store of another format.
    #[error("unknown store format {0:?}")]
    Format(String),
    /// Blank nodes have no identity outside their document.
    #[error("blank node _:{0} cannot be stored, use an IRI instead")]
    BlankNode(String),
    /// The data is not valid RDF for this store.
    #[error("{0}")]
    Invalid(String),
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
    reifier_spotrg: Keyspace,
    reifier_osptrg: Keyspace,
}

/// An open store. Only one process can open a directory at a time.
pub struct Store {
    db: Database,
    keyspaces: Keyspaces,
    /// The next free term id. Holding the lock is the right to write.
    writer: Mutex<u64>,
}

impl Store {
    /// Opens the store in `path` or creates it.
    ///
    /// # Errors
    ///
    /// Fails if another process has the store open, or if it is unreadable.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let db = Database::builder(path)
            .max_journaling_size(JOURNAL_BYTES)
            .cache_size(CACHE_BYTES)
            .open()?;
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
                batch.commit()?;
                next
            }
        };
        Ok(Self {
            db,
            keyspaces,
            writer: Mutex::new(next_id),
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

    /// Starts a transaction. Waits until no other transaction is open.
    ///
    /// # Errors
    ///
    /// Fails if the list of graphs cannot be read.
    pub fn transaction(&self) -> Result<Transaction<'_>, StoreError> {
        // The counter is only changed after a successful commit, so it is
        // still right after a panic in another transaction.
        let next_id = self
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(Transaction::new(self, next_id, self.snapshot()?))
    }
}
