//! Full recomputation of the two inferred graphs.
//!
//! OWL-RL and the SHACL rules run in turns until the SHACL result no longer
//! changes. Every round starts from the explicit data again, so a conclusion
//! that lost its support disappears.

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use purrdf::entail::{EntailError, Materialization, materialize};
use purrdf::shapes::rules::{RuleOptions, RuleSource, run_rules_with_options};
use purrdf::shapes::shapes::Shapes;
use purrdf::{
    DatasetView, GraphMatch, QuadIds, RdfDataset, RdfDatasetBuilder, TermId, TermRef, TermValue,
};

use crate::{turtle, vocab};

/// Prefix of the IRIs that stand for literals during OWL-RL, followed by the
/// term index in the source dataset.
const PLACEHOLDER: &str = "urn:skogkatt:literal:";

const SAME_AS: &str = "http://www.w3.org/2002/07/owl#sameAs";

/// Predicates whose `x p x` triples hold for every class, property or node and
/// therefore say nothing.
const TRIVIALLY_REFLEXIVE: [&str; 5] = [
    SAME_AS,
    "http://www.w3.org/2000/01/rdf-schema#subClassOf",
    "http://www.w3.org/2000/01/rdf-schema#subPropertyOf",
    "http://www.w3.org/2002/07/owl#equivalentClass",
    "http://www.w3.org/2002/07/owl#equivalentProperty",
];

/// Why no new inferred graphs exist. The caller keeps the previous ones.
#[derive(Debug, thiserror::Error)]
pub enum InferenceError {
    /// The data contradicts the ontology.
    #[error("contradiction by the rule {rule}: {}", .triples.join(" . "))]
    Contradiction {
        /// The OWL 2 RL rule that found it, such as `cax-dw`.
        rule: String,
        /// The triples that cannot all be true, in Turtle syntax. Some of them
        /// may be inferred.
        triples: Vec<String>,
    },
    /// OWL-RL failed for another reason.
    #[error("OWL-RL: {0}")]
    Owl(String),
    /// A SHACL rule failed.
    #[error("SHACL rules: {0}")]
    Shacl(String),
    /// The two reasoners did not settle.
    #[error("no fixpoint after {0} rounds")]
    NoFixpoint(usize),
    /// purrdf could not build a dataset.
    #[error("dataset: {0}")]
    Dataset(String),
}

/// Limits of one run.
#[derive(Debug, Clone, Copy)]
pub struct InferenceOptions {
    /// Rounds after which the run fails with [`InferenceError::NoFixpoint`].
    pub max_rounds: usize,
}

impl Default for InferenceOptions {
    fn default() -> Self {
        Self { max_rounds: 16 }
    }
}

/// Time spent in one round.
#[derive(Debug, Clone, Copy)]
pub struct RoundTiming {
    /// OWL-RL including the removal of explicit and trivial triples.
    pub owl: Duration,
    /// SHACL rules including the same removal.
    pub shacl: Duration,
}

/// The two inferred graphs, each as a dataset with a default graph only.
#[derive(Debug)]
pub struct Inferred {
    /// Triples derived by OWL-RL.
    pub owl: Arc<RdfDataset>,
    /// Triples derived by SHACL rules.
    pub shacl: Arc<RdfDataset>,
    /// One entry per round.
    pub rounds: Vec<RoundTiming>,
}

