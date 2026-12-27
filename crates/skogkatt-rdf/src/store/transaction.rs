//! Writing with an author and a history.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use purrdf::{DatasetView, GraphMatch, RdfDataset, TermBox, TermValue};

use super::batch::{Batch, Row, Summary, is_history};
use super::history::StoredRevision;
use super::term::NodeId;
use super::{
    INFERRED_PREFIX, MANAGED_PREFIX, PARTS_GRAPH, REIFIES, REVISIONS_GRAPH, ReadError, StoreError,
    invalid,
};
use crate::vocab;

/// A set of changes by one author. It takes effect as a whole, or not at all
/// if it is dropped without [`Transaction::commit`].
///
/// Only data graphs can be changed. The history of revisioned objects follows
/// from the changes and cannot be written directly.
///
/// To refer to a single triple of an object, use its reifier from
/// [`super::Snapshot::reifier`] as a value. The store keeps such reifiers.
pub struct Transaction<'a> {
    batch: Batch<'a>,
    author: String,
    reason: Option<String>,
}

impl<'a> Transaction<'a> {
    pub(super) fn new(
        batch: Batch<'a>,
        author: &str,
        reason: Option<&str>,
    ) -> Result<Self, StoreError> {
        if purrdf::iri::is_absolute(author).ok() != Some(true) {
            return Err(invalid(format!("the author must be an IRI: {author}")));
        }
        Ok(Self {
            batch,
            author: author.to_owned(),
            reason: reason.map(str::to_owned),
        })
    }

    /// Adds one triple to the graph `graph`.
    ///
    /// # Errors
    ///
    /// Fails on blank nodes, on relative IRIs, if subject or predicate is not
    /// an IRI, and if only the store may write the triple.
    pub fn add(
        &mut self,
        graph: &str,
        s: &TermValue,
        p: &TermValue,
        o: &TermValue,
    ) -> Result<(), StoreError> {
        check_writable(graph, s, p)?;
        let g = self.batch.intern_graph(graph)?;
        let row = self.batch.row(g, s, p, o)?;
        self.batch.set(row, true);
        Ok(())
    }

    /// Removes one triple from the graph `graph`. A triple that is not there is
    /// ignored.
    ///
    /// # Errors
    ///
    /// Fails on blank nodes, if only the store may write the triple, and if the
    /// store cannot be read.
    pub fn remove(
        &mut self,
        graph: &str,
        s: &TermValue,
        p: &TermValue,
        o: &TermValue,
    ) -> Result<(), StoreError> {
        check_writable(graph, s, p)?;
        if let Some(row) = self.batch.find_row(graph, s, p, o)? {
            self.batch.set(row, false);
        }
        Ok(())
    }

    /// Adds the default graph of `data` to the graph `graph`.
    ///
    /// Blank nodes are replaced by IRIs that depend only on the graph and on
    /// what `data` says about them. History in `data` is accepted if the store
    /// contains exactly the same, so an exported graph can be edited and read
    /// again.
    ///
    /// # Errors
    ///
    /// Fails on invalid IRIs, if `data` has named graphs, and if it contains
    /// history that the store does not.
    pub fn load(&mut self, graph: &str, data: &RdfDataset) -> Result<(), StoreError> {
        check_graph(graph)?;
        for (row, history) in self.batch.read(graph, data)? {
            if !history {
                self.batch.set(row, true);
            } else if !self.batch.is_stored(&row)? {
                return Err(StoreError::Managed(format!(
                    "the history <{}> <{}>",
                    self.batch.iri(row.s)?,
                    self.batch.iri(row.p)?
                )));
            }
        }
        Ok(())
    }

    /// Removes the triples of `data` from the graph `graph`. Triples that are
    /// not there are ignored. Blank nodes stand for the IRIs that
    /// [`Transaction::load`] gives to the same description.
    ///
    /// # Errors
    ///
    /// Fails on invalid IRIs, and if `data` has named graphs or contains
    /// history.
    pub fn unload(&mut self, graph: &str, data: &RdfDataset) -> Result<(), StoreError> {
        check_graph(graph)?;
        for (row, history) in self.batch.read(graph, data)? {
            if history {
                return Err(StoreError::Managed(format!(
                    "the history <{}> <{}>",
                    self.batch.iri(row.s)?,
                    self.batch.iri(row.p)?
                )));
            }
            self.batch.set(row, false);
        }
        Ok(())
    }

