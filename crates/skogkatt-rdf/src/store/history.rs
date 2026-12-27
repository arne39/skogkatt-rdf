//! Reading the history of revisioned objects.

use std::collections::{BTreeSet, HashMap, HashSet};

use purrdf::{DatasetView, GraphMatch, QuadIds, TermBox, TermRef, TermValue};
use purrdf_core::dataset_view::TermGuard;

use super::batch::Row;
use super::term::NodeId;
use super::{REIFIES, REVISIONS_GRAPH, ReadError, Snapshot, StoreError, invalid};
use crate::vocab;

/// One revision of an object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Revision {
    /// The IRI that reifiers refer to.
    pub iri: String,
    /// The position in the history, starting at 1.
    pub number: u64,
    /// Whether the revision is fixed. Only the last one can be open.
    pub published: bool,
}

/// A triple of an object or of one of its parts.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Statement {
    /// The graph that contains the triple.
    pub graph: String,
    /// The object or one of its parts.
    pub subject: TermValue,
    /// The property.
    pub predicate: TermValue,
    /// The value.
    pub object: TermValue,
}

/// What changed from one revision to another.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Diff {
    /// Triples of the first revision that the second does not contain.
    pub removed: Vec<Statement>,
    /// Triples of the second revision that the first does not contain.
    pub added: Vec<Statement>,
}

/// Who changed something, when and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Activity {
    /// The IRI of the transaction.
    pub iri: String,
    /// The IRI of the author.
    pub author: String,
    /// The end of the transaction, as `xsd:dateTime`.
    pub time: String,
    /// What the author gave as reason.
    pub reason: Option<String>,
}

/// A period in which an object had a triple.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    /// The IRI that stands for the triple in this period.
    pub reifier: String,
    /// The first revision with the triple.
    pub valid_from: String,
    /// The first revision without the triple.
    pub valid_until: Option<String>,
    /// The transaction that added the triple.
    pub added: Activity,
    /// The transaction that removed the triple.
    pub removed: Option<Activity>,
}

/// A revision as it is stored.
pub(super) struct StoredRevision {
    pub id: NodeId,
    pub number: u64,
    pub open: bool,
}

impl Snapshot {
    /// The revisions of the object `object`, oldest first. Empty if it has no
    /// history.
    ///
    /// # Errors
    ///
    /// Fails if the store cannot be read.
    pub fn revisions(&self, object: &str) -> Result<Vec<Revision>, StoreError> {
        let Some(object) = self.find_iri(object)? else {
            return Ok(Vec::new());
        };
        self.revisions_of(object)?
            .into_iter()
            .map(|revision| {
                Ok(Revision {
                    iri: self.iri(revision.id)?,
                    number: revision.number,
                    published: !revision.open,
                })
            })
            .collect()
    }

    /// All triples of `object` and its parts in the revision `number`, in a
    /// fixed order. The number 0 stands for the time before the first
    /// revision, when there were none.
    ///
    /// # Errors
    ///
    /// Fails if the object has no such revision or the store cannot be read.
    pub fn state(&self, object: &str, number: u64) -> Result<Vec<Statement>, StoreError> {
        let rows = self.rows_at(object, number)?;
        self.statements(&rows)
    }

    /// The number and the triples of the last published revision of `object`,
    /// each as in [`Snapshot::state`]. `None` if nothing was published yet.
    ///
    /// # Errors
    ///
    /// Fails if the store cannot be read.
    pub fn published_state(
        &self,
        object: &str,
    ) -> Result<Option<(u64, Vec<Statement>)>, StoreError> {
        let revisions = self.revisions(object)?;
        match revisions.iter().rfind(|revision| revision.published) {
            Some(revision) => Ok(Some((
                revision.number,
                self.state(object, revision.number)?,
            ))),
            None => Ok(None),
        }
    }

    /// Who added a triple of a revisioned object to `graph`, and who removed
    /// it. There is one entry for each time it was added, oldest first, and
    /// none if the triple has no history.
    ///
    /// # Errors
    ///
    /// Fails if the store cannot be read.
    pub fn origins(
        &self,
        graph: &str,
        s: &TermValue,
        p: &TermValue,
        o: &TermValue,
    ) -> Result<Vec<Origin>, StoreError> {
        let triple = TermValue::Triple {
            s: TermBox::new(s.clone()),
            p: TermBox::new(p.clone()),
            o: TermBox::new(o.clone()),
        };
        let ids = (
            self.find_iri(graph)?,
            self.id_of(&triple)?,
            self.find_iri(vocab::VALID_FROM)?,
        );
        let (Some(graph), Some(triple), Some(from)) = ids else {
            return Ok(Vec::new());
        };
        let mut origins = Vec::new();
        for quad in self.reifier_quads_for_target(triple, GraphMatch::Named(graph)) {
            // Reifiers without a first revision are not from the store.
            let Some(&from) = self.objects(quad.s, from, graph)?.first() else {
                continue;
            };
            let added = self
                .activity(quad.s, vocab::PROV_GENERATED_BY, graph)?
                .ok_or(ReadError::Corrupt("origin of a triple"))?;
            let until = match self.find_iri(vocab::VALID_UNTIL)? {
                Some(until) => self.objects(quad.s, until, graph)?.first().copied(),
                None => None,
            };
            origins.push(Origin {
                reifier: self.iri(quad.s)?,
                valid_from: self.iri(from)?,
                valid_until: until.map(|until| self.iri(until)).transpose()?,
                added,
                removed: self.activity(quad.s, vocab::PROV_INVALIDATED_BY, graph)?,
            });
        }
        self.check()?;
        // The names of activities grow with time.
        origins.sort_unstable_by(|a, b| a.added.iri.cmp(&b.added.iri));
        Ok(origins)
    }

