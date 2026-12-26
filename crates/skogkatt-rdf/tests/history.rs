use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use purrdf::{RdfDataset, TermValue, parse_dataset};
use skogkatt_rdf::store::{Diff, Statement, Store, StoreError, Summary};
use skogkatt_rdf::vocab;

const PREFIXES: &str = "
PREFIX ex: <http://example.org/>
PREFIX sk: <https://w3id.org/skogkatt-rdf#>
";
const PLANT: &str = "urn:g:plant";
const PLACES: &str = "urn:g:places";
const ARNE: &str = "http://example.org/arne";
const P1: &str = "http://example.org/p1";

fn turtle(text: &str) -> Arc<RdfDataset> {
    parse_dataset(format!("{PREFIXES}{text}").as_bytes(), "text/turtle", None).unwrap()
}

fn node(name: &str) -> TermValue {
    TermValue::Iri(format!("http://example.org/{name}"))
}

fn statements(graph: &str, text: &str) -> Vec<Statement> {
    let data = turtle(text);
    let mut statements: Vec<_> = data
        .quads()
        .map(|quad| Statement {
            graph: graph.to_owned(),
            subject: data.term_value(quad.s),
            predicate: data.term_value(quad.p),
            object: data.term_value(quad.o),
        })
        .collect();
    statements.sort();
    statements
}

fn replace(store: &Store, graph: &str, text: &str) {
    let mut tx = store.transaction(ARNE, None).unwrap();
    tx.replace_graph(graph, &turtle(text)).unwrap();
    tx.commit().unwrap();
}

fn revert(store: &Store, object: &str, number: u64) -> Result<Summary, StoreError> {
    let mut tx = store.transaction(ARNE, Some("revert"))?;
    tx.revert(object, number)?;
    tx.commit()
}

const FIRST: &str = "ex:p1 a sk:RevisionedObject ; ex:power 5 ; ex:hasPart ex:motor .
    ex:motor ex:kw 3 . ex:hasPart a sk:PartProperty .";
const SECOND: &str = "ex:p1 a sk:RevisionedObject ; ex:power 6 ; ex:hasPart ex:fan .
    ex:fan ex:blades 4 . ex:hasPart a sk:PartProperty .";

fn two_revisions() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    replace(&store, PLANT, FIRST);
    store.publish(&[P1], ARNE, None).unwrap();
    replace(&store, PLANT, SECOND);
    (dir, store)
}

#[test]
fn revisions_can_be_listed_read_and_compared() {
    let (_dir, store) = two_revisions();
    let snapshot = store.snapshot().unwrap();
    let revisions = snapshot.revisions(P1).unwrap();
    let list: Vec<_> = revisions
        .iter()
        .map(|r| (r.iri.as_str(), r.number, r.published))
        .collect();
    assert_eq!(
        list,
        [
            ("http://example.org/p1/r1", 1, true),
            ("http://example.org/p1/r2", 2, false)
        ]
    );

    let first =
        "ex:p1 a sk:RevisionedObject ; ex:power 5 ; ex:hasPart ex:motor . ex:motor ex:kw 3 .";
    assert_eq!(snapshot.state(P1, 1).unwrap(), statements(PLANT, first));
    assert!(snapshot.state(P1, 0).unwrap().is_empty());

    let old = "ex:p1 ex:power 5 ; ex:hasPart ex:motor . ex:motor ex:kw 3 .";
    let new = "ex:p1 ex:power 6 ; ex:hasPart ex:fan . ex:fan ex:blades 4 .";
    let (old, new) = (statements(PLANT, old), statements(PLANT, new));
    let diff = snapshot.diff(P1, 1, 2).unwrap();
    assert_eq!((&diff.removed, &diff.added), (&old, &new));
    let back = snapshot.diff(P1, 2, 1).unwrap();
    assert_eq!((&back.removed, &back.added), (&new, &old));
    assert_eq!(snapshot.diff(P1, 2, 2).unwrap(), Diff::default());
    assert_eq!(snapshot.diff(P1, 0, 1).unwrap().added.len(), 4);
}