    /// Makes the triples about `object` and its parts in the graph `graph`
    /// equal to `data`. Only the differences are written. Other graphs stay as
    /// they are, and so do parts that are revisioned objects themselves.
    ///
    /// # Errors
    ///
    /// As [`Transaction::load`], and if `data` describes anything other than
    /// the object and its parts.
    pub fn replace_object(
        &mut self,
        graph: &str,
        object: &str,
        data: &RdfDataset,
    ) -> Result<(), StoreError> {
        check_graph(graph)?;
        if is_history(object, "") {
            return Err(StoreError::Managed(format!("<{object}>")));
        }
        let g = self.batch.intern_graph(graph)?;
        let object = self.batch.intern(&iri(object))?;
        let terms = Terms::new(&mut self.batch)?;
        let changes = self.batch.changes()?;
        let view = View::new(&self.batch, &terms, &changes)?;
        let mut obsolete = Vec::new();
        for node in view.with_parts(object, |_| true)? {
            obsolete.extend(view.rows(Some(node), None, None, true)?);
        }
        for row in obsolete.into_iter().filter(|row| row.g == g) {
            self.batch.set(row, false);
        }
        self.load(graph, data)?;

        let described: HashSet<Row> = self
            .batch
            .read(graph, data)?
            .into_iter()
            .filter(|(_, history)| !history)
            .map(|(row, _)| row)
            .collect();
        let changes = self.batch.changes()?;
        let view = View::new(&self.batch, &terms, &changes)?;
        let is_wanted = |row: &Row| row.g != g || described.contains(row);
        let nodes = view.with_parts(object, is_wanted)?;
        // Nodes that only now became parts can have other triples.
        let mut obsolete = Vec::new();
        for &node in &nodes {
            obsolete.extend(view.rows(Some(node), None, None, true)?);
        }
        for row in obsolete.into_iter().filter(|row| !is_wanted(row)) {
            self.batch.set(row, false);
        }
        let subjects: BTreeSet<NodeId> = described.iter().map(|row| row.s).collect();
        if let Some(other) = subjects.difference(&nodes).next() {
            return Err(invalid(format!(
                "<{}> is neither <{}> nor one of its parts",
                self.batch.iri(*other)?,
                self.batch.iri(object)?
            )));
        }
        Ok(())
    }

    /// See [`super::Store::declare_parts`].
    pub(super) fn declare_parts(&mut self, properties: &[&str]) -> Result<(), StoreError> {
        let g = self.batch.intern_graph(PARTS_GRAPH)?;
        let (p, o) = (iri(vocab::RDF_TYPE), iri(vocab::PART_PROPERTY));
        for row in self.batch.stored_in(g)? {
            if self.batch.iri(row.p)? == vocab::RDF_TYPE {
                self.batch.set(row, false);
            }
        }
        for property in properties {
            let row = self.batch.row(g, &iri(property), &p, &o)?;
            self.batch.set(row, true);
        }
        Ok(())
    }

    /// Makes the graph `graph` equal to the default graph of `data`, apart from
    /// the history. Only the differences are written.
    ///
    /// # Errors
    ///
    /// As [`Transaction::load`].
    pub fn replace_graph(&mut self, graph: &str, data: &RdfDataset) -> Result<(), StoreError> {
        check_graph(graph)?;
        let g = self.batch.intern_graph(graph)?;
        let stored = self.batch.stored_in(g)?;
        let valid_from = self.batch.find(&iri(vocab::VALID_FROM))?;
        let reifiers: HashSet<NodeId> = stored
            .iter()
            .filter(|row| Some(row.p) == valid_from)
            .map(|row| row.s)
            .collect();
        let touched: Vec<Row> = self.batch.touched().collect();
        for row in stored.into_iter().chain(touched) {
            if row.g == g && !reifiers.contains(&row.s) {
                self.batch.set(row, false);
            }
        }
        self.load(graph, data)
    }

