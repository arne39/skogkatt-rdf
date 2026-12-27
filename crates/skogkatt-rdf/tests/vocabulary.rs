use std::collections::BTreeSet;

use purrdf::TermRef;
use skogkatt_rdf::{turtle, vocab};

/// The published description has exactly the terms that the code uses.
#[test]
fn every_term_is_described() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/vocabulary.ttl");
    let data = turtle::parse(&std::fs::read_to_string(path).unwrap()).unwrap();
    let described: BTreeSet<&str> = data
        .quads()
        .filter_map(|quad| match data.resolve(quad.s) {
            TermRef::Iri(iri) if iri.starts_with(vocab::NAMESPACE) => Some(iri),
            _ => None,
        })
        .collect();
    let used = BTreeSet::from([
        "https://w3id.org/skogkatt-rdf#RevisionStatus",
        vocab::REVISIONED_OBJECT,
        vocab::PART_PROPERTY,
        vocab::REVISION,
        vocab::REVISION_NUMBER,
        vocab::STATUS,
        vocab::OPEN,
        vocab::PUBLISHED,
        vocab::VALID_FROM,
        vocab::VALID_UNTIL,
    ]);
    assert_eq!(described, used);
}
