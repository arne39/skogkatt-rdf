//! Fixed IRIs for blank nodes.

use std::collections::{BTreeMap, HashMap};

use purrdf::{RdfDataset, RdfDatasetBuilder, TermId, TermRef, TermValue};
use purrdf_core::{CANON_CORPUS_POLICY, CanonicalizationControl, rdfc12};

use super::{StoreError, invalid};
use crate::vocab::{NODE_PREFIX, RDF_REIFIES};

/// Assigns an IRI to every blank node of `data`.
///
/// The IRI depends on the graph and on all triples of the blank nodes that are
/// connected with each other, but not on labels, order or the rest of the
/// document. Reading the same description into the same graph again therefore
/// yields the same IRIs. Equal descriptions within one document are numbered,
/// so they stay separate.
pub(super) fn iris(data: &RdfDataset, graph: &str) -> Result<HashMap<TermId, String>, StoreError> {
    let mut groups = Groups::default();
    let mut rows = Vec::new();
    for quad in data
        .quads()
        .chain(data.reifier_quads())
        .chain(data.annotation_quads())
    {
        let mut blanks = Vec::new();
        collect(data, quad.s, &mut blanks);
        collect(data, quad.o, &mut blanks);
        if let Some(&first) = blanks.first() {
            for &blank in &blanks {
                groups.join(first, blank);
            }
            rows.push((first, quad));
        }
    }
    let mut members: BTreeMap<TermId, Vec<_>> = BTreeMap::new();
    for (blank, quad) in rows {
        members.entry(groups.find(blank)).or_default().push(quad);
    }

    let mut result = HashMap::new();
    let mut copies: HashMap<String, usize> = HashMap::new();
    for quads in members.into_values() {
        let mut builder = RdfDatasetBuilder::new();
        let mut copied = HashMap::new();
        for quad in quads {
            let mut copy = |id| copy_term(data, id, &mut builder, &mut copied);
            let (s, p, o) = (copy(quad.s)?, copy(quad.p)?, copy(quad.o)?);
            let reifies = matches!(data.resolve(quad.p), TermRef::Iri(RDF_REIFIES));
            if reifies && matches!(data.resolve(quad.o), TermRef::Triple { .. }) {
                builder.push_reifier(s, o).map_err(invalid)?;
            } else {
                builder.push_quad(s, p, o, None).map_err(invalid)?;
            }
        }
        let group = builder.freeze().map_err(invalid)?;
        let mut control = CanonicalizationControl::new(CANON_CORPUS_POLICY, None);
        let canonical = rdfc12::try_canonicalize(&group, &mut control).map_err(invalid)?;
        let labels: HashMap<TermId, &str> = canonical.labels().collect();
        let mut hasher = blake3::Hasher::new();
        hasher.update(graph.as_bytes());
        hasher.update(b"\n");
        hasher.update(canonical.nquads().as_bytes());
        let hash = hasher.finalize().to_hex()[..32].to_owned();
        let copy = copies.entry(hash.clone()).or_default();
        *copy += 1;
        let suffix = if *copy == 1 {
            String::new()
        } else {
            format!("-{copy}")
        };
        for (original, id) in copied {
            if !matches!(data.resolve(original), TermRef::Blank { .. }) {
                continue;
            }
            let label = labels
                .get(&id)
                .ok_or_else(|| invalid("a blank node has no canonical label"))?;
            result.insert(original, format!("{NODE_PREFIX}{hash}{suffix}:{label}"));
        }
    }
    Ok(result)
}

/// The value of `id` with its blank nodes replaced.
pub(super) fn value(data: &RdfDataset, id: TermId, iris: &HashMap<TermId, String>) -> TermValue {
    match data.resolve(id) {
        TermRef::Blank { .. } => TermValue::Iri(iris[&id].clone()),
        TermRef::Triple { s, p, o } => TermValue::Triple {
            s: purrdf::TermBox::new(value(data, s, iris)),
            p: purrdf::TermBox::new(value(data, p, iris)),
            o: purrdf::TermBox::new(value(data, o, iris)),
        },
        _ => data.term_value(id),
    }
}

fn collect(data: &RdfDataset, id: TermId, blanks: &mut Vec<TermId>) {
    match data.resolve(id) {
        TermRef::Blank { .. } => blanks.push(id),
        TermRef::Triple { s, o, .. } => {
            collect(data, s, blanks);
            collect(data, o, blanks);
        }
        _ => {}
    }
}

fn copy_term(
    data: &RdfDataset,
    id: TermId,
    to: &mut RdfDatasetBuilder,
    copied: &mut HashMap<TermId, TermId>,
) -> Result<TermId, StoreError> {
    if let Some(copy) = copied.get(&id) {
        return Ok(*copy);
    }
    let copy = if let TermRef::Triple { s, p, o } = data.resolve(id) {
        let s = copy_term(data, s, to, copied)?;
        let p = copy_term(data, p, to, copied)?;
        let o = copy_term(data, o, to, copied)?;
        to.intern_triple(s, p, o).map_err(invalid)?
    } else {
        to.intern_owned_term(&data.to_owned_term(id))
            .map_err(invalid)?
    };
    copied.insert(id, copy);
    Ok(copy)
}

/// Blank nodes that share a triple, directly or through others.
#[derive(Default)]
struct Groups(HashMap<TermId, TermId>);

impl Groups {
    fn find(&mut self, node: TermId) -> TermId {
        let mut root = node;
        while let Some(&parent) = self.0.get(&root)
            && parent != root
        {
            root = parent;
        }
        let mut next = node;
        while let Some(parent) = self.0.insert(next, root)
            && parent != root
        {
            next = parent;
        }
        root
    }

    fn join(&mut self, a: TermId, b: TermId) {
        let (a, b) = (self.find(a), self.find(b));
        self.0.insert(b, a);
    }
}