    /// Gives `object` the state it had in the revision `number`, which may also
    /// be 0 for no triples at all.
    ///
    /// This is a change like any other: it belongs to the open revision, and
    /// the history stays. Triples of parts are restored and removed as well,
    /// except for nodes that are revisioned objects themselves by now or belong
    /// to another one.
    ///
    /// # Errors
    ///
    /// Fails if the object has no such revision or the store cannot be read.
    pub fn revert(&mut self, object: &str, number: u64) -> Result<(), StoreError> {
        let wanted = self.batch.before.rows_at(object, number)?;
        let object = self.batch.intern(&iri(object))?;
        let terms = Terms::new(&mut self.batch)?;
        let changes = self.batch.changes()?;
        let mut view = View::new(&self.batch, &terms, &changes)?;

        let mut nodes = BTreeSet::from([object]);
        if view.is_revisioned(object, true)? {
            nodes = view.with_parts(object, |_| true)?;
        }
        // Old parts come back if the restored links lead to them. Those that
        // have an owner by now belong to another object.
        let mut links: HashMap<NodeId, Vec<NodeId>> = HashMap::new();
        for row in &wanted {
            if view.is_part_property(row.p, true)? && view.can_be_part(row.o)? {
                links.entry(row.s).or_default().push(row.o);
            }
        }
        let mut seen = HashSet::from([object]);
        let mut queue = vec![object];
        while let Some(node) = queue.pop() {
            for &part in links.get(&node).into_iter().flatten() {
                let is_free = nodes.contains(&part) || view.owner(part, true)?.is_none();
                if is_free && seen.insert(part) {
                    nodes.insert(part);
                    queue.push(part);
                }
            }
        }
        let mut obsolete = Vec::new();
        for &node in &nodes {
            obsolete.extend(view.rows(Some(node), None, None, true)?);
        }
        for row in obsolete {
            self.batch.set(row, false);
        }
        for row in wanted.into_iter().filter(|row| nodes.contains(&row.s)) {
            self.batch.set(row, true);
        }
        Ok(())
    }

    /// Writes all changes and their history to disk and makes them visible.
    /// The summary does not count the history.
    ///
    /// # Errors
    ///
    /// Fails if a part belongs to several objects, or if the store cannot be
    /// read or written. Nothing is changed then.
    pub fn commit(mut self) -> Result<Summary, StoreError> {
        let changes = self.batch.changes()?;
        if changes.is_empty() {
            return Ok(Summary::default());
        }
        let mut writer = Writer::new(&mut self.batch, &self.author, self.reason.as_deref())?;
        writer.added_values = changes
            .iter()
            .filter(|(_, present)| *present)
            .map(|(row, _)| row.o)
            .collect();
        let events = events(writer.batch, &writer.terms, &changes)?;
        let mut drafts = Vec::new();
        for (object, events) in events {
            let revision = writer.open_revision(object)?;
            for row in events.ended {
                drafts.extend(writer.end(row, &revision)?);
            }
            for row in events.begun {
                writer.begin(row, &revision)?;
            }
        }
        writer.finish_drafts(drafts)?;
        self.batch.commit()?;
        Ok(Summary::of(&changes))
    }
}

/// See [`super::Store::publish`].
pub(super) fn publish(
    batch: Batch<'_>,
    objects: &[&str],
    author: &str,
    reason: Option<&str>,
) -> Result<(), StoreError> {
    // Checks the author.
    let Transaction { mut batch, .. } = Transaction::new(batch, author, reason)?;
    if objects.is_empty() {
        return Ok(());
    }
    let mut writer = Writer::new(&mut batch, author, reason)?;
    for object in objects.iter().collect::<BTreeSet<_>>() {
        let revision = match writer.batch.find(&iri(object))? {
            Some(id) => writer.latest_revision(id)?,
            None => None,
        };
        match revision {
            Some(revision) if revision.open => writer.publish(&revision)?,
            _ => return Err(StoreError::NothingToPublish((*object).to_owned())),
        }
    }
    batch.commit()?;
    Ok(())
}

fn check_graph(graph: &str) -> Result<(), StoreError> {
    if graph.starts_with(INFERRED_PREFIX) || graph.starts_with(MANAGED_PREFIX) {
        return Err(StoreError::Managed(format!("the graph <{graph}>")));
    }
    Ok(())
}

fn check_writable(graph: &str, s: &TermValue, p: &TermValue) -> Result<(), StoreError> {
    check_graph(graph)?;
    match (s, p) {
        (TermValue::Iri(s), TermValue::Iri(p)) if is_history(s, p) => {
            Err(StoreError::Managed(format!("the history <{s}> <{p}>")))
        }
        _ => Ok(()),
    }
}

fn iri(iri: &str) -> TermValue {
    TermValue::Iri(iri.to_owned())
}

