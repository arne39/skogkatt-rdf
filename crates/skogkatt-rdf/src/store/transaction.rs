//! Writing.

use std::collections::HashMap;
use std::sync::MutexGuard;

use fjall::{OwnedWriteBatch, PersistMode};
use purrdf::{DatasetView, GraphMatch, RdfDataset, TermId, TermRef, TermValue};
use purrdf_core::dataset_view::TermGuard;

use super::term::{self, NodeId};
use super::{INFERRED_PREFIX, REIFIES, Snapshot, Store, StoreError};

/// How many triples a commit changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Summary {
    /// Triples that were not in their graph before.
    pub added: usize,
    /// Triples that are no longer in their graph.
    pub removed: usize,
}

/// A set of changes that takes effect as a whole, or not at all if it is
/// dropped without [`Transaction::commit`].
pub struct Transaction<'a> {
    store: &'a Store,
    next_id: MutexGuard<'a, u64>,
    /// The state before the transaction.
    before: Snapshot,
    batch: OwnedWriteBatch,
    new_terms: HashMap<Vec<u8>, NodeId>,
    allocated: u64,
    /// Whether each touched triple is present afterwards.
    rows: HashMap<Row, bool>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Row {
    s: NodeId,
    p: NodeId,
    o: NodeId,
    g: NodeId,
    /// The parts of the triple term `o`, if this row binds a reifier.
    target: Option<[NodeId; 3]>,
}

fn key<const N: usize>(ids: [NodeId; N]) -> Vec<u8> {
    ids.iter().flat_map(|id| id.0.to_be_bytes()).collect()
}

impl<'a> Transaction<'a> {
    pub(super) fn new(store: &'a Store, next_id: MutexGuard<'a, u64>, before: Snapshot) -> Self {
        Self {
            store,
            allocated: *next_id,
            next_id,
            before,
            batch: store.db.batch().durability(Some(PersistMode::SyncAll)),
            new_terms: HashMap::new(),
            rows: HashMap::new(),
        }
    }

    /// Adds one triple to the graph `graph`.
    ///
    /// # Errors
    ///
    /// Fails on blank nodes, on relative IRIs, and if subject or predicate is
    /// not an IRI.
    pub fn add(
        &mut self,
        graph: &str,
        s: &TermValue,
        p: &TermValue,
        o: &TermValue,
    ) -> Result<(), StoreError> {
        check_triple(s, p)?;
        let g = self.intern_graph(graph)?;
        let (s_id, p_id, o_id) = (self.intern(s)?, self.intern(p)?, self.intern(o)?);
        let target = match o {
            TermValue::Triple { s, p, o } if p_id == REIFIES => {
                Some([self.intern(s)?, self.intern(p)?, self.intern(o)?])
            }
            _ => None,
        };
        self.rows.insert(
            Row {
                s: s_id,
                p: p_id,
                o: o_id,
                g,
                target,
            },
            true,
        );
        Ok(())
    }

    /// Removes one triple from the graph `graph`. A triple that is not there is
    /// ignored.
    ///
    /// # Errors
    ///
    /// Fails on blank nodes and if the store cannot be read.
    pub fn remove(
        &mut self,
        graph: &str,
        s: &TermValue,
        p: &TermValue,
        o: &TermValue,
    ) -> Result<(), StoreError> {
        let g = self.find(&TermValue::Iri(graph.to_owned()))?;
        let ids = (g, self.find(s)?, self.find(p)?, self.find(o)?);
        let (Some(g), Some(s), Some(p), Some(o_id)) = ids else {
            return Ok(());
        };
        let target = match o {
            TermValue::Triple { s, p: tp, o } if p == REIFIES => {
                match (self.find(s)?, self.find(tp)?, self.find(o)?) {
                    (Some(s), Some(p), Some(o)) => Some([s, p, o]),
                    _ => return Ok(()),
                }
            }
            _ => None,
        };
        self.rows.insert(
            Row {
                s,
                p,
                o: o_id,
                g,
                target,
            },
            false,
        );
        Ok(())
    }

