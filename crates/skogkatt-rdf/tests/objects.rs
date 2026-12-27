use std::sync::Arc;
use std::time::Duration;

use purrdf::{RdfDataset, TermValue};
use skogkatt_rdf::store::{QueryLimits, Store, StoreError, Summary};
use skogkatt_rdf::turtle;

const PREFIXES: &str = "
PREFIX ex: <http://example.org/>
PREFIX sk: <https://w3id.org/skogkatt-rdf#>
";
const PLANT: &str = "urn:g:plant";
const PLACES: &str = "urn:g:places";
const ARNE: &str = "http://example.org/arne";
const EVA: &str = "http://example.org/eva";
const P1: &str = "http://example.org/p1";

fn parse(text: &str) -> Arc<RdfDataset> {
    turtle::parse(&format!("{PREFIXES}{text}")).unwrap()
}

fn iri(name: &str) -> TermValue {
    TermValue::Iri(format!("http://example.org/{name}"))
}

fn store(plant: &str, places: &str) -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let mut tx = store.transaction(ARNE, None).unwrap();
    tx.load(PLANT, &parse(plant)).unwrap();
    tx.load(PLACES, &parse(places)).unwrap();
    tx.commit().unwrap();
    (dir, store)
}

fn put(store: &Store, graph: &str, text: &str) -> Result<Summary, StoreError> {
    let mut tx = store.transaction(ARNE, None)?;
    tx.replace_object(graph, P1, &parse(text))?;
    tx.commit()
}