/// Derives both graphs from `explicit`, whose default graph holds all data
/// graphs, the revisions and the ontology.
///
/// Derived triples that mention a blank node are dropped: a blank node cannot
/// be referenced from another graph.
///
/// # Errors
///
/// See [`InferenceError`]. No partial result is returned.
pub fn infer(
    explicit: &RdfDataset,
    shapes: &Shapes,
    options: InferenceOptions,
) -> Result<Inferred, InferenceError> {
    let axioms = close(&*empty()?)?;
    let mut shacl = empty()?;
    let mut rounds = Vec::new();

    while rounds.len() < options.max_rounds {
        let start = Instant::now();
        let owl = if shacl.quad_count() == 0 {
            owl_conclusions(explicit, &axioms)?
        } else {
            owl_conclusions(&union(explicit, &shacl)?, &axioms)?
        };
        let owl_time = start.elapsed();

        let start = Instant::now();
        let input = union(explicit, &owl)?;
        let inference =
            run_rules_with_options(RuleSource::Shapes(shapes), &input, &RuleOptions::default())
                .map_err(|error| InferenceError::Shacl(error.to_string()))?;
        let derived = inference
            .inferred_dataset()
            .map_err(|error| InferenceError::Shacl(error.to_string()))?;
        drop(inference);
        let next = difference(&derived, &[&input], None)?;
        rounds.push(RoundTiming {
            owl: owl_time,
            shacl: start.elapsed(),
        });

        // OWL-RL is a function of the explicit data and the SHACL result, so an
        // unchanged SHACL result means another round would change nothing.
        if same_triples(&next, &shacl) {
            return Ok(Inferred { owl, shacl, rounds });
        }
        shacl = next;
    }
    Err(InferenceError::NoFixpoint(options.max_rounds))
}

fn close(data: &RdfDataset) -> Result<Arc<RdfDataset>, InferenceError> {
    materialize(data, Materialization::OwlRl)
        .map(|(closure, _report)| closure)
        .map_err(|error| match error {
            EntailError::Inconsistent(run) => InferenceError::Contradiction {
                rule: run.witness().rule().as_str().to_owned(),
                triples: run
                    .witness()
                    .premises()
                    .iter()
                    .map(|t| show_triple(t.subject(), t.predicate(), t.object()))
                    .collect(),
            },
            _ => InferenceError::Owl(error.to_string()),
        })
}

/// The OWL-RL conclusions from `data` that are neither in `data` nor in `known`.
fn owl_conclusions(
    data: &RdfDataset,
    known: &RdfDataset,
) -> Result<Arc<RdfDataset>, InferenceError> {
    let closure = close(&*hide_literals(data)?).map_err(|error| match error {
        InferenceError::Contradiction { rule, mut triples } => {
            for triple in &mut triples {
                *triple = show_literals(triple, data);
            }
            InferenceError::Contradiction { rule, triples }
        }
        other => other,
    })?;
    check_equated_literals(&closure, data)?;
    difference(&closure, &[data, known], Some(data))
}

/// Copies the ordinary triples of `data` for OWL-RL, with literals replaced by
/// placeholder IRIs.
///
/// purrdf lists every pair of different literals, which is quadratic in their
/// number. OWL-RL needs those pairs only to find contradictions, and
/// [`check_equated_literals`] takes over that part. Literals that belong to the
/// ontology, such as cardinalities and `owl:hasValue`, stay as they are.
///
/// The reifiers of the store are left out. OWL-RL cannot look inside a triple
/// term, so they would cost time without adding conclusions about data. Nodes
/// that data itself uses as reifiers count like any other node.
///
/// Known gaps: a literal outside the `rdfs:range` of its property is not
/// reported, nor is one that its datatype does not allow, such as
/// `"abc"^^xsd:integer`. Literals with equal values but different spelling
/// (`1`, `01`) are not treated as the same.
fn hide_literals(data: &RdfDataset) -> Result<Arc<RdfDataset>, InferenceError> {
    let is_literal = |id| matches!(data.resolve(id), TermRef::Literal { .. });
    let schema = schema_literals(data);
    let mut builder = RdfDatasetBuilder::new();
    let mut ids: Vec<Option<TermId>> = vec![None; data.term_count()];
    let annotations = data.annotation_quads().filter(|quad| {
        !matches!(data.resolve(quad.s),
            TermRef::Iri(iri) if iri.starts_with(vocab::REIFIER_PREFIX))
    });
    for quad in data
        .quads()
        .chain(annotations)
        .filter(|quad| quad.g.is_none())
    {
        let mut intern = |id: TermId| -> Result<TermId, InferenceError> {
            if let Some(known) = ids[id.index()] {
                return Ok(known);
            }
            let new = if is_literal(id) && !schema.contains(&id) {
                builder.intern_iri(&format!("{PLACEHOLDER}{}", id.index()))
            } else {
                builder.intern_owned_term(&data.to_owned_term(id))
            }
            .map_err(dataset_error)?;
            ids[id.index()] = Some(new);
            Ok(new)
        };
        let (s, p, o) = (intern(quad.s)?, intern(quad.p)?, intern(quad.o)?);
        builder.push_quad(s, p, o, None).map_err(dataset_error)?;
    }
    builder.freeze().map_err(dataset_error)
}