    /// The transaction that `reifier` names with the property `p`.
    fn activity(
        &self,
        reifier: NodeId,
        p: &str,
        graph: NodeId,
    ) -> Result<Option<Activity>, StoreError> {
        let ids = (self.find_iri(p)?, self.find_iri(REVISIONS_GRAPH)?);
        let (Some(p), Some(revisions)) = ids else {
            return Ok(None);
        };
        let Some(&activity) = self.objects(reifier, p, graph)?.first() else {
            return Ok(None);
        };
        let text = |p: &str| -> Result<Option<String>, StoreError> {
            let Some(p) = self.find_iri(p)? else {
                return Ok(None);
            };
            let Some(&value) = self.objects(activity, p, revisions)?.first() else {
                return Ok(None);
            };
            Ok(match self.value(value)? {
                TermValue::Iri(text)
                | TermValue::Literal {
                    lexical_form: text, ..
                } => Some(text),
                _ => None,
            })
        };
        let missing = || ReadError::Corrupt("transaction");
        Ok(Some(Activity {
            iri: self.iri(activity)?,
            author: text(vocab::PROV_ASSOCIATED_WITH)?.ok_or_else(missing)?,
            time: text(vocab::PROV_ENDED_AT)?.ok_or_else(missing)?,
            reason: text(vocab::RDFS_COMMENT)?,
        }))
    }

    /// Compares two revisions of `object`, each as in [`Snapshot::state`].
    ///
    /// # Errors
    ///
    /// Fails if the object has no such revision or the store cannot be read.
    pub fn diff(&self, object: &str, from: u64, to: u64) -> Result<Diff, StoreError> {
        let (from, to) = (self.rows_at(object, from)?, self.rows_at(object, to)?);
        Ok(Diff {
            removed: self.statements(from.difference(&to))?,
            added: self.statements(to.difference(&from))?,
        })
    }

    /// The IRI of the reifier that stands for a current triple of a revisioned
    /// object in `graph`. `None` if the triple is not there or has no history.
    ///
    /// Other objects can use it as a value to refer to this triple. It stays
    /// when the triple is removed and then has `sk:validUntil`. A mention
    /// inside a triple term does not keep the reifier of a triple that was
    /// never published.
    ///
    /// # Errors
    ///
    /// Fails on blank nodes and if the store cannot be read.
    pub fn reifier(
        &self,
        graph: &str,
        s: &TermValue,
        p: &TermValue,
        o: &TermValue,
    ) -> Result<Option<String>, StoreError> {
        let triple = TermValue::Triple {
            s: TermBox::new(s.clone()),
            p: TermBox::new(p.clone()),
            o: TermBox::new(o.clone()),
        };
        let ids = (
            self.find_iri(graph)?,
            self.id_of(&triple)?,
            self.find_iri(vocab::VALID_FROM)?,
        );
        let (Some(graph), Some(triple), Some(from)) = ids else {
            return Ok(None);
        };
        let until = self.find_iri(vocab::VALID_UNTIL)?;
        let scope = GraphMatch::Named(graph);
        for quad in self.reifier_quads_for_target(triple, scope) {
            let ended = match until {
                Some(until) => !self.objects(quad.s, until, graph)?.is_empty(),
                None => false,
            };
            if !ended && !self.objects(quad.s, from, graph)?.is_empty() {
                return self.iri(quad.s).map(Some);
            }
        }
        self.check()?;
        Ok(None)
    }

    /// The revisions of `object` in ascending order.
    pub(super) fn revisions_of(&self, object: NodeId) -> Result<Vec<StoredRevision>, StoreError> {
        let ids = (
            self.find_iri(REVISIONS_GRAPH)?,
            self.find_iri(vocab::PROV_SPECIALIZATION_OF)?,
            self.find_iri(vocab::REVISION_NUMBER)?,
            self.find_iri(vocab::STATUS)?,
            self.find_iri(vocab::OPEN)?,
        );
        let (Some(graph), Some(specialization), Some(number), Some(status), Some(open)) = ids
        else {
            return Ok(Vec::new());
        };
        let mut revisions = Vec::new();
        for id in self.subjects(specialization, object, graph)? {
            let number = match self.objects(id, number, graph)?[..] {
                [number] => match self.value(number)? {
                    TermValue::Literal { lexical_form, .. } => lexical_form.parse().ok(),
                    _ => None,
                },
                _ => None,
            };
            revisions.push(StoredRevision {
                id,
                number: number.ok_or(ReadError::Corrupt("revision number"))?,
                open: self.objects(id, status, graph)?.contains(&open),
            });
        }
        revisions.sort_unstable_by_key(|revision| revision.number);
        Ok(revisions)
    }

