//! Reading: the view that purrdf queries.

use std::fmt;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use fjall::{Keyspace, Readable};
pub use purrdf::SparqlResult as QueryResult;
use purrdf::sparql::{
    GovernedOutcome, NativeSparqlEngine, QueryGovernors, QueryOptions, StopCause, StopSignal,
    TrippedGovernor,
};
use purrdf::{
    DatasetView, FallibleDatasetView, GraphMatch, QuadIds, RdfDataset, RdfDatasetBuilder,
    RdfStoreCapabilities, SparqlRequest, TermId, TermRef, TermValue, ViewOperationStatus,
};
use purrdf_core::dataset_view::{StatementIndexSupport, TermGuard};

use super::term::{self, NodeId, StoredTerm};
use super::{
    ID_KEY, INFERENCE_KEY, Keyspaces, REIFIES, ReadError, STATE_KEY, StoreError, VERSION_KEY,
    invalid,
};

type Quad = QuadIds<NodeId>;
type Match = GraphMatch<NodeId>;

/// When to give up on a query. The default is never.
#[derive(Clone, Default)]
pub struct QueryLimits {
    /// How long the query may take. purrdf does not interrupt a single large
    /// step, such as sorting millions of rows, so it can take longer.
    pub time: Option<Duration>,
    /// Asked again and again whether to stop the query.
    pub cancelled: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

/// Observes [`QueryLimits`] during a query.
struct Stop {
    deadline: Option<Instant>,
    cancelled: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    cause: OnceLock<StopCause>,
}

impl fmt::Debug for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Stop")
            .field("cause", &self.cause)
            .finish_non_exhaustive()
    }
}

impl StopSignal for Stop {
    fn poll(&self) -> Option<StopCause> {
        if let Some(cause) = self.cause.get() {
            return Some(*cause);
        }
        let cause = if self.cancelled.as_ref().is_some_and(|cancelled| cancelled()) {
            StopCause::Cancelled
        } else if self.deadline.is_some_and(|end| end <= Instant::now()) {
            StopCause::Deadline
        } else {
            return None;
        };
        Some(*self.cause.get_or_init(|| cause))
    }
}

/// A consistent state of the store.
///
/// Its default graph holds the triples of all graphs except the inferred ones,
/// without duplicates. Every graph can also be named.
pub struct Snapshot {
    inner: fjall::Snapshot,
    keyspaces: Keyspaces,
    /// All graphs in ascending order, with a mark for inferred ones.
    graphs: Vec<(NodeId, bool)>,
    /// The first read failure. Nothing can be read after it.
    failure: OnceLock<ReadError>,
}

impl Snapshot {
    pub(super) fn new(inner: fjall::Snapshot, keyspaces: Keyspaces) -> Result<Self, ReadError> {
        let graphs = inner
            .iter(&keyspaces.graphs)
            .map(|entry| {
                let (id, inferred) = entry.into_inner()?;
                Ok((NodeId::from_bytes(&id)?, *inferred == [1]))
            })
            .collect::<Result<_, ReadError>>()?;
        Ok(Self {
            inner,
            keyspaces,
            graphs,
            failure: OnceLock::new(),
        })
    }

    /// Runs a SPARQL query. Updates are refused.
    ///
    /// # Errors
    ///
    /// Fails if the query is invalid or the store cannot be read.
    pub fn query(&self, sparql: &str) -> Result<QueryResult, StoreError> {
        self.query_within(sparql, &QueryLimits::default())
    }

    /// Runs a SPARQL query like [`Snapshot::query`], but gives up at one of the
    /// `limits`.
    ///
    /// # Errors
    ///
    /// As [`Snapshot::query`], and [`StoreError::Timeout`] or
    /// [`StoreError::Cancelled`].
    pub fn query_within(
        &self,
        sparql: &str,
        limits: &QueryLimits,
    ) -> Result<QueryResult, StoreError> {
        let mut governors = QueryGovernors::UNBOUNDED;
        // A time too far away to be expressed never comes.
        let deadline = limits
            .time
            .and_then(|time| Instant::now().checked_add(time));
        if deadline.is_some() || limits.cancelled.is_some() {
            governors = governors.with_stop_signal(Arc::new(Stop {
                deadline,
                cancelled: limits.cancelled.clone(),
                cause: OnceLock::new(),
            }));
        }
        let request = SparqlRequest {
            query: sparql,
            base_iri: None,
            substitutions: &[],
        };
        let engine = NativeSparqlEngine::new();
        let outcome = engine.query_governed_view(self, request, &QueryOptions::EMPTY, &governors);
        self.check()?;
        match outcome {
            Ok(GovernedOutcome::Complete { result, .. }) => Ok(result),
            Ok(GovernedOutcome::BudgetExhausted(exhausted)) => Err(match exhausted.tripped {
                TrippedGovernor::Stopped {
                    cause: StopCause::Cancelled,
                } => StoreError::Cancelled,
                _ => StoreError::Timeout,
            }),
            Err(error) => Err(StoreError::Query(error.to_string())),
        }
    }