fn show_triple(s: &TermValue, p: &TermValue, o: &TermValue) -> String {
    format!(
        "{} {} {}",
        turtle::term(s),
        turtle::term(p),
        turtle::term(o)
    )
}

/// Replaces the placeholders in a triple in Turtle syntax by their literals.
fn show_literals(triple: &str, source: &RdfDataset) -> String {
    let mut shown = String::new();
    let mut rest = triple;
    while let Some((before, after)) = rest.split_once(&format!("<{PLACEHOLDER}")) {
        shown.push_str(before);
        let Some((index, after)) = after.split_once('>') else {
            break;
        };
        match index.parse().ok().and_then(|i| TermId::from_index(i).ok()) {
            Some(id) if id.index() < source.term_count() => {
                shown.push_str(&turtle::term(&source.term_value(id)));
            }
            _ => shown.push_str(index),
        }
        rest = after;
    }
    shown + rest
}

/// The literals that are part of a class or datatype description. OWL-RL has to
/// see them. Other vocabulary such as `rdf:value` or `owl:versionInfo` can have
/// as many values as there is data.
fn schema_literals(data: &RdfDataset) -> HashSet<TermId> {
    const OWL: &str = "http://www.w3.org/2002/07/owl#";
    const VALUES: [&str; 8] = [
        "hasValue",
        "targetValue",
        "cardinality",
        "minCardinality",
        "maxCardinality",
        "qualifiedCardinality",
        "minQualifiedCardinality",
        "maxQualifiedCardinality",
    ];
    let mut found = HashSet::new();
    for quad in data.quads() {
        let TermRef::Iri(predicate) = data.resolve(quad.p) else {
            continue;
        };
        if predicate.starts_with("http://www.w3.org/2001/XMLSchema#")
            || predicate
                .strip_prefix(OWL)
                .is_some_and(|name| VALUES.contains(&name))
        {
            found.insert(quad.o);
        }
    }
    let rdf = |name| {
        data.term_id_by_iri(&format!(
            "http://www.w3.org/1999/02/22-rdf-syntax-ns#{name}"
        ))
    };
    let one_of = data.term_id_by_iri(&format!("{OWL}oneOf"));
    if let (Some(one_of), Some(first), Some(rest)) = (one_of, rdf("first"), rdf("rest")) {
        let values = |s, p| {
            data.quads_for_pattern(s, Some(p), None, GraphMatch::Default)
                .map(|quad| quad.o)
        };
        let mut seen = HashSet::new();
        let mut lists: Vec<TermId> = values(None, one_of).collect();
        while let Some(list) = lists.pop() {
            if seen.insert(list) {
                found.extend(values(Some(list), first));
                lists.extend(values(Some(list), rest));
            }
        }
    }
    found.retain(|id| matches!(data.resolve(*id), TermRef::Literal { .. }));
    found
}

/// The literal of `source` that a placeholder IRI stands for.
fn placeholder(term: TermRef<'_>) -> Option<TermId> {
    let TermRef::Iri(iri) = term else { return None };
    let index = iri.strip_prefix(PLACEHOLDER)?.parse().ok()?;
    TermId::from_index(index).ok()
}