    /// Adds the default graph of `data` to the graph `graph`.
    ///
    /// # Errors
    ///
    /// As [`Transaction::add`]. Also fails if `data` has named graphs.
    pub fn load(&mut self, graph: &str, data: &RdfDataset) -> Result<(), StoreError> {
        if data.named_graphs().next().is_some() {
            return Err(StoreError::Invalid(
                "expected triples without named graphs".to_owned(),
            ));
        }
        let g = self.intern_graph(graph)?;
        let mut known: Vec<Option<NodeId>> = vec![None; data.term_count()];
        let rows = data
            .quads()
            .chain(data.reifier_quads())
            .chain(data.annotation_quads());
        for quad in rows {
            let mut intern = |id: TermId| -> Result<NodeId, StoreError> {
                if let Some(id) = known[id.index()] {
                    return Ok(id);
                }
                let new = self.intern(&data.term_value(id))?;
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
            self.rows.insert(Row { s, p, o, g, target }, true);
        }
        Ok(())
    }

    /// Makes the graph `graph` equal to the default graph of `data`. Only the
    /// differences are written.
    ///
    /// # Errors
    ///
    /// As [`Transaction::load`].
    pub fn replace_graph(&mut self, graph: &str, data: &RdfDataset) -> Result<(), StoreError> {
        let id = self.intern_graph(graph)?;
        for (row, present) in &mut self.rows {
            if row.g == id {
                *present = false;
            }
        }
        let scope = GraphMatch::Named(id);
        for quad in self.before.quads_for_pattern(None, None, None, scope) {
            let row = Row {
                s: quad.s,
                p: quad.p,
                o: quad.o,
                g: id,
                target: None,
            };
            self.rows.insert(row, false);
        }
        for quad in self.before.reifier_quads_in_graph(scope) {
            let stored = self.before.resolve(quad.o)?;
            let target = match stored.term() {
                TermRef::Triple { s, p, o } => Some([s, p, o]),
                _ => None,
            };
            let row = Row {
                s: quad.s,
                p: quad.p,
                o: quad.o,
                g: id,
                target,
            };
            self.rows.insert(row, false);
        }
        if let Some(error) = self.before.read_error() {
            return Err(error.into());
        }
        self.load(graph, data)
    }

    /// Writes all changes to disk and makes them visible.
    ///
    /// # Errors
    ///
    /// Fails if the store cannot be read or written. Nothing is changed then.
    pub fn commit(mut self) -> Result<Summary, StoreError> {
        let k = &self.store.keyspaces;
        let mut summary = Summary::default();
        for (&row, &present) in &self.rows {
            let Row { s, p, o, g, target } = row;
            let keys = match target {
                Some([ts, tp, to]) => vec![
                    (&k.reifier_rtg, key([s, o, g])),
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
            let (index, first) = &keys[0];
            if self.before.contains_key(index, first)? == present {
                continue;
            }
            if present {
                summary.added += 1;
            } else {
                summary.removed += 1;
            }
            for (index, key) in keys {
                if present {
                    self.batch.insert(index, key, []);
                } else {
                    self.batch.remove(index, key);
                }
            }
        }
        self.batch
            .insert(&k.meta, "next_id", self.allocated.to_be_bytes());
        self.batch.commit()?;
        *self.next_id = self.allocated;
        Ok(summary)
    }

    /// The id of `term`, including terms added by this transaction.
    fn find(&self, term: &TermValue) -> Result<Option<NodeId>, StoreError> {
        let Some(encoded) = term::encode(term, |inner| self.find(inner))? else {
            return Ok(None);
        };
        match self.new_terms.get(&encoded) {
            Some(id) => Ok(Some(*id)),
            None => Ok(self.before.id_of_encoded(&encoded)?),
        }
    }

    /// The id of the graph `iri`, which is created if necessary.
    fn intern_graph(&mut self, iri: &str) -> Result<NodeId, StoreError> {
        let id = self.intern(&TermValue::Iri(iri.to_owned()))?;
        if !self.before.has_graph(id) {
            let inferred = u8::from(iri.starts_with(INFERRED_PREFIX));
            self.batch
                .insert(&self.store.keyspaces.graphs, id.0.to_be_bytes(), [inferred]);
        }
        Ok(id)
    }

    /// The id of `term`, which is created if necessary.
    fn intern(&mut self, term: &TermValue) -> Result<NodeId, StoreError> {
        check_iri(term)?;
        let encoded = term::encode(term, |inner| self.intern(inner).map(Some))?
            .expect("intern always returns an id");
        if let Some(id) = self.new_terms.get(&encoded) {
            return Ok(*id);
        }
        if let Some(id) = self.before.id_of_encoded(&encoded)? {
            return Ok(id);
        }
        let id = NodeId(self.allocated);
        self.allocated += 1;
        let k = &self.store.keyspaces;
        self.batch
            .insert(&k.ids, term::lookup_key(&encoded), id.0.to_be_bytes());
        self.batch
            .insert(&k.terms, id.0.to_be_bytes(), encoded.as_slice());
        self.new_terms.insert(encoded, id);
        Ok(id)
    }
}

fn check_iri(term: &TermValue) -> Result<(), StoreError> {
    match term {
        TermValue::Iri(iri) if purrdf::iri::is_absolute(iri).ok() != Some(true) => {
            Err(StoreError::Invalid(format!("not an absolute IRI: {iri}")))
        }
        _ => Ok(()),
    }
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