fn asserted(store: &Store, graph: &str) -> Vec<String> {
    let query = format!(
        "SELECT ?s ?p ?o {{ GRAPH <{graph}> {{ ?s ?p ?o }}
           FILTER(!STRSTARTS(STR(?s), \"urn:sk:reifier:\")) }}"
    );
    let result = store.snapshot().unwrap().query(&query).unwrap();
    let mut rows: Vec<_> = result
        .solutions()
        .unwrap()
        .1
        .iter()
        .map(|row| {
            let terms: Vec<_> = row
                .iter()
                .map(|term| turtle::term(term.as_ref().unwrap()))
                .map(|term| term.replace("http://example.org/", ""))
                .map(|term| match term.rsplit_once(['#', '/']) {
                    Some((_, name)) => name.trim_end_matches('>').to_owned(),
                    None => term.trim_matches(['<', '>']).to_owned(),
                })
                .collect();
            terms.join(" ")
        })
        .collect();
    rows.sort_unstable();
    rows
}

const PUMP: &str = "ex:p1 a sk:RevisionedObject ; ex:power 5 ; ex:hasPart ex:motor, ex:own .
    ex:motor ex:kw 3 . ex:own a sk:RevisionedObject ; ex:kw 9 .
    ex:hasPart a sk:PartProperty . ex:other ex:power 1 .";

#[test]
fn an_object_is_replaced_in_one_graph_with_its_parts() {
    let (_dir, store) = store(PUMP, "ex:p1 ex:site ex:hall . ex:motor ex:room 1 .");
    let new = "ex:p1 a sk:RevisionedObject ; ex:power 6 ; ex:hasPart ex:fan, ex:own .
        ex:fan ex:blades 4 .";
    let summary = put(&store, PLANT, new).unwrap();
    assert_eq!((summary.added, summary.removed), (3, 3));
    assert_eq!(
        asserted(&store, PLANT),
        [
            "fan blades 4",
            "hasPart type PartProperty",
            "other power 1",
            "own kw 9",
            "own type RevisionedObject",
            "p1 hasPart fan",
            "p1 hasPart own",
            "p1 power 6",
            "p1 type RevisionedObject",
        ]
        .map(String::from)
    );
    assert_eq!(asserted(&store, PLACES), ["motor room 1", "p1 site hall"]);
    assert_eq!(put(&store, PLANT, new).unwrap(), Summary::default());

    // Parts can be linked in another graph.
    let summary = put(&store, PLACES, "ex:fan ex:room 2 .").unwrap();
    assert_eq!((summary.added, summary.removed), (1, 1));
}

#[test]
fn only_the_object_and_its_parts_can_be_described() {
    let (_dir, store) = store(PUMP, "");
    for other in [
        "ex:other ex:power 2 .",
        "ex:own ex:kw 1 .",
        "ex:motor ex:kw 1 .",
        "ex:p1 ex:power 5 {| ex:by ex:me |} .",
    ] {
        let error = put(&store, PLANT, other).unwrap_err();
        assert!(matches!(error, StoreError::Invalid(_)), "{other}: {error}");
    }
    let mut tx = store.transaction(ARNE, None).unwrap();
    assert!(matches!(
        tx.replace_object("urn:sk:revisions", P1, &parse("")),
        Err(StoreError::Managed(_))
    ));
}

#[test]
fn blank_parts_stay_the_same_if_nothing_changes() {
    let (_dir, store) = store("ex:hasPart a sk:PartProperty .", "");
    let text = "ex:p1 a sk:RevisionedObject ; ex:hasPart [ ex:kw 3 ; ex:hasPart [ ex:kw 1 ] ] .";
    assert_eq!(put(&store, PLANT, text).unwrap().added, 5);
    assert_eq!(put(&store, PLANT, text).unwrap(), Summary::default());
    let less = "ex:p1 a sk:RevisionedObject .";
    assert_eq!(put(&store, PLANT, less).unwrap().removed, 4);
}

#[test]
fn changes_of_the_same_transaction_count() {
    let (_dir, store) = store(PUMP, "");
    let mut tx = store.transaction(ARNE, None).unwrap();
    tx.load(
        PLANT,
        &parse("ex:motor ex:hasPart ex:shaft . ex:shaft ex:mm 8 ."),
    )
    .unwrap();
    tx.unload(PLANT, &parse("ex:p1 ex:power 5 . ex:none ex:x 1 ."))
        .unwrap();
    tx.replace_object(PLANT, P1, &parse("ex:p1 a sk:RevisionedObject ."))
        .unwrap();
    assert_eq!(tx.commit().unwrap().added, 0);
    let rest = asserted(&store, PLANT);
    assert!(rest.iter().all(|row| !row.starts_with("shaft")), "{rest:?}");
}

#[test]
fn parts_can_be_declared_outside_the_data() {
    let plant = "ex:p1 a sk:RevisionedObject ; ex:drives ex:motor . ex:motor ex:kw 3 .";
    let (_dir, store) = store(plant, "");
    let state = |number| {
        let snapshot = store.snapshot().unwrap();
        snapshot.state(P1, number).unwrap().len()
    };
    let drives = "http://example.org/drives";
    assert_eq!(state(1), 2);
    assert_eq!(store.declare_parts(&[drives], EVA, None).unwrap().added, 1);
    assert_eq!(state(1), 3);
    let version = || store.snapshot().unwrap().version().unwrap();
    let before = version();
    store.declare_parts(&[drives], EVA, None).unwrap();
    assert_eq!(version(), before);
    store.declare_parts(&[], EVA, None).unwrap();
    assert_eq!(state(1), 2);

    let mut tx = store.transaction(ARNE, None).unwrap();
    tx.load(
        PLANT,
        &parse("ex:p2 a sk:RevisionedObject ; ex:drives ex:motor ."),
    )
    .unwrap();
    tx.commit().unwrap();
    let error = store.declare_parts(&[drives], EVA, None).unwrap_err();
    assert!(matches!(error, StoreError::SharedPart { .. }));
}

#[test]
fn a_triple_knows_who_added_and_removed_it() {
    let (_dir, store) = store("ex:p1 a sk:RevisionedObject ; ex:runs ex:a .", "");
    let change = |author, reason, add| {
        let mut tx = store.transaction(author, reason).unwrap();
        let (s, p, o) = (iri("p1"), iri("runs"), iri("a"));
        if add {
            tx.add(PLANT, &s, &p, &o).unwrap();
        } else {
            tx.remove(PLANT, &s, &p, &o).unwrap();
        }
        tx.commit().unwrap();
        store.publish(&[P1], ARNE, None).unwrap();
    };
    store.publish(&[P1], ARNE, None).unwrap();
    change(EVA, Some("stopped"), false);
    change(EVA, None, true);
    let snapshot = store.snapshot().unwrap();
    let origins = snapshot
        .origins(PLANT, &iri("p1"), &iri("runs"), &iri("a"))
        .unwrap();
    let [first, second] = &origins[..] else {
        panic!("{origins:?}");
    };
    let revision = |number| format!("{P1}/r{number}");
    assert_eq!(first.valid_from, revision(1));
    assert_eq!(first.valid_until, Some(revision(2)));
    assert_eq!(first.added.author, ARNE);
    let removed = first.removed.as_ref().unwrap();
    assert_eq!(removed.author, EVA);
    assert_eq!(removed.reason.as_deref(), Some("stopped"));
    assert!(removed.time < second.added.time);
    assert_eq!(second.valid_from, revision(3));
    assert_eq!((&second.valid_until, &second.removed), (&None, &None));
    assert_eq!(
        snapshot
            .reifier(PLANT, &iri("p1"), &iri("runs"), &iri("a"))
            .unwrap(),
        Some(second.reifier.clone())
    );
    let none = snapshot.origins(PLACES, &iri("p1"), &iri("runs"), &iri("a"));
    assert!(none.unwrap().is_empty());
}

#[test]
fn the_last_published_state_is_available() {
    let (_dir, store) = store("ex:p1 a sk:RevisionedObject ; ex:power 5 .", "");
    let published = || store.snapshot().unwrap().published_state(P1).unwrap();
    assert_eq!(published(), None);
    store.publish(&[P1], ARNE, None).unwrap();
    put(&store, PLANT, "ex:p1 a sk:RevisionedObject ; ex:power 6 .").unwrap();
    let (number, state) = published().unwrap();
    assert_eq!(number, 1);
    assert_eq!(state, store.snapshot().unwrap().state(P1, 1).unwrap());
}

fn within(time: Duration) -> QueryLimits {
    QueryLimits {
        time: Some(time),
        ..QueryLimits::default()
    }
}

#[test]
fn long_queries_are_stopped() {
    let mut text = String::new();
    for n in 0..300 {
        text.push_str(&format!("ex:n{n} ex:value {n} .\n"));
    }
    let (_dir, store) = store(&text, "");
    let snapshot = store.snapshot().unwrap();
    let slow = "PREFIX ex: <http://example.org/> SELECT (COUNT(*) AS ?n)
        { ?a ex:value ?x . ?b ex:value ?y . ?c ex:value ?z . ?d ex:value ?w
          FILTER(?x + ?y + ?z + ?w = -1) }";
    let start = std::time::Instant::now();
    let error = snapshot
        .query_within(slow, &within(Duration::from_millis(200)))
        .unwrap_err();
    assert!(matches!(error, StoreError::Timeout), "{error}");
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "{:?}",
        start.elapsed()
    );
    let cancelled = QueryLimits {
        cancelled: Some(Arc::new(|| true)),
        ..QueryLimits::default()
    };
    let error = snapshot.query_within(slow, &cancelled).unwrap_err();
    assert!(matches!(error, StoreError::Cancelled), "{error}");
    let quick = snapshot.query_within("ASK { ?s ?p 7 }", &within(Duration::from_secs(60)));
    assert!(matches!(quick, Ok(purrdf::SparqlResult::Boolean(true))));
}
