//! Writing rows.

use std::collections::HashMap;
use std::sync::{Arc, MutexGuard};

use fjall::{OwnedWriteBatch, PersistMode};
use purrdf::iri::langtag::validate_xsd_language;
use purrdf::{DatasetView, GraphMatch, RdfDataset, TermBox, TermId, TermRef, TermValue};
use purrdf_core::dataset_view::TermGuard;

use super::term::{self, NodeId, StoredTerm};
use super::{
    ID_KEY, INFERENCE_KEY, INFERRED_PREFIX, REIFIES, ReadError, STATE_KEY, Snapshot, Store,
    StoreError, VERSION_KEY, blank,
};
use crate::vocab;

/// How many triples a commit changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Summary {
    /// Triples that were not in their graph before.
    pub added: usize,
    /// Triples that are no longer in their graph.
    pub removed: usize,
}

impl Summary {
    pub(super) fn of(changes: &[(Row, bool)]) -> Self {
        let added = changes.iter().filter(|(_, present)| *present).count();
        Self {
            added,
            removed: changes.len() - added,
        }
    }
}

/// Unrecorded changes to rows. [`super::Transaction`] adds the history.
pub(super) struct Batch<'a> {
    store: &'a Store,
    next_id: MutexGuard<'a, u64>,
    /// The state before the changes.
    pub before: Snapshot,
    batch: OwnedWriteBatch,
    new_ids: HashMap<Arc<[u8]>, NodeId>,
    /// The new terms, in the order of their ids.
    new_terms: Vec<Arc<[u8]>>,
    /// Whether each touched row is present afterwards.
    rows: HashMap<Row, bool>,
    /// Whether the commit changes explicit data.
    explicit: bool,
    /// The name of the state after the commit, if it already has one.
    state: Option<String>,
    /// How deep new triple terms may be nested.
    nesting: usize,
}

/// One triple in one graph.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) struct Row {
    pub s: NodeId,
    pub p: NodeId,
    pub o: NodeId,
    pub g: NodeId,
    /// The parts of the triple term `o`, if this row binds a reifier.
    pub target: Option<[NodeId; 3]>,
}

fn key<const N: usize>(ids: [NodeId; N]) -> Vec<u8> {
    ids.iter().flat_map(|id| id.0.to_be_bytes()).collect()
}

impl<'a> Batch<'a> {
    pub fn new(store: &'a Store, next_id: MutexGuard<'a, u64>, before: Snapshot) -> Self {
        Self {
            store,
            next_id,
            before,
            batch: store.db.batch().durability(Some(PersistMode::SyncAll)),
            new_ids: HashMap::new(),
            new_terms: Vec::new(),
            rows: HashMap::new(),
            explicit: true,
            state: None,
            nesting: NESTING,
        }
    }

    /// Accepts the triple terms of reifiers from now on.
    pub fn allow_history(&mut self) {
        self.nesting = NESTING + 1;
    }

    /// Makes the store the continuation of the exported store `id`, which had
    /// the state `state`.
    pub fn continue_from(&mut self, id: &str, state: Option<&str>) {
        self.batch.insert(&self.store.keyspaces.meta, ID_KEY, id);
        self.state = state.map(str::to_owned);
        self.allow_history();
    }

    /// Stores what is known about the inferred graphs. The explicit data keeps
    /// its version.
    pub fn record_inference(&mut self, record: Option<&[u8]>) {
        self.explicit = false;
        if let Some(record) = record {
            self.batch
                .insert(&self.store.keyspaces.meta, INFERENCE_KEY, record);
        }
    }

    /// Determines whether `row` is present after the commit.
    pub fn set(&mut self, row: Row, present: bool) {
        self.rows.insert(row, present);
    }