fn literal(text: &str, datatype: &str) -> TermValue {
    TermValue::Literal {
        lexical_form: text.to_owned(),
        datatype: datatype.to_owned(),
        language: None,
        direction: None,
    }
}

/// The ids of the terms that decide about the history.
struct Terms {
    rdf_type: NodeId,
    revisioned: NodeId,
    part_property: NodeId,
    valid_from: NodeId,
    valid_until: NodeId,
    invalidated_by: NodeId,
    /// The graph with the revisions.
    revisions: NodeId,
}

impl Terms {
    fn new(batch: &mut Batch<'_>) -> Result<Self, StoreError> {
        let mut id = |term| batch.intern(&iri(term));
        Ok(Self {
            rdf_type: id(vocab::RDF_TYPE)?,
            revisioned: id(vocab::REVISIONED_OBJECT)?,
            part_property: id(vocab::PART_PROPERTY)?,
            valid_from: id(vocab::VALID_FROM)?,
            valid_until: id(vocab::VALID_UNTIL)?,
            invalidated_by: id(vocab::PROV_INVALIDATED_BY)?,
            revisions: batch.intern_graph(REVISIONS_GRAPH)?,
        })
    }
}

/// The triples of one object that a transaction ends and begins.
#[derive(Default)]
struct Events {
    ended: Vec<Row>,
    begun: Vec<Row>,
}

/// Assigns the changes to revisioned objects. Changes elsewhere have no
/// history and are left out.
///
/// A triple also ends or begins when its subject moves to another object, or
/// becomes or ceases to be revisioned.
fn events(
    batch: &Batch<'_>,
    terms: &Terms,
    changes: &[(Row, bool)],
) -> Result<BTreeMap<NodeId, Events>, StoreError> {
    let mut view = View::new(batch, terms, changes)?;

    // Nodes that may belong to another object than before.
    let mut queue = Vec::new();
    for (row, _) in changes {
        if row.p == terms.rdf_type && row.o == terms.revisioned {
            queue.push(row.s);
        } else if row.p == terms.rdf_type && row.o == terms.part_property {
            for after in [false, true] {
                let links = view.rows(None, Some(row.s), None, after)?;
                queue.extend(links.iter().map(|link| link.o));
            }
        }
        if view.parts.contains(&row.p) {
            queue.push(row.o);
        }
    }
    let mut moved = BTreeSet::new();
    while let Some(node) = queue.pop() {
        if moved.contains(&node) || view.owner(node, false)? == view.owner(node, true)? {
            continue;
        }
        moved.insert(node);
        for after in [false, true] {
            queue.extend(view.children(node, after, |_| true)?);
        }
    }

    let mut events: BTreeMap<NodeId, Events> = BTreeMap::new();
    for (row, present) in changes {
        if moved.contains(&row.s) {
            continue;
        }
        if let Some(object) = view.owner(row.s, true)? {
            let events = events.entry(object).or_default();
            if *present {
                events.begun.push(*row);
            } else {
                events.ended.push(*row);
            }
        }
    }
    for node in moved {
        if let Some(object) = view.owner(node, false)? {
            let rows = view.rows(Some(node), None, None, false)?;
            if !rows.is_empty() {
                events.entry(object).or_default().ended.extend(rows);
            }
        }
        if let Some(object) = view.owner(node, true)? {
            let rows = view.rows(Some(node), None, None, true)?;
            if !rows.is_empty() {
                events.entry(object).or_default().begun.extend(rows);
            }
        }
    }
    Ok(events)
}

/// The data graphs before and after a transaction.
struct View<'v, 'a> {
    batch: &'v Batch<'a>,
    terms: &'v Terms,
    changes: &'v [(Row, bool)],
    by_subject: HashMap<NodeId, Vec<usize>>,
    by_object: HashMap<NodeId, Vec<usize>>,
    /// Properties that are part properties before or after.
    parts: BTreeSet<NodeId>,
    owners: HashMap<(NodeId, bool), Option<NodeId>>,
}

impl<'v, 'a> View<'v, 'a> {
    fn new(
        batch: &'v Batch<'a>,
        terms: &'v Terms,
        changes: &'v [(Row, bool)],
    ) -> Result<Self, StoreError> {
        let mut view = Self {
            batch,
            terms,
            changes,
            by_subject: HashMap::new(),
            by_object: HashMap::new(),
            parts: BTreeSet::new(),
            owners: HashMap::new(),
        };
        for (index, (row, _)) in changes.iter().enumerate() {
            view.by_subject.entry(row.s).or_default().push(index);
            view.by_object.entry(row.o).or_default().push(index);
        }
        for after in [false, true] {
            let declarations =
                view.rows(None, Some(terms.rdf_type), Some(terms.part_property), after)?;
            view.parts.extend(declarations.iter().map(|row| row.s));
        }
        Ok(view)
    }