    /// Counts the changes to the explicit data. It is 0 for a new store and
    /// grows with every transaction that changes something.
    ///
    /// # Errors
    ///
    /// Fails if the store cannot be read.
    pub fn version(&self) -> Result<u64, StoreError> {
        let version = self
            .inner
            .get(&self.keyspaces.meta, VERSION_KEY)
            .map_err(ReadError::from)?;
        match version {
            Some(bytes) => Ok(NodeId::from_bytes(&bytes)?.0),
            None => Ok(0),
        }
    }

    /// The random name that the store received when it was created. A store
    /// rebuilt from an export has the name of the exported one.
    pub(crate) fn store_id(&self) -> Result<String, StoreError> {
        self.meta_text(ID_KEY)?
            .ok_or_else(|| ReadError::Corrupt("name of the store").into())
    }

    /// The random name of this state of the explicit data. `None` if nothing
    /// was ever stored. Unlike the version, it never repeats after a backup was
    /// restored.
    pub(crate) fn state_name(&self) -> Result<Option<String>, StoreError> {
        self.meta_text(STATE_KEY)
    }

    fn meta_text(&self, key: &str) -> Result<Option<String>, StoreError> {
        let text = self
            .inner
            .get(&self.keyspaces.meta, key)
            .map_err(ReadError::from)?;
        text.map(|text| String::from_utf8(text.to_vec()))
            .transpose()
            .map_err(|_| ReadError::Corrupt("name").into())
    }

    /// What [`super::Store::finish_inference`] recorded last.
    pub(crate) fn inference_record(&self) -> Result<Option<Vec<u8>>, StoreError> {
        let record = self
            .inner
            .get(&self.keyspaces.meta, INFERENCE_KEY)
            .map_err(ReadError::from)?;
        Ok(record.map(|bytes| bytes.to_vec()))
    }

    /// The IRIs of all graphs except the inferred ones, sorted. It includes the
    /// graph with the revisions and graphs that became empty.
    ///
    /// # Errors
    ///
    /// Fails if the store cannot be read.
    pub fn explicit_graphs(&self) -> Result<Vec<String>, StoreError> {
        let mut iris = self
            .graphs
            .iter()
            .filter(|(_, inferred)| !inferred)
            .map(|(id, _)| self.iri(*id))
            .collect::<Result<Vec<_>, _>>()?;
        iris.sort_unstable();
        Ok(iris)
    }

    /// Copies the default graph into memory, as input for the inference.
    ///
    /// # Errors
    ///
    /// Fails if the store cannot be read.
    pub fn explicit(&self) -> Result<Arc<RdfDataset>, StoreError> {
        self.copy(GraphMatch::Default)
    }

    /// Copies one graph into the default graph of a dataset in memory. A graph
    /// that does not exist is empty.
    ///
    /// # Errors
    ///
    /// Fails if the store cannot be read.
    pub fn graph(&self, iri: &str) -> Result<Arc<RdfDataset>, StoreError> {
        match self.id_of(&TermValue::Iri(iri.to_owned()))? {
            Some(graph) => self.copy(GraphMatch::Named(graph)),
            None => RdfDatasetBuilder::new().freeze().map_err(invalid),
        }
    }

    fn copy(&self, graph: Match) -> Result<Arc<RdfDataset>, StoreError> {
        let mut builder = RdfDatasetBuilder::new();
        let mut known = std::collections::HashMap::new();
        for quad in self
            .reifier_quads_in_graph(graph)
            .chain(self.quads_for_pattern(None, None, None, graph))
        {
            let mut ids = [quad.s, quad.p, quad.o].into_iter().map(|id| {
                if let Some(copied) = known.get(&id) {
                    return Ok(*copied);
                }
                let copied = self.copy_term(id, &mut builder)?;
                known.insert(id, copied);
                Ok::<TermId, StoreError>(copied)
            });
            let mut next = || ids.next().expect("three ids");
            let (s, p, o) = (next()?, next()?, next()?);
            drop(ids);
            if quad.p == REIFIES && self.is_triple(quad.o)? {
                builder.push_reifier(s, o).map_err(invalid)?;
            } else {
                builder.push_quad(s, p, o, None).map_err(invalid)?;
            }
        }
        self.check()?;
        builder.freeze().map_err(invalid)
    }