/// Fails if OWL-RL made two literals with different values equal, for example
/// because a functional property has two values.
///
/// purrdf itself decides whether the values differ: each pair becomes the two
/// values of a functional property.
fn check_equated_literals(closure: &RdfDataset, source: &RdfDataset) -> Result<(), InferenceError> {
    /// Keeps the quadratic check inside purrdf small.
    const PAIRS_PER_CHECK: usize = 20;

    let Some(same_as) = closure.term_id_by_iri(SAME_AS) else {
        return Ok(());
    };
    // Literals of the ontology have no placeholder.
    let literal = |id| match closure.resolve(id) {
        TermRef::Literal { .. } => source.term_id_by_value(&closure.term_value(id)),
        term => placeholder(term),
    };
    let pairs: BTreeSet<(TermId, TermId)> = closure
        .quads_for_pattern(None, Some(same_as), None, GraphMatch::Default)
        .filter(|quad| quad.s != quad.o)
        .filter_map(|quad| {
            let (left, right) = (literal(quad.s)?, literal(quad.o)?);
            Some((left.min(right), left.max(right)))
        })
        .collect();
    let pairs: Vec<_> = pairs.into_iter().collect();
    check_pairs(source, &pairs, PAIRS_PER_CHECK)
}

fn check_pairs(
    source: &RdfDataset,
    pairs: &[(TermId, TermId)],
    pairs_per_check: usize,
) -> Result<(), InferenceError> {
    for chunk in pairs.chunks(pairs_per_check) {
        let mut builder = RdfDatasetBuilder::new();
        let mut iri = |iri: &str| builder.intern_iri(iri).map_err(dataset_error);
        let value = iri("urn:skogkatt:value")?;
        let rdf_type = iri("http://www.w3.org/1999/02/22-rdf-syntax-ns#type")?;
        let functional = iri("http://www.w3.org/2002/07/owl#FunctionalProperty")?;
        builder
            .push_quad(value, rdf_type, functional, None)
            .map_err(dataset_error)?;
        for (n, (left, right)) in chunk.iter().enumerate() {
            let subject = builder
                .intern_iri(&format!("urn:skogkatt:pair:{n}"))
                .map_err(dataset_error)?;
            for literal in [left, right] {
                let literal = builder
                    .intern_owned_term(&source.to_owned_term(*literal))
                    .map_err(dataset_error)?;
                builder
                    .push_quad(subject, value, literal, None)
                    .map_err(dataset_error)?;
            }
        }
        if let Err(error) = close(&*builder.freeze().map_err(dataset_error)?) {
            return Err(match (error, chunk) {
                (InferenceError::Contradiction { rule, .. }, [pair]) => {
                    InferenceError::Contradiction {
                        rule,
                        triples: equated_triples(source, *pair),
                    }
                }
                // One of the pairs is to blame.
                (InferenceError::Contradiction { .. }, _) => {
                    for pair in chunk {
                        check_pairs(source, &[*pair], 1)?;
                    }
                    InferenceError::Owl("a contradiction could not be located".to_owned())
                }
                (error, _) => error,
            });
        }
    }
    Ok(())
}

/// Explains why two literals were made equal: the triples that have them as
/// values of the same property, or the literals themselves.
fn equated_triples(source: &RdfDataset, (left, right): (TermId, TermId)) -> Vec<String> {
    let show = |s, p, o| {
        show_triple(
            &source.term_value(s),
            &source.term_value(p),
            &source.term_value(o),
        )
    };
    let mut other = source.quads_for_pattern(None, None, Some(right), GraphMatch::Default);
    let both = other.find(|quad| {
        source
            .quads_for_pattern(Some(quad.s), Some(quad.p), Some(left), GraphMatch::Default)
            .next()
            .is_some()
    });
    match both {
        Some(QuadIds { s, p, .. }) => vec![show(s, p, left), show(s, p, right)],
        None => {
            let same_as = TermValue::Iri(SAME_AS.to_owned());
            let (left, right) = (source.term_value(left), source.term_value(right));
            vec![show_triple(&left, &same_as, &right)]
        }
    }
}

fn dataset_error(error: impl std::fmt::Display) -> InferenceError {
    InferenceError::Dataset(error.to_string())
}