#[test]
fn unknown_revisions_are_refused() {
    let (_dir, store) = two_revisions();
    let snapshot = store.snapshot().unwrap();
    let error = snapshot.state(P1, 3).unwrap_err();
    assert!(matches!(error, StoreError::NoRevision { number: 3, .. }));
    assert!(snapshot.diff(P1, 1, 9).is_err());
    assert!(snapshot.state("http://example.org/none", 1).is_err());
    assert!(
        snapshot
            .revisions("http://example.org/none")
            .unwrap()
            .is_empty()
    );
    assert!(revert(&store, P1, 3).is_err());
}

#[test]
fn reverting_a_draft_removes_it_without_a_trace() {
    let (_dir, store) = two_revisions();
    revert(&store, P1, 1).unwrap();
    let snapshot = store.snapshot().unwrap();
    assert_eq!(snapshot.diff(P1, 1, 2).unwrap(), Diff::default());
    let ended = "SELECT * { ?r <https://w3id.org/skogkatt-rdf#validUntil> ?x }";
    let result = snapshot.query(ended).unwrap();
    assert!(result.solutions().unwrap().1.is_empty());
}

#[test]
fn reverting_a_published_revision_adds_a_new_one() {
    let (_dir, store) = two_revisions();
    store.publish(&[P1], ARNE, None).unwrap();
    let second = store.snapshot().unwrap().state(P1, 2).unwrap();
    // Changes made before in the same transaction give way.
    let mut tx = store.transaction(ARNE, None).unwrap();
    tx.add(PLACES, &node("p1"), &node("site"), &node("hall"))
        .unwrap();
    tx.revert(P1, 1).unwrap();
    assert_eq!(
        tx.commit().unwrap(),
        Summary {
            added: 3,
            removed: 3
        }
    );
    let snapshot = store.snapshot().unwrap();
    assert_eq!(snapshot.revisions(P1).unwrap().len(), 3);
    assert_eq!(snapshot.diff(P1, 1, 3).unwrap(), Diff::default());
    assert_eq!(snapshot.state(P1, 2).unwrap(), second);
}

#[test]
fn reverting_replaces_what_a_removed_part_became() {
    let (_dir, store) = two_revisions();
    // The motor lives on outside the object and changes there.
    replace(&store, PLACES, "ex:motor ex:kw 9 .");
    revert(&store, P1, 1).unwrap();
    let snapshot = store.snapshot().unwrap();
    assert_eq!(snapshot.diff(P1, 1, 2).unwrap(), Diff::default());
    assert_eq!(snapshot.graph(PLACES).unwrap().rdf_row_count(), 0);
}

#[test]
fn reverting_leaves_parts_alone_that_are_objects_now() {
    let (_dir, store) = two_revisions();
    replace(&store, PLACES, "ex:motor a sk:RevisionedObject ; ex:kw 9 .");
    let motor = store
        .snapshot()
        .unwrap()
        .state("http://example.org/motor", 1)
        .unwrap();
    revert(&store, P1, 1).unwrap();
    let snapshot = store.snapshot().unwrap();
    assert_eq!(
        snapshot.state("http://example.org/motor", 1).unwrap(),
        motor
    );
    let link = "ex:p1 a sk:RevisionedObject ; ex:power 5 ; ex:hasPart ex:motor .";
    assert_eq!(snapshot.state(P1, 2).unwrap(), statements(PLANT, link));
}