    fn copy_term(&self, id: NodeId, to: &mut RdfDatasetBuilder) -> Result<TermId, StoreError> {
        let stored = self.read_term(id)?;
        match stored.term() {
            TermRef::Triple { s, p, o } => {
                let (s, p, o) = (
                    self.copy_term(s, to)?,
                    self.copy_term(p, to)?,
                    self.copy_term(o, to)?,
                );
                to.intern_triple(s, p, o).map_err(invalid)
            }
            _ => {
                let value = self
                    .term_value(id)
                    .map_err(|error| StoreError::Invalid(error.to_string()))?;
                let term = value.to_rdf_term().map_err(invalid)?;
                to.intern_owned_term(&term).map_err(invalid)
            }
        }
    }

    fn is_triple(&self, id: NodeId) -> Result<bool, ReadError> {
        let stored = self.read_term(id)?;
        Ok(matches!(stored.term(), TermRef::Triple { .. }))
    }

    /// Fails if any earlier read failed.
    pub(super) fn check(&self) -> Result<(), ReadError> {
        self.failure.get().map_or(Ok(()), |e| Err(e.clone()))
    }

    /// Remembers the first failure, so that no query returns partial results.
    fn fail(&self, error: ReadError) -> ReadError {
        self.failure.get_or_init(|| error).clone()
    }

    pub(super) fn read_term(&self, id: NodeId) -> Result<StoredTerm, ReadError> {
        self.check()?;
        self.inner
            .get(&self.keyspaces.terms, id.0.to_be_bytes())
            .map_err(ReadError::from)
            .and_then(|bytes| StoredTerm::new(bytes.ok_or(ReadError::Corrupt("term reference"))?))
            .map_err(|error| self.fail(error))
    }

    /// The id of `term`, or `None` if the store does not contain it.
    pub(super) fn id_of(&self, term: &TermValue) -> Result<Option<NodeId>, StoreError> {
        self.check()?;
        let Some(encoded) = term::encode(term, |inner| self.id_of(inner))? else {
            return Ok(None);
        };
        self.id_of_encoded(&encoded).map_err(StoreError::from)
    }

    pub(super) fn id_of_encoded(&self, encoded: &[u8]) -> Result<Option<NodeId>, ReadError> {
        self.inner
            .get(&self.keyspaces.ids, term::lookup_key(encoded))
            .map_err(ReadError::from)
            .and_then(|id| id.map(|id| NodeId::from_bytes(&id)).transpose())
            .map_err(|error| self.fail(error))
    }

    pub(super) fn contains_key(
        &self,
        index: &Keyspace,
        key: impl AsRef<[u8]>,
    ) -> Result<bool, ReadError> {
        Ok(self.inner.contains_key(index, key)?)
    }

    pub(super) fn has_graph(&self, graph: NodeId) -> bool {
        self.graphs.binary_search_by_key(&graph, |g| g.0).is_ok()
    }

    pub(super) fn is_inferred(&self, graph: NodeId) -> bool {
        self.graphs.binary_search(&(graph, true)).is_ok()
    }