    /// The rows of all data graphs that match a pattern.
    fn rows(
        &self,
        s: Option<NodeId>,
        p: Option<NodeId>,
        o: Option<NodeId>,
        after: bool,
    ) -> Result<Vec<Row>, StoreError> {
        let before = &self.batch.before;
        let mut rows = Vec::new();
        // Nothing is stored about a new term.
        if ![s, p, o]
            .into_iter()
            .flatten()
            .any(|id| self.batch.is_new(id))
        {
            let reifiers = match (s, p) {
                (Some(s), None) => Some(before.reifier_quads_of(s)),
                _ => None,
            };
            for quad in before
                .quads_for_pattern(s, p, o, GraphMatch::Any)
                .chain(reifiers.into_iter().flatten())
            {
                if quad
                    .g
                    .is_some_and(|g| g != self.terms.revisions && !before.is_inferred(g))
                {
                    rows.push(self.batch.before.stored_row(quad)?);
                }
            }
            before.check()?;
        }
        if !after {
            return Ok(rows);
        }
        let all: Vec<usize>;
        let candidates = match (s, o) {
            (Some(s), _) => self.by_subject.get(&s).map_or(&[][..], Vec::as_slice),
            (None, Some(o)) => self.by_object.get(&o).map_or(&[][..], Vec::as_slice),
            (None, None) => {
                all = (0..self.changes.len()).collect();
                &all
            }
        };
        let mut removed = HashSet::new();
        let mut added = Vec::new();
        for &index in candidates {
            let (row, present) = self.changes[index];
            let matches = s.is_none_or(|s| s == row.s)
                && p.is_none_or(|p| p == row.p)
                && o.is_none_or(|o| o == row.o);
            if matches && present {
                added.push(row);
            } else if matches {
                removed.insert(row);
            }
        }
        rows.retain(|row| !removed.contains(row));
        rows.extend(added);
        Ok(rows)
    }

    /// The parts that `node` has through rows with `counts`.
    fn children(
        &self,
        node: NodeId,
        after: bool,
        counts: impl Fn(&Row) -> bool,
    ) -> Result<Vec<NodeId>, StoreError> {
        let mut children = Vec::new();
        for row in self.links(after, |property| (Some(node), property, None))? {
            if counts(&row) && self.can_be_part(row.o)? {
                children.push(row.o);
            }
        }
        Ok(children)
    }

    /// Literals have no triples, and the triples of a reifier belong to the
    /// history of what it reifies.
    fn can_be_part(&self, node: NodeId) -> Result<bool, StoreError> {
        Ok(match self.batch.value(node)? {
            TermValue::Iri(iri) => !is_history(&iri, ""),
            _ => false,
        })
    }

    /// `object` and all its parts after the changes, without those that are
    /// revisioned objects themselves. Only links with `counts` are followed.
    fn with_parts(
        &self,
        object: NodeId,
        counts: impl Fn(&Row) -> bool,
    ) -> Result<BTreeSet<NodeId>, StoreError> {
        let mut nodes = BTreeSet::from([object]);
        let mut queue = vec![object];
        while let Some(node) = queue.pop() {
            for part in self.children(node, true, &counts)? {
                if !nodes.contains(&part) && !self.is_revisioned(part, true)? {
                    nodes.insert(part);
                    queue.push(part);
                }
            }
        }
        Ok(nodes)
    }

    fn is_part_property(&self, node: NodeId, after: bool) -> Result<bool, StoreError> {
        if !self.parts.contains(&node) {
            return Ok(false);
        }
        let (p, o) = (self.terms.rdf_type, self.terms.part_property);
        Ok(!self.rows(Some(node), Some(p), Some(o), after)?.is_empty())
    }

    fn is_revisioned(&self, node: NodeId, after: bool) -> Result<bool, StoreError> {
        let (p, o) = (self.terms.rdf_type, self.terms.revisioned);
        Ok(!self.rows(Some(node), Some(p), Some(o), after)?.is_empty())
    }