fn empty() -> Result<Arc<RdfDataset>, InferenceError> {
    RdfDatasetBuilder::new().freeze().map_err(dataset_error)
}

fn union(left: &RdfDataset, right: &RdfDataset) -> Result<RdfDataset, InferenceError> {
    RdfDataset::union(&[left, right]).map_err(dataset_error)
}

/// The ordinary triples of `data` that none of `known` contains, without
/// trivial triples and without blank nodes.
///
/// `literals` is the dataset that the placeholders in `data` refer to.
fn difference(
    data: &RdfDataset,
    known: &[&RdfDataset],
    literals: Option<&RdfDataset>,
) -> Result<Arc<RdfDataset>, InferenceError> {
    let mut lookups: Vec<Lookup<'_>> = known
        .iter()
        .map(|k| Lookup::new(data, k, literals))
        .collect();
    let reflexive: Vec<TermId> = TRIVIALLY_REFLEXIVE
        .iter()
        .filter_map(|iri| data.term_id_by_iri(iri))
        .collect();
    let literal = |id| literals.and_then(|l| placeholder(data.resolve(id)).map(|id| (l, id)));
    let mut builder = RdfDatasetBuilder::new();
    for quad in data.quads().filter(|quad| quad.g.is_none()) {
        let trivial = quad.s == quad.o && reflexive.contains(&quad.p);
        if trivial
            || is_blank(data, quad.s)
            || is_blank(data, quad.o)
            || literal(quad.s).is_some()
            || lookups
                .iter_mut()
                .any(|l| l.contains(quad.s, quad.p, quad.o))
        {
            continue;
        }
        let mut intern = |id| {
            let (from, id) = literal(id).unwrap_or((data, id));
            builder
                .intern_owned_term(&from.to_owned_term(id))
                .map_err(dataset_error)
        };
        let (s, p, o) = (intern(quad.s)?, intern(quad.p)?, intern(quad.o)?);
        builder.push_quad(s, p, o, None).map_err(dataset_error)?;
    }
    builder.freeze().map_err(dataset_error)
}

fn is_blank(data: &RdfDataset, id: TermId) -> bool {
    matches!(data.resolve(id), TermRef::Blank { .. })
}

fn same_triples(left: &RdfDataset, right: &RdfDataset) -> bool {
    if left.quad_count() != right.quad_count() {
        return false;
    }
    let mut lookup = Lookup::new(left, right, None);
    left.quads()
        .all(|quad| lookup.contains(quad.s, quad.p, quad.o))
}

/// Looks up triples of one dataset in another. Term ids are only valid within
/// their own dataset, so each term is translated once and remembered.
struct Lookup<'a> {
    from: &'a RdfDataset,
    to: &'a RdfDataset,
    literals: Option<&'a RdfDataset>,
    terms: Vec<Option<Option<TermId>>>,
}

impl<'a> Lookup<'a> {
    fn new(from: &'a RdfDataset, to: &'a RdfDataset, literals: Option<&'a RdfDataset>) -> Self {
        Self {
            from,
            to,
            literals,
            terms: vec![None; from.term_count()],
        }
    }

    fn translate(&mut self, id: TermId) -> Option<TermId> {
        let (from, to, literals) = (self.from, self.to, self.literals);
        *self.terms[id.index()].get_or_insert_with(|| {
            let value = match literals.and_then(|l| Some((l, placeholder(from.resolve(id))?))) {
                Some((literals, id)) => literals.term_value(id),
                None => from.term_value(id),
            };
            to.term_id_by_value(&value)
        })
    }

    fn contains(&mut self, s: TermId, p: TermId, o: TermId) -> bool {
        let (Some(s), Some(p), Some(o)) = (self.translate(s), self.translate(p), self.translate(o))
        else {
            return false;
        };
        self.to
            .quads_for_pattern(Some(s), Some(p), Some(o), GraphMatch::Default)
            .next()
            .is_some()
            // purrdf keeps the triples about a reifier apart.
            || self.to.annotations_of(s).any(|value| value == (p, o))
    }
}