    /// Reads the rows of `index` that start with the bound ids of `prefix`.
    /// `order` gives the key position of subject, predicate, object and graph.
    fn scan(
        &self,
        index: &Keyspace,
        prefix: &[Option<NodeId>],
        order: [usize; 4],
        wanted: Quad3,
        graph: Match,
    ) -> Rows<'_> {
        let prefix: Vec<u8> = prefix
            .iter()
            .map_while(|id| *id)
            .flat_map(|id| id.0.to_be_bytes())
            .collect();
        Rows {
            snapshot: self,
            iter: if prefix.is_empty() {
                self.inner.iter(index)
            } else {
                self.inner.prefix(index, prefix)
            },
            order,
            wanted,
            graph,
            default_row: None,
            pending: None,
        }
    }

    /// Chooses an index for the pattern. The graph comes last in every index
    /// that serves the default graph, which puts duplicates next to each other.
    fn pattern(&self, [s, p, o]: Quad3, graph: Match) -> Rows<'_> {
        let k = &self.keyspaces;
        let wanted = [s, p, o];
        match (s, p, o, graph) {
            (Some(_), _, None, Match::Named(g)) | (None, None, None, Match::Named(g)) => {
                self.scan(&k.gspo, &[Some(g), s, p], [1, 2, 3, 0], wanted, graph)
            }
            (None, Some(_), _, _) => self.scan(&k.posg, &[p, o, s], [2, 0, 1, 3], wanted, graph),
            (_, None, Some(_), _) => self.scan(&k.ospg, &[o, s, p], [1, 2, 0, 3], wanted, graph),
            _ => self.scan(&k.spog, &[s, p, o], [0, 1, 2, 3], wanted, graph),
        }
    }

    fn reifiers(&self, reifier: Option<NodeId>, graph: Match) -> Rows<'_> {
        if let Match::Named(g) = graph {
            return self.scan(
                &self.keyspaces.reifier_grt,
                &[Some(g), reifier],
                [1, REIFIES_POSITION, 2, 0],
                [None; 3],
                graph,
            );
        }
        self.scan(
            &self.keyspaces.reifier_rtg,
            &[reifier],
            [0, REIFIES_POSITION, 1, 2],
            [None; 3],
            graph,
        )
    }
}

type Quad3 = [Option<NodeId>; 3];

/// Key position that stands for the constant `rdf:reifies`.
const REIFIES_POSITION: usize = usize::MAX;

/// Rows of one index, mapped to the graphs that the snapshot shows.
struct Rows<'a> {
    snapshot: &'a Snapshot,
    iter: fjall::Iter,
    order: [usize; 4],
    wanted: Quad3,
    graph: Match,
    /// The last triple returned for the default graph.
    default_row: Option<[NodeId; 3]>,
    pending: Option<Quad>,
}

impl Rows<'_> {
    fn decode(&self, key: &[u8]) -> Result<[NodeId; 4], ReadError> {
        let mut row = [REIFIES; 4];
        for (id, position) in row.iter_mut().zip(self.order) {
            if position != REIFIES_POSITION {
                let bytes = key.get(position * 8..position * 8 + 8);
                *id = NodeId::from_bytes(bytes.unwrap_or_default())?;
            }
        }
        Ok(row)
    }
}

impl Iterator for Rows<'_> {
    type Item = Quad;

    fn next(&mut self) -> Option<Quad> {
        if let Some(quad) = self.pending.take() {
            return Some(quad);
        }
        if self.snapshot.failure.get().is_some() {
            return None;
        }
        loop {
            let row = self.iter.next()?.key().map_err(ReadError::from);
            let [s, p, o, g] = match row.and_then(|key| self.decode(&key)) {
                Ok(row) => row,
                Err(error) => {
                    self.snapshot.fail(error);
                    return None;
                }
            };
            let bound = self.wanted.iter().zip([s, p, o]);
            if bound
                .into_iter()
                .any(|(want, is)| want.is_some_and(|want| want != is))
            {
                continue;
            }
            let named = Quad {
                s,
                p,
                o,
                g: Some(g),
            };
            if let Match::Named(graph) = self.graph {
                if g == graph {
                    return Some(named);
                }
                continue;
            }
            let in_default = !self.snapshot.is_inferred(g) && self.default_row != Some([s, p, o]);
            if in_default {
                self.default_row = Some([s, p, o]);
                if self.graph == Match::Any {
                    self.pending = Some(named);
                }
                return Some(Quad { s, p, o, g: None });
            }
            if self.graph == Match::Any {
                return Some(named);
            }
        }
    }
}

impl DatasetView for Snapshot {
    type Id = NodeId;
    type ReadError = ReadError;
    type TermGuard<'a> = StoredTerm;
    type ProbePlan = ();

    fn read_error(&self) -> Option<ReadError> {
        self.failure.get().cloned()
    }