    /// The nodes that have `node` as a part.
    fn parents(&self, node: NodeId, after: bool) -> Result<BTreeSet<NodeId>, StoreError> {
        let links = self.links(after, |property| (None, property, Some(node)))?;
        Ok(links.iter().map(|row| row.s).collect())
    }

    /// The rows with a part property that match a pattern.
    fn links(
        &self,
        after: bool,
        pattern: impl Fn(Option<NodeId>) -> (Option<NodeId>, Option<NodeId>, Option<NodeId>),
    ) -> Result<Vec<Row>, StoreError> {
        let mut links = Vec::new();
        for &property in &self.parts {
            if self.is_part_property(property, after)? {
                let (s, p, o) = pattern(Some(property));
                links.extend(self.rows(s, p, o, after)?);
            }
        }
        Ok(links)
    }

    /// The revisioned object that `node` is or belongs to.
    fn owner(&mut self, node: NodeId, after: bool) -> Result<Option<NodeId>, StoreError> {
        if let Some(owner) = self.owners.get(&(node, after)) {
            return Ok(*owner);
        }
        let mut owner = None;
        let mut seen = HashSet::from([node]);
        let mut queue = Vec::new();
        if self.can_be_part(node)? {
            queue.push(node);
        }
        // Whether every node on the way has the same owner as `node`.
        let mut is_chain = true;
        while let Some(next) = queue.pop() {
            let found = if let Some(known) = self.owners.get(&(next, after)) {
                *known
            } else if self.is_revisioned(next, after)? {
                Some(next)
            } else {
                let parents = self.parents(next, after)?;
                is_chain &= parents.len() <= 1;
                queue.extend(parents.into_iter().filter(|parent| seen.insert(*parent)));
                None
            };
            match (owner, found) {
                (Some(first), Some(second)) if first != second => {
                    return Err(StoreError::SharedPart {
                        part: self.batch.iri(node)?,
                        first: self.batch.iri(first)?,
                        second: self.batch.iri(second)?,
                    });
                }
                _ => owner = owner.or(found),
            }
        }
        // Long chains of parts would take quadratic time otherwise.
        if is_chain || owner.is_none() {
            let known = seen.into_iter().map(|node| ((node, after), owner));
            self.owners.extend(known);
        } else {
            self.owners.insert((node, after), owner);
        }
        Ok(owner)
    }
}

/// Writes revisions and reifiers for one activity.
struct Writer<'b, 'a> {
    batch: &'b mut Batch<'a>,
    terms: Terms,
    author: TermValue,
    activity: TermValue,
    time: TermValue,
    /// The objects of all triples that the transaction adds.
    added_values: HashSet<NodeId>,
}

impl<'b, 'a> Writer<'b, 'a> {
    /// Records the activity.
    fn new(
        batch: &'b mut Batch<'a>,
        author: &str,
        reason: Option<&str>,
    ) -> Result<Self, StoreError> {
        batch.allow_history();
        let terms = Terms::new(batch)?;
        let activity = format!("{}{}", vocab::TRANSACTION_PREFIX, uuid::Uuid::now_v7());
        let time = jiff::Timestamp::now().to_string();
        let mut writer = Self {
            batch,
            terms,
            author: iri(author),
            activity: iri(&activity),
            time: literal(&time, vocab::XSD_DATE_TIME),
            added_values: HashSet::new(),
        };
        let activity = writer.activity.clone();
        writer.describe(&activity, vocab::RDF_TYPE, &iri(vocab::PROV_ACTIVITY))?;
        writer.describe(&activity, vocab::PROV_ASSOCIATED_WITH, &iri(author))?;
        writer.describe(&activity, vocab::PROV_ENDED_AT, &writer.time.clone())?;
        if let Some(reason) = reason {
            let reason = literal(reason, vocab::XSD_STRING);
            writer.describe(&activity, vocab::RDFS_COMMENT, &reason)?;
        }
        Ok(writer)
    }

    /// Adds a triple to the graph with the revisions.
    fn describe(&mut self, s: &TermValue, p: &str, o: &TermValue) -> Result<(), StoreError> {
        let row = self.batch.row(self.terms.revisions, s, &iri(p), o)?;
        self.batch.set(row, true);
        Ok(())
    }

    fn latest_revision(&self, object: NodeId) -> Result<Option<StoredRevision>, StoreError> {
        if self.batch.is_new(object) {
            return Ok(None);
        }
        Ok(self.batch.before.revisions_of(object)?.pop())
    }