    /// All rows touched so far.
    pub fn touched(&self) -> impl Iterator<Item = Row> + '_ {
        self.rows.keys().copied()
    }

    /// Whether the commit makes sure that `row` is absent.
    pub fn is_removed(&self, row: &Row) -> bool {
        self.rows.get(row) == Some(&false)
    }

    /// The row for a triple. Its terms are created if necessary.
    pub fn row(
        &mut self,
        g: NodeId,
        s: &TermValue,
        p: &TermValue,
        o: &TermValue,
    ) -> Result<Row, StoreError> {
        check_triple(s, p)?;
        let (s, p, o_id) = (self.intern(s)?, self.intern(p)?, self.intern(o)?);
        let target = match o {
            TermValue::Triple { s, p: tp, o } if p == REIFIES => {
                Some([self.intern(s)?, self.intern(tp)?, self.intern(o)?])
            }
            _ => None,
        };
        Ok(Row {
            s,
            p,
            o: o_id,
            g,
            target,
        })
    }

    /// The row for a triple, or `None` if one of its terms does not exist.
    pub fn find_row(
        &self,
        graph: &str,
        s: &TermValue,
        p: &TermValue,
        o: &TermValue,
    ) -> Result<Option<Row>, StoreError> {
        let g = self.find(&TermValue::Iri(graph.to_owned()))?;
        let ids = (g, self.find(s)?, self.find(p)?, self.find(o)?);
        let (Some(g), Some(s), Some(p), Some(o_id)) = ids else {
            return Ok(None);
        };
        let target = match o {
            TermValue::Triple { s, p: tp, o } if p == REIFIES => {
                match (self.find(s)?, self.find(tp)?, self.find(o)?) {
                    (Some(s), Some(p), Some(o)) => Some([s, p, o]),
                    _ => return Ok(None),
                }
            }
            _ => None,
        };
        Ok(Some(Row {
            s,
            p,
            o: o_id,
            g,
            target,
        }))
    }

    /// The rows of the default graph of `data`, for the graph `graph`. Blank
    /// nodes become IRIs. The mark says whether a row belongs to the history.
    pub fn read(&mut self, graph: &str, data: &RdfDataset) -> Result<Vec<(Row, bool)>, StoreError> {
        if data.named_graphs().next().is_some() {
            return Err(StoreError::Invalid(
                "expected triples without named graphs".to_owned(),
            ));
        }
        let g = self.intern_graph(graph)?;
        let iris = blank::iris(data, graph)?;
        let mut known: Vec<Option<NodeId>> = vec![None; data.term_count()];
        let mut rows = Vec::with_capacity(data.rdf_row_count());
        for quad in data
            .quads()
            .chain(data.reifier_quads())
            .chain(data.annotation_quads())
        {
            let mut intern = |id: TermId| -> Result<NodeId, StoreError> {
                if let Some(id) = known[id.index()] {
                    return Ok(id);
                }
                let new = self.intern(&blank::value(data, id, &iris))?;
                known[id.index()] = Some(new);
                Ok(new)
            };
            let (s, p, o) = (intern(quad.s)?, intern(quad.p)?, intern(quad.o)?);
            let target = match data.resolve(quad.o) {
                TermRef::Triple { s, p: tp, o } if p == REIFIES => {
                    Some([intern(s)?, intern(tp)?, intern(o)?])
                }
                _ => None,
            };
            let iri_or_empty = |id| match data.resolve(id) {
                TermRef::Iri(iri) => iri,
                _ => "",
            };
            let history = is_history(iri_or_empty(quad.s), iri_or_empty(quad.p));
            rows.push((Row { s, p, o, g, target }, history));
        }
        Ok(rows)
    }

    /// All stored rows of a graph.
    pub fn stored_in(&self, graph: NodeId) -> Result<Vec<Row>, StoreError> {
        let scope = GraphMatch::Named(graph);
        let rows = self
            .before
            .quads_for_pattern(None, None, None, scope)
            .chain(self.before.reifier_quads_in_graph(scope))
            .map(|quad| self.before.stored_row(quad))
            .collect::<Result<_, _>>()?;
        self.before.check()?;
        Ok(rows)
    }

    /// Whether `row` is stored already.
    pub fn is_stored(&self, row: &Row) -> Result<bool, StoreError> {
        let Row { s, p, o, g, target } = *row;
        if [s, p, o, g].into_iter().any(|id| self.is_new(id)) {
            return Ok(false);
        }
        let k = &self.store.keyspaces;
        let stored = match target {
            Some(_) => self.before.contains_key(&k.reifier_rtg, key([s, o, g])),
            None => self.before.contains_key(&k.spog, key([s, p, o, g])),
        };
        Ok(stored?)
    }

    /// The touched rows that differ from the stored state.
    pub fn changes(&self) -> Result<Vec<(Row, bool)>, StoreError> {
        let mut changes = Vec::new();
        for (row, &present) in &self.rows {
            if self.is_stored(row)? != present {
                changes.push((*row, present));
            }
        }
        // The order decides which of several errors is reported.
        changes.sort_unstable_by_key(|(row, _)| (row.g, row.s, row.p, row.o));
        Ok(changes)
    }

    /// Writes all changes to disk and makes them visible.
    pub fn commit(mut self) -> Result<Summary, StoreError> {
        let changes = self.changes()?;
        let k = &self.store.keyspaces;
        for &(Row { s, p, o, g, target }, present) in &changes {
            let keys = match target {
                Some([ts, tp, to]) => vec![
                    (&k.reifier_rtg, key([s, o, g])),
                    (&k.reifier_grt, key([g, s, o])),
                    (&k.reifier_spotrg, key([ts, tp, to, o, s, g])),
                    (&k.reifier_osptrg, key([to, ts, tp, o, s, g])),
                ],
                None => vec![
                    (&k.spog, key([s, p, o, g])),
                    (&k.posg, key([p, o, s, g])),
                    (&k.ospg, key([o, s, p, g])),
                    (&k.gspo, key([g, s, p, o])),
                ],
            };
            for (index, key) in keys {
                if present {
                    self.batch.insert(index, key, []);
                } else {
                    self.batch.remove(index, key);
                }
            }
        }
        let next_id = *self.next_id + self.new_terms.len() as u64;
        self.batch.insert(&k.meta, "next_id", next_id.to_be_bytes());
        let explicit = self.explicit && !changes.is_empty();
        if explicit {
            let version = self.before.version()? + 1;
            self.batch
                .insert(&k.meta, VERSION_KEY, version.to_be_bytes());
            let state = self.state.take();
            let state = state.unwrap_or_else(|| uuid::Uuid::now_v7().to_string());
            self.batch.insert(&k.meta, STATE_KEY, state);
        }
        self.batch.commit()?;
        *self.next_id = next_id;
        let store = self.store;
        // Releases the right to write.
        drop(self.next_id);
        if explicit && let Some(changed) = store.on_change.get() {
            changed();
        }
        Ok(Summary::of(&changes))
    }

    /// Whether this batch created the term.
    pub fn is_new(&self, id: NodeId) -> bool {
        id.0 >= *self.next_id
    }

    /// The value of a term, which may be new.
    pub fn value(&self, id: NodeId) -> Result<TermValue, StoreError> {
        let stored = if self.is_new(id) {
            let index = usize::try_from(id.0 - *self.next_id).unwrap_or(usize::MAX);
            let bytes = self.new_terms.get(index);
            StoredTerm::new((&**bytes.ok_or(ReadError::Corrupt("term id"))?).into())?
        } else {
            self.before.read_term(id)?
        };
        Ok(match stored.term() {
            TermRef::Iri(iri) => TermValue::Iri(iri.to_owned()),
            TermRef::Literal {
                lexical,
                datatype,
                language,
                direction,
            } => TermValue::Literal {
                lexical_form: lexical.to_owned(),
                datatype: self.iri(datatype)?,
                language: language.map(str::to_owned),
                direction,
            },
            TermRef::Triple { s, p, o } => TermValue::Triple {
                s: TermBox::new(self.value(s)?),
                p: TermBox::new(self.value(p)?),
                o: TermBox::new(self.value(o)?),
            },
            TermRef::Blank { .. } => return Err(ReadError::Corrupt("blank node").into()),
        })
    }

    /// The text of a term that must be an IRI.
    pub fn iri(&self, id: NodeId) -> Result<String, StoreError> {
        match self.value(id)? {
            TermValue::Iri(iri) => Ok(iri),
            _ => Err(ReadError::Corrupt("IRI").into()),
        }
    }

    /// The id of `term`, including terms added by this transaction.
    pub fn find(&self, term: &TermValue) -> Result<Option<NodeId>, StoreError> {
        let Some(encoded) = term::encode(term, |inner| self.find(inner))? else {
            return Ok(None);
        };
        match self.new_ids.get(encoded.as_slice()) {
            Some(id) => Ok(Some(*id)),
            None => Ok(self.before.id_of_encoded(&encoded)?),
        }
    }

    /// The id of the graph `iri`, which is created if necessary.
    pub fn intern_graph(&mut self, iri: &str) -> Result<NodeId, StoreError> {
        let id = self.intern(&TermValue::Iri(iri.to_owned()))?;
        if !self.before.has_graph(id) {
            let inferred = u8::from(iri.starts_with(INFERRED_PREFIX));
            self.batch
                .insert(&self.store.keyspaces.graphs, id.0.to_be_bytes(), [inferred]);
        }
        Ok(id)
    }

    /// The id of `term`, which is created if necessary.
    pub fn intern(&mut self, term: &TermValue) -> Result<NodeId, StoreError> {
        check_term(term)?;
        if is_nested_deeper(term, self.nesting) {
            let message = format!("triples are nested more than {NESTING} levels deep");
            return Err(StoreError::Invalid(message));
        }
        let encoded = term::encode(term, |inner| self.intern(inner).map(Some))?
            .expect("intern always returns an id");
        if let Some(id) = self.new_ids.get(encoded.as_slice()) {
            return Ok(*id);
        }
        if let Some(id) = self.before.id_of_encoded(&encoded)? {
            return Ok(id);
        }
        let id = NodeId(*self.next_id + self.new_terms.len() as u64);
        let k = &self.store.keyspaces;
        self.batch
            .insert(&k.ids, term::lookup_key(&encoded), id.0.to_be_bytes());
        self.batch
            .insert(&k.terms, id.0.to_be_bytes(), encoded.as_slice());
        let encoded: Arc<[u8]> = encoded.into();
        self.new_terms.push(encoded.clone());
        self.new_ids.insert(encoded, id);
        Ok(id)
    }
}