/// The triples of an object as the data graphs show them, found without its
/// history.
fn live(store: &Store, object: &str) -> BTreeSet<Statement> {
    let snapshot = store.snapshot().unwrap();
    let mut all = Vec::new();
    for graph in [PLANT, PLACES] {
        let query = format!(
            "SELECT * {{ GRAPH <{graph}> {{ ?s ?p ?o }}
               FILTER(!STRSTARTS(STR(?s), \"urn:sk:\")) }}"
        );
        let result = snapshot.query(&query).unwrap();
        for row in result.solutions().unwrap().1 {
            let [Some(s), Some(p), Some(o)] = &row[..] else {
                panic!("three bindings");
            };
            all.push(Statement {
                graph: graph.to_owned(),
                subject: s.clone(),
                predicate: p.clone(),
                object: o.clone(),
            });
        }
    }
    let object = node(object);
    let class = TermValue::Iri(vocab::REVISIONED_OBJECT.to_owned());
    let mut found = BTreeSet::new();
    if !all.iter().any(|t| t.subject == object && t.object == class) {
        return found;
    }
    let mut queue = vec![object];
    while let Some(subject) = queue.pop() {
        for triple in all.iter().filter(|t| t.subject == subject) {
            if found.insert(triple.clone()) && triple.predicate == node("hasPart") {
                queue.push(triple.object.clone());
            }
        }
    }
    found
}

/// Random changes, publications and reverts, compared with the data at the
/// time of each publication.
#[test]
fn history_agrees_with_what_was_published() {
    let mut reverted = 0;
    let mut refused = 0;
    let mut states = 0;
    for seed in 1..=8_u64 {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let objects = ["p1", "p2"];
        replace(&store, "urn:g:ontology", "ex:hasPart a sk:PartProperty .");
        replace(
            &store,
            PLANT,
            "ex:p1 a sk:RevisionedObject . ex:p2 a sk:RevisionedObject .",
        );
        let mut random = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut pick = |n: usize| {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            usize::try_from(random % n as u64).unwrap()
        };
        let mut published: BTreeMap<(&str, u64), BTreeSet<Statement>> = BTreeMap::new();
        for step in 0..150 {
            let object = objects[pick(2)];
            let iri = format!("http://example.org/{object}");
            let latest = store.snapshot().unwrap().revisions(&iri).unwrap();
            match pick(10) {
                0 | 1 => {
                    if latest.last().is_some_and(|r| !r.published) {
                        store.publish(&[&iri], ARNE, None).unwrap();
                        let number = latest.last().unwrap().number;
                        published.insert((object, number), live(&store, object));
                    }
                }
                2 => {
                    let known: Vec<_> = published.keys().filter(|k| k.0 == object).collect();
                    if !known.is_empty() {
                        let number = known[pick(known.len())].1;
                        match revert(&store, &iri, number) {
                            Ok(_) => {
                                reverted += 1;
                                let expected = &published[&(object, number)];
                                assert_eq!(&live(&store, object), expected, "{seed}/{step}");
                            }
                            Err(StoreError::SharedPart { .. }) => refused += 1,
                            Err(error) => panic!("{seed}/{step}: {error}"),
                        }
                    }
                }
                _ => {
                    let mut tx = store.transaction(ARNE, None).unwrap();
                    for _ in 0..=pick(3) {
                        let subject = ["p1", "p2", "m1", "m2", "m3"][pick(5)];
                        let (p, o) = match pick(8) {
                            0..=2 => (node("hasPart"), node(["m1", "m2", "m3"][pick(3)])),
                            3 if subject == "p2" => (
                                TermValue::Iri(
                                    "http://www.w3.org/1999/02/22-rdf-syntax-ns#type".into(),
                                ),
                                TermValue::Iri(vocab::REVISIONED_OBJECT.into()),
                            ),
                            _ => (node("power"), node(["v1", "v2"][pick(2)])),
                        };
                        let graph = [PLANT, PLACES][pick(2)];
                        if pick(2) == 0 {
                            tx.add(graph, &node(subject), &p, &o).unwrap();
                        } else {
                            tx.remove(graph, &node(subject), &p, &o).unwrap();
                        }
                    }
                    match tx.commit() {
                        Ok(_) => {}
                        Err(StoreError::SharedPart { .. }) => refused += 1,
                        Err(error) => panic!("{seed}/{step}: {error}"),
                    }
                }
            }
            let snapshot = store.snapshot().unwrap();
            for object in objects {
                let iri = format!("http://example.org/{object}");
                let latest = snapshot.revisions(&iri).unwrap().last().unwrap().number;
                let state = snapshot.state(&iri, latest).unwrap();
                let state: BTreeSet<_> = state.into_iter().collect();
                assert_eq!(state, live(&store, object), "{seed}/{step} {object}");
            }
        }
        let snapshot = store.snapshot().unwrap();
        for ((object, number), expected) in &published {
            let iri = format!("http://example.org/{object}");
            let state = snapshot.state(&iri, *number).unwrap();
            let state: BTreeSet<_> = state.into_iter().collect();
            assert_eq!(&state, expected, "{seed} {object} r{number}");
            states += 1;
        }
    }
    assert!(
        reverted > 20 && refused > 20 && states > 50,
        "{reverted} {refused} {states}"
    );
}