    /// The open revision of `object`, which is created if necessary.
    fn open_revision(&mut self, object: NodeId) -> Result<StoredRevision, StoreError> {
        let latest = self.latest_revision(object)?;
        let number = match &latest {
            Some(revision) if revision.open => return Ok(latest.expect("just matched")),
            Some(revision) => revision.number + 1,
            None => 1,
        };
        let object = self.batch.iri(object)?;
        let revision = iri(&format!("{object}/r{number}"));
        let object = iri(&object);
        self.describe(&revision, vocab::RDF_TYPE, &iri(vocab::REVISION))?;
        self.describe(&revision, vocab::RDF_TYPE, &iri(vocab::PROV_ENTITY))?;
        self.describe(&revision, vocab::PROV_SPECIALIZATION_OF, &object)?;
        self.describe(&object, vocab::PAV_HAS_VERSION, &revision)?;
        let text = literal(&number.to_string(), vocab::XSD_INTEGER);
        self.describe(&revision, vocab::REVISION_NUMBER, &text)?;
        self.describe(&revision, vocab::STATUS, &iri(vocab::OPEN))?;
        if let Some(previous) = latest {
            let previous = self.batch.value(previous.id)?;
            self.describe(&revision, vocab::PROV_REVISION_OF, &previous)?;
            self.describe(&revision, vocab::PAV_PREVIOUS_VERSION, &previous)?;
        }
        Ok(StoredRevision {
            id: self.batch.intern(&revision)?,
            number,
            open: true,
        })
    }

    fn publish(&mut self, revision: &StoredRevision) -> Result<(), StoreError> {
        let subject = self.batch.value(revision.id)?;
        let status = iri(vocab::STATUS);
        let open = self
            .batch
            .row(self.terms.revisions, &subject, &status, &iri(vocab::OPEN))?;
        self.batch.set(open, false);
        self.describe(&subject, vocab::STATUS, &iri(vocab::PUBLISHED))?;
        let version = literal(&revision.number.to_string(), vocab::XSD_STRING);
        self.describe(&subject, vocab::PAV_VERSION, &version)?;
        self.describe(&subject, vocab::PROV_GENERATED_AT, &self.time.clone())?;
        self.describe(&subject, vocab::PROV_ATTRIBUTED_TO, &self.author.clone())?;
        self.describe(&subject, vocab::PROV_GENERATED_BY, &self.activity.clone())
    }

    /// The stored reifiers of the triple in `row` with their first and, if any,
    /// their last revision.
    fn reifiers(&self, row: Row) -> Result<Vec<(Row, NodeId, Option<NodeId>)>, StoreError> {
        let Some(triple) = self.batch.find(&self.triple(row)?)? else {
            return Ok(Vec::new());
        };
        if self.batch.is_new(triple) || self.batch.is_new(row.g) {
            return Ok(Vec::new());
        }
        let before = &self.batch.before;
        let mut found = Vec::new();
        for quad in before.reifier_quads_for_target(triple, GraphMatch::Named(row.g)) {
            // Reifiers without a first revision are not from the store.
            if let [from] = self
                .batch
                .before
                .objects(quad.s, self.terms.valid_from, row.g)?[..]
            {
                let until = self
                    .batch
                    .before
                    .objects(quad.s, self.terms.valid_until, row.g)?;
                found.push((
                    self.batch.before.stored_row(quad)?,
                    from,
                    until.first().copied(),
                ));
            }
        }
        before.check()?;
        Ok(found)
    }

    fn triple(&self, row: Row) -> Result<TermValue, StoreError> {
        Ok(TermValue::Triple {
            s: TermBox::new(self.batch.value(row.s)?),
            p: TermBox::new(self.batch.value(row.p)?),
            o: TermBox::new(self.batch.value(row.o)?),
        })
    }

    /// Whether a triple refers to `reifier` after the transaction, or did so in
    /// a recorded revision.
    fn is_referenced(&self, reifier: Row) -> Result<bool, StoreError> {
        let id = reifier.s;
        if self.added_values.contains(&id) {
            return Ok(true);
        }
        let before = &self.batch.before;
        let direct = before.quads_for_pattern(None, None, Some(id), GraphMatch::Any);
        let recorded = before.reifier_quads_for_components([None, None, Some(id)], GraphMatch::Any);
        for quad in direct.chain(recorded) {
            if quad.g.is_some_and(|g| !before.is_inferred(g))
                && !self.batch.is_removed(&self.batch.before.stored_row(quad)?)
            {
                return Ok(true);
            }
        }
        before.check()?;
        Ok(false)
    }