/// How deep triple terms may be nested in data. The history adds a level. It is
/// less than what [`crate::turtle::parse`] accepts, so everything stored can be
/// read back.
const NESTING: usize = 31;

/// Refuses terms that could not be written as Turtle. The parts of a triple
/// term are checked when they are interned themselves.
fn check_term(term: &TermValue) -> Result<(), StoreError> {
    let invalid = |message: String| Err(StoreError::Invalid(message));
    match term {
        TermValue::Iri(iri) if purrdf::iri::is_absolute(iri).ok() != Some(true) => {
            invalid(format!("not an absolute IRI: {iri}"))
        }
        TermValue::Literal {
            datatype,
            language,
            direction,
            ..
        } => {
            if let Some(language) = language
                && validate_xsd_language(language).is_err()
            {
                return invalid(format!("not a language tag: {language:?}"));
            }
            let expected = match (language, direction) {
                (Some(_), None) => vocab::RDF_LANG_STRING,
                (Some(_), Some(_)) => vocab::RDF_DIR_LANG_STRING,
                (None, Some(_)) => return invalid("a text direction needs a language".to_owned()),
                (None, None)
                    if datatype == vocab::RDF_LANG_STRING
                        || datatype == vocab::RDF_DIR_LANG_STRING =>
                {
                    return invalid(format!("a literal of the type {datatype} needs a language"));
                }
                (None, None) => return Ok(()),
            };
            if datatype == expected {
                Ok(())
            } else {
                invalid(format!("a literal with a language has the type {expected}"))
            }
        }
        TermValue::Triple { s, p, .. } => check_triple(s, p),
        _ => Ok(()),
    }
}

/// Only the object of a triple term can be another one.
fn is_nested_deeper(mut term: &TermValue, levels: usize) -> bool {
    for _ in 0..levels {
        match term {
            TermValue::Triple { o, .. } => term = o,
            _ => return false,
        }
    }
    matches!(term, TermValue::Triple { .. })
}

fn check_triple(s: &TermValue, p: &TermValue) -> Result<(), StoreError> {
    match (s, p) {
        (TermValue::Iri(_), TermValue::Iri(_)) => Ok(()),
        (TermValue::Blank { label, .. }, _) | (_, TermValue::Blank { label, .. }) => {
            Err(StoreError::BlankNode(label.clone()))
        }
        _ => Err(StoreError::Invalid(
            "subject and predicate must be IRIs".to_owned(),
        )),
    }
}

/// Whether the store writes triples with this subject and predicate itself.
pub(super) fn is_history(s: &str, p: &str) -> bool {
    s.starts_with(vocab::REIFIER_PREFIX)
        || s.starts_with(vocab::TRANSACTION_PREFIX)
        || [
            vocab::VALID_FROM,
            vocab::VALID_UNTIL,
            vocab::REVISION_NUMBER,
            vocab::STATUS,
        ]
        .contains(&p)
}