    /// The rows of `object` and its parts in the revision `number`.
    pub(super) fn rows_at(&self, object: &str, number: u64) -> Result<HashSet<Row>, StoreError> {
        let revisions = match self.find_iri(object)? {
            Some(id) => self.revisions_of(id)?,
            None => Vec::new(),
        };
        if number != 0 && !revisions.iter().any(|revision| revision.number == number) {
            return Err(StoreError::NoRevision {
                object: object.to_owned(),
                number,
            });
        }
        // Until the first change there is no `sk:validUntil`.
        let until = self.find_iri(vocab::VALID_UNTIL)?;
        let numbers: HashMap<NodeId, u64> = revisions.iter().map(|r| (r.id, r.number)).collect();
        let mut rows = HashSet::new();
        for revision in revisions.iter().filter(|r| r.number <= number) {
            let from = self
                .find_iri(vocab::VALID_FROM)?
                .ok_or(ReadError::Corrupt("revision"))?;
            for note in self.quads_for_pattern(None, Some(from), Some(revision.id), GraphMatch::Any)
            {
                let Some(graph) = note.g else { continue };
                let ended = match until {
                    Some(until) => self.objects(note.s, until, graph)?,
                    None => Vec::new(),
                };
                if ended
                    .iter()
                    .any(|end| numbers.get(end).is_none_or(|end| *end <= number))
                {
                    continue;
                }
                for binding in self.reifier_quads_of(note.s) {
                    if binding.g != Some(graph) {
                        continue;
                    }
                    if let TermRef::Triple { s, p, o } = self.read_term(binding.o)?.term() {
                        let g = Some(graph);
                        rows.insert(self.stored_row(QuadIds { s, p, o, g })?);
                    }
                }
            }
        }
        self.check()?;
        Ok(rows)
    }

    /// The row for a quad of a named graph.
    pub(super) fn stored_row(&self, quad: QuadIds<NodeId>) -> Result<Row, StoreError> {
        let target = if quad.p == REIFIES {
            match self.read_term(quad.o)?.term() {
                TermRef::Triple { s, p, o } => Some([s, p, o]),
                _ => None,
            }
        } else {
            None
        };
        Ok(Row {
            s: quad.s,
            p: quad.p,
            o: quad.o,
            g: quad.g.ok_or(ReadError::Corrupt("graph of a triple"))?,
            target,
        })
    }

    pub(super) fn subjects(
        &self,
        p: NodeId,
        o: NodeId,
        g: NodeId,
    ) -> Result<Vec<NodeId>, StoreError> {
        let quads = self.quads_for_pattern(None, Some(p), Some(o), GraphMatch::Named(g));
        let subjects = quads.map(|quad| quad.s).collect();
        self.check()?;
        Ok(subjects)
    }

    pub(super) fn objects(
        &self,
        s: NodeId,
        p: NodeId,
        g: NodeId,
    ) -> Result<Vec<NodeId>, StoreError> {
        let quads = self.quads_for_pattern(Some(s), Some(p), None, GraphMatch::Named(g));
        let objects = quads.map(|quad| quad.o).collect();
        self.check()?;
        Ok(objects)
    }

    fn statements<'r>(
        &self,
        rows: impl IntoIterator<Item = &'r Row>,
    ) -> Result<Vec<Statement>, StoreError> {
        let statements = rows
            .into_iter()
            .map(|row| {
                Ok(Statement {
                    graph: self.iri(row.g)?,
                    subject: self.value(row.s)?,
                    predicate: self.value(row.p)?,
                    object: self.value(row.o)?,
                })
            })
            .collect::<Result<BTreeSet<_>, StoreError>>()?;
        Ok(statements.into_iter().collect())
    }

    fn find_iri(&self, iri: &str) -> Result<Option<NodeId>, StoreError> {
        self.id_of(&TermValue::Iri(iri.to_owned()))
    }

    fn value(&self, id: NodeId) -> Result<TermValue, StoreError> {
        let value = self.term_value(id);
        self.check()?;
        value.map_err(invalid)
    }

    pub(super) fn iri(&self, id: NodeId) -> Result<String, StoreError> {
        match self.read_term(id)?.term() {
            TermRef::Iri(iri) => Ok(iri.to_owned()),
            _ => Err(ReadError::Corrupt("IRI").into()),
        }
    }
}