    /// Records that the triple is not part of `revision` any more. If it only
    /// ever existed in this draft, [`Writer::finish_drafts`] has to decide about
    /// the returned reifier.
    fn end(
        &mut self,
        row: Row,
        revision: &StoredRevision,
    ) -> Result<Option<(Row, NodeId)>, StoreError> {
        let (reifier, from, _) = self
            .reifiers(row)?
            .into_iter()
            .find(|(_, _, until)| until.is_none())
            .ok_or(ReadError::Corrupt("history of a triple"))?;
        if from == revision.id {
            return Ok(Some((reifier, revision.id)));
        }
        self.note_end(reifier, revision.id)?;
        Ok(None)
    }

    fn note_end(&mut self, reifier: Row, revision: NodeId) -> Result<(), StoreError> {
        let subject = self.batch.value(reifier.s)?;
        let until = self.batch.value(revision)?;
        let activity = self.activity.clone();
        self.note(reifier.g, &subject, vocab::VALID_UNTIL, &until)?;
        self.note(reifier.g, &subject, vocab::PROV_INVALIDATED_BY, &activity)
    }

    /// Deletes the reifiers of triples that only ever existed in a draft. Those
    /// that other triples refer to stay and end in the same revision.
    fn finish_drafts(&mut self, mut drafts: Vec<(Row, NodeId)>) -> Result<(), StoreError> {
        // One of them may be the only reference to another, so deleting starts
        // again until nothing changes.
        loop {
            let mut kept = Vec::new();
            for &(reifier, revision) in &drafts {
                if self.is_referenced(reifier)? {
                    kept.push((reifier, revision));
                    continue;
                }
                let scope = GraphMatch::Named(reifier.g);
                let before = &self.batch.before;
                let details = before
                    .quads_for_pattern(Some(reifier.s), None, None, scope)
                    .map(|quad| before.stored_row(quad))
                    .collect::<Result<Vec<_>, _>>()?;
                before.check()?;
                for row in details.into_iter().chain([reifier]) {
                    self.batch.set(row, false);
                }
            }
            if kept.len() == drafts.len() {
                break;
            }
            drafts = kept;
        }
        for (reifier, revision) in drafts {
            self.note_end(reifier, revision)?;
        }
        Ok(())
    }

    /// Records that the triple is part of `revision` from now on.
    fn begin(&mut self, row: Row, revision: &StoredRevision) -> Result<(), StoreError> {
        let ended = self
            .reifiers(row)?
            .into_iter()
            .find(|(_, _, until)| *until == Some(revision.id));
        if let Some((reifier, _, _)) = ended {
            // The draft removed it, so taking that back leaves no trace.
            for p in [self.terms.valid_until, self.terms.invalidated_by] {
                for o in self.batch.before.objects(reifier.s, p, row.g)? {
                    let detail = Row {
                        s: reifier.s,
                        p,
                        o,
                        g: row.g,
                        target: None,
                    };
                    self.batch.set(detail, false);
                }
            }
            return Ok(());
        }
        let triple = self.triple(row)?;
        let from = self.batch.value(revision.id)?;
        let mut name = Vec::new();
        self.batch.value(row.g)?.canonical_bytes(&mut name);
        triple.canonical_bytes(&mut name);
        from.canonical_bytes(&mut name);
        let hash = blake3::hash(&name).to_hex();
        let subject = iri(&format!("{}{}", vocab::REIFIER_PREFIX, &hash[..32]));
        let activity = self.activity.clone();
        self.note(row.g, &subject, vocab::RDF_REIFIES, &triple)?;
        self.note(row.g, &subject, vocab::VALID_FROM, &from)?;
        self.note(row.g, &subject, vocab::PROV_GENERATED_BY, &activity)
    }

    /// Adds a triple about a reifier to the graph of its triple.
    fn note(&mut self, g: NodeId, s: &TermValue, p: &str, o: &TermValue) -> Result<(), StoreError> {
        let row = self.batch.row(g, s, &iri(p), o)?;
        debug_assert_eq!(row.target.is_some(), row.p == REIFIES);
        self.batch.set(row, true);
        Ok(())
    }
}