    fn quads(&self) -> impl Iterator<Item = Quad> + '_ {
        self.pattern([None; 3], Match::Any)
    }

    fn resolve(&self, id: NodeId) -> Result<StoredTerm, ReadError> {
        self.read_term(id)
    }

    fn term_id_by_value(&self, value: &TermValue) -> Result<Option<NodeId>, ReadError> {
        match self.id_of(value) {
            Ok(id) => Ok(id),
            Err(StoreError::Read(error)) => Err(error),
            // A term that cannot be stored is not in the store.
            Err(_) => Ok(None),
        }
    }

    fn capabilities(&self) -> RdfStoreCapabilities {
        RdfStoreCapabilities {
            named_graphs: !self.graphs.is_empty(),
            quoted_triples: true,
            reifiers: true,
            // Triples about a reifier are ordinary quads here.
            annotations: false,
            source_locations: false,
            loss_records: false,
            lookaside: false,
        }
    }

    fn probe_plan(&self, _s: bool, _p: bool, _o: bool, _g: Match) {}

    fn quads_for_pattern_with_plan(
        &self,
        _plan: &(),
        s: Option<NodeId>,
        p: Option<NodeId>,
        o: Option<NodeId>,
        g: Match,
    ) -> impl Iterator<Item = Quad> + '_ {
        self.pattern([s, p, o], g)
    }

    fn quads_for_pattern(
        &self,
        s: Option<NodeId>,
        p: Option<NodeId>,
        o: Option<NodeId>,
        g: Match,
    ) -> impl Iterator<Item = Quad> + '_ {
        self.pattern([s, p, o], g)
    }

    /// Counts up to a limit. Beyond it, only the shape of the pattern decides.
    fn cardinality_estimate(
        &self,
        s: Option<NodeId>,
        p: Option<NodeId>,
        o: Option<NodeId>,
        g: Match,
    ) -> u64 {
        const LIMIT: usize = 256;
        let rows = self.pattern([s, p, o], g).iter.take(LIMIT).count() as u64;
        if rows < LIMIT as u64 {
            return rows;
        }
        rows * match (s, p, o) {
            (Some(_), _, _) => 4,
            (None, Some(_), Some(_)) => 64,
            (None, None, Some(_)) => 256,
            (None, Some(_), None) => 1024,
            (None, None, None) => 16384,
        }
    }

    fn term_count(&self) -> u64 {
        self.inner
            .last_key_value(&self.keyspaces.terms)
            .and_then(|entry| entry.key().ok())
            .and_then(|key| NodeId::from_bytes(&key).ok())
            .map_or(0, |id| id.0)
    }

    fn reifier_quads(&self) -> impl Iterator<Item = Quad> + '_ {
        self.reifiers(None, Match::Any)
    }

    fn reifier_quads_in_graph(&self, g: Match) -> impl Iterator<Item = Quad> + '_ {
        self.reifiers(None, g)
    }

    fn reifier_quads_of(&self, reifier: NodeId) -> impl Iterator<Item = Quad> + '_ {
        self.reifiers(Some(reifier), Match::Any)
    }

    fn reifier_quads_for_target(
        &self,
        target: NodeId,
        graph: Match,
    ) -> impl Iterator<Item = Quad> + '_ {
        let parts = self
            .read_term(target)
            .ok()
            .and_then(|stored| match stored.term() {
                TermRef::Triple { s, p, o } => Some([Some(s), Some(p), Some(o)]),
                _ => None,
            });
        parts
            .into_iter()
            .flat_map(move |parts| self.reifier_quads_for_components(parts, graph))
            .filter(move |quad| quad.o == target)
    }

    fn statement_indexes(&self) -> StatementIndexSupport {
        StatementIndexSupport {
            reifier_targets: true,
            reifier_components: true,
            annotation_values: false,
        }
    }

    fn reifier_quads_for_components(
        &self,
        [s, p, o]: Quad3,
        graph: Match,
    ) -> impl Iterator<Item = Quad> + '_ {
        let k = &self.keyspaces;
        // The caller checks the components again, so a prefix is enough.
        match (s, o) {
            (None, Some(_)) => self.scan(
                &k.reifier_osptrg,
                &[o, s, p],
                [4, REIFIES_POSITION, 3, 5],
                [None; 3],
                graph,
            ),
            _ => self.scan(
                &k.reifier_spotrg,
                &[s, p, o],
                [4, REIFIES_POSITION, 3, 5],
                [None; 3],
                graph,
            ),
        }
    }

    fn named_graphs(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.graphs.iter().map(|graph| graph.0)
    }

    fn has_named_graph(&self, graph: NodeId) -> bool {
        self.has_graph(graph)
    }
}

impl FallibleDatasetView for Snapshot {
    type Error = ReadError;
    type Evidence = ();

    fn operation_status(&self) -> ViewOperationStatus<ReadError, ()> {
        match self.failure.get() {
            None => ViewOperationStatus::Ready { evidence: () },
            Some(error) => ViewOperationStatus::Failed {
                error: error.clone(),
                evidence: (),
            },
        }
    }
}
