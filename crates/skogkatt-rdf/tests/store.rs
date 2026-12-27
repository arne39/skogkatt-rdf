use std::sync::Arc;

use purrdf::shapes::shapes::from_dataset;
use purrdf::sparql::{NativeSparqlEngine, QueryOptions};
use purrdf::{BlankScope, RdfDataset, RdfDatasetBuilder, SparqlResult, TermValue, parse_dataset};
use skogkatt_rdf::inference::{InferenceOptions, infer};
use skogkatt_rdf::store::{QueryResult, REVISIONS_GRAPH, Store, StoreError, Summary};
use tempfile::TempDir;

const PREFIXES: &str = "
PREFIX ex: <http://example.org/>
PREFIX sk: <https://example.org/skogkatt#>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
";

const PLANT: &str = "urn:g:plant";
const PLACES: &str = "urn:g:places";
const REVISIONS: &str = "urn:g:revisions";
const AUTHOR: &str = "http://example.org/arne";
const OWL: &str = "urn:inferred:owl";

/// One pump whose power changed from 5.5 to 7.5 in the open revision 2.
const GRAPHS: [(&str, &str); 4] = [
    (
        PLANT,
        r#"
ex:p1 a ex:Pump ; ex:name "Pumpe"@de, "Pump"@EN, "Pump" ; rdfs:label "مضخة"@ar--rtl ;
  ex:power 7.5 ~ ex:a2 {| sk:validFrom ex:r2 |} .
ex:a1 rdf:reifies <<( ex:p1 ex:power 5.5 )>> ; sk:validFrom ex:r1 ; sk:validUntil ex:r2 .
ex:p2 a ex:Pump ; ex:power 3.0 ~ ex:a3 {| sk:validFrom ex:q1 |} ; ex:next ex:p1 .
ex:p3 a ex:Valve ; ex:next ex:p2 ; ex:about <<( ex:p1 ex:power <<( ex:a ex:b "nested" )>> )>> .
"#,
    ),
    (
        PLACES,
        r#"
ex:p1 a ex:Pump ; ex:site ex:hall ~ ex:a4 {| sk:validFrom ex:r2 |} .
ex:hall ex:name "Halle" .
"#,
    ),
    (
        REVISIONS,
        r#"
ex:r1 a sk:Revision ; sk:number 1 ; sk:status sk:Published .
ex:r2 a sk:Revision ; sk:number 2 ; sk:status sk:Open .
ex:q1 a sk:Revision ; sk:number 1 ; sk:status sk:Published .
"#,
    ),
    (
        OWL,
        "ex:p1 a ex:Device . ex:p2 a ex:Device . ex:p1 a ex:Pump .",
    ),
];

const QUERIES: &[&str] = &[
    "SELECT * { ?s ?p ?o }",
    "SELECT * { GRAPH ?g { ?s ?p ?o } }",
    "SELECT * { GRAPH <urn:g:plant> { ?s ?p ?o } }",
    "SELECT * { GRAPH <urn:inferred:owl> { ?s a ?c } }",
    "SELECT * { GRAPH <urn:g:places> { ?s ?p ex:hall } }",
    "SELECT * { GRAPH <urn:g:unknown> { ?s ?p ?o } }",
    "SELECT ?g { GRAPH ?g {} }",
    "SELECT ?g { GRAPH ?g { ex:p1 a ex:Pump } }",
    "SELECT * { ex:p1 ?p ?o }",
    "SELECT * { ?s a ex:Pump }",
    "SELECT * { ?s a ex:Device }",
    "SELECT * { ?s ?p ex:p1 }",
    "SELECT * { ex:p1 a ?c }",
    "SELECT * { ex:p3 ?p ex:p2 }",
    "SELECT (COUNT(*) AS ?n) { ?s ?p ?o }",
    "SELECT ?s (SUM(?w) AS ?sum) { ?s ex:power ?w } GROUP BY ?s",
    "SELECT * { ?s ex:name \"Pump\"@en }",
    "SELECT * { ?s ex:name \"Pump\" }",
    "SELECT * { ?s rdfs:label ?l BIND(LANGDIR(?l) AS ?d) }",
    "SELECT * { ?s ex:power ?w FILTER(?w > 5) OPTIONAL { ?s ex:site ?h } }",
    "SELECT * { ?s ex:next+ ?t }",
    "SELECT * { ex:p3 ex:next* ?t }",
    "SELECT * { ?s ex:about <<( ?a ?b ?c )>> }",
    "SELECT * { ?r rdf:reifies ?t }",
    "SELECT * { ex:a1 ?p ?o }",
    "SELECT * { ex:a1 rdf:reifies ?t }",
    "SELECT * { ?r rdf:reifies <<( ex:p1 ex:power 5.5 )>> }",
    "SELECT * { ?r rdf:reifies <<( ex:p1 ?p ?o )>> }",
    "SELECT * { ?r rdf:reifies <<( ?s ?p ex:hall )>> }",
    "SELECT * { ?r rdf:reifies <<( ?s ex:power ?o )>> }",
    "SELECT * { GRAPH ?g { ?r rdf:reifies <<( ex:p1 ?p ?o )>> } }",
    "SELECT * { GRAPH <urn:g:places> { ?r rdf:reifies <<( ex:p1 ?p ?o )>> } }",
    "SELECT * { ex:p1 ex:power ?o {| sk:validFrom ?v |} }",
    "SELECT ?p ?o { ?r rdf:reifies <<( ex:p1 ?p ?o )>> ; sk:validFrom/sk:number ?from .
       OPTIONAL { ?r sk:validUntil/sk:number ?until }
       FILTER(?from <= 1 && (!BOUND(?until) || ?until > 1)) }",
    "SELECT ?p ?o { ?r rdf:reifies <<( ex:p1 ?p ?o )>> ; sk:validFrom/sk:number ?from .
       OPTIONAL { ?r sk:validUntil/sk:number ?until }
       FILTER(?from <= 2 && (!BOUND(?until) || ?until > 2)) }",
    "SELECT * { ?s a ex:Pump MINUS { ?s ex:site ?h } }",
    "SELECT * { ?s a ex:Pump FILTER NOT EXISTS { ?r rdf:reifies <<( ?s ex:site ?h )>> } }",
    "ASK { ex:p1 a ex:Pump }",
    "ASK { ex:p1 a ex:Device }",
];

fn turtle(text: &str) -> Arc<RdfDataset> {
    parse_dataset(format!("{PREFIXES}{text}").as_bytes(), "text/turtle", None).unwrap()
}

fn filled() -> (TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let mut tx = store.transaction(AUTHOR, None).unwrap();
    for (graph, text) in &GRAPHS[..3] {
        tx.load(graph, &turtle(text)).unwrap();
    }
    tx.commit().unwrap();
    store
        .replace_inferred(&turtle(GRAPHS[3].1), &turtle(""))
        .unwrap();
    (dir, store)
}

/// The same data in purrdf's own dataset, with the shared view copied into the
/// default graph. The record of the transaction comes from the store.
fn reference(store: &Store) -> Arc<RdfDataset> {
    let mut text = PREFIXES.to_owned();
    for (graph, triples) in GRAPHS {
        text += &format!("GRAPH <{graph}> {{ {triples} }}\n");
        if graph != OWL {
            text += triples;
        }
    }
    let mut builder = RdfDatasetBuilder::new();
    let parsed = parse_dataset(text.as_bytes(), "application/trig", None).unwrap();
    builder.push_dataset(&parsed).unwrap();
    let record = store.snapshot().unwrap().graph(REVISIONS_GRAPH).unwrap();
    assert_eq!(record.quad_count(), 3);
    let graph = builder.intern_iri(REVISIONS_GRAPH).unwrap();
    let shacl = builder.intern_iri("urn:inferred:shacl").unwrap();
    builder.declare_named_graph(shacl).unwrap();
    for quad in record.quads() {
        let mut copy = |id| {
            builder
                .intern_owned_term(&record.to_owned_term(id))
                .unwrap()
        };
        let (s, p, o) = (copy(quad.s), copy(quad.p), copy(quad.o));
        builder.push_quad(s, p, o, None).unwrap();
        builder.push_quad(s, p, o, Some(graph)).unwrap();
    }
    builder.freeze().unwrap()
}

type Solutions<'a> = Option<(&'a [String], &'a [Vec<Option<TermValue>>])>;

fn lines(solutions: Solutions<'_>, answer: Option<bool>) -> Vec<String> {
    let Some((variables, rows)) = solutions else {
        return vec![
            answer
                .expect("no test query constructs a graph")
                .to_string(),
        ];
    };
    let mut lines: Vec<_> = rows.iter().map(|row| format!("{row:?}")).collect();
    lines.sort();
    lines.insert(0, format!("{variables:?}"));
    lines
}

fn sorted(result: &QueryResult) -> Vec<String> {
    let answer = match result {
        QueryResult::Boolean(answer) => Some(*answer),
        _ => None,
    };
    lines(result.solutions(), answer)
}

fn select(store: &Store, query: &str) -> Vec<String> {
    let result = store
        .snapshot()
        .unwrap()
        .query(&format!("{PREFIXES}{query}"));
    sorted(&result.unwrap_or_else(|error| panic!("{query}: {error}")))
}

fn iri(name: &str) -> TermValue {
    TermValue::Iri(format!("http://example.org/{name}"))
}

#[test]
fn queries_agree_with_the_dataset_in_memory() {
    let (_dir, store) = filled();
    let reference = reference(&store);
    let engine = NativeSparqlEngine::new();
    let mut empty = 0;
    for query in QUERIES {
        let prepared = engine
            .prepare_query(&format!("{PREFIXES}{query}"), None)
            .unwrap();
        let expected = engine
            .query_prepared_view(&*reference, &prepared, &[], &QueryOptions::EMPTY)
            .unwrap();
        let answer = match expected {
            SparqlResult::Boolean(answer) => Some(answer),
            _ => None,
        };
        let expected = lines(expected.solutions(), answer);
        empty += usize::from(expected.len() == 1 && !query.starts_with("ASK"));
        assert_eq!(select(&store, query), expected, "{query}");
    }
    // Only the unknown graph and the inferred class may have no solutions.
    assert_eq!(empty, 2);
}

#[test]
fn data_survives_reopening() {
    let (dir, store) = filled();
    let before = select(&store, "SELECT * { GRAPH ?g { ?s ?p ?o } }");
    drop(store);
    let store = Store::open(dir.path()).unwrap();
    assert_eq!(select(&store, "SELECT * { GRAPH ?g { ?s ?p ?o } }"), before);

    // New terms must not reuse the ids of old ones.
    let mut tx = store.transaction(AUTHOR, None).unwrap();
    tx.add(PLANT, &iri("new"), &iri("name"), &iri("other"))
        .unwrap();
    tx.commit().unwrap();
    let after = select(&store, "SELECT * { GRAPH ?g { ?s ?p ?o } }");
    // The triple and three about the transaction.
    assert_eq!(after.len(), before.len() + 4);
    assert!(before.iter().all(|line| after.contains(line)));
}

#[test]
fn a_store_can_be_open_only_once() {
    let (dir, _store) = filled();
    let second = Store::open(dir.path()).err().unwrap();
    assert!(matches!(second, StoreError::Locked(_)), "{second}");
}

#[test]
fn a_graph_can_be_copied_out_unchanged() {
    let (_dir, store) = filled();
    let snapshot = store.snapshot().unwrap();
    for (graph, text) in &GRAPHS[..3] {
        let copy = snapshot.graph(graph).unwrap();
        let mut tx = store.transaction(AUTHOR, None).unwrap();
        tx.replace_graph(graph, &copy).unwrap();
        assert_eq!(tx.commit().unwrap(), Summary::default(), "{graph}");
        assert_eq!(
            copy.rdf_row_count(),
            turtle(text).rdf_row_count(),
            "{graph}"
        );
    }
}

#[test]
fn a_transaction_is_all_or_nothing() {
    let (_dir, store) = filled();
    let count = "SELECT (COUNT(*) AS ?n) { ?s ?p ?o }";
    let before = select(&store, count);

    let mut tx = store.transaction(AUTHOR, None).unwrap();
    tx.add(PLANT, &iri("x"), &iri("y"), &iri("z")).unwrap();
    drop(tx);
    assert_eq!(select(&store, count), before);

    let old = store.snapshot().unwrap();
    let mut tx = store.transaction(AUTHOR, None).unwrap();
    tx.add(PLANT, &iri("x"), &iri("y"), &iri("z")).unwrap();
    tx.add(PLANT, &iri("p2"), &iri("next"), &iri("p1")).unwrap();
    tx.remove(PLANT, &iri("p3"), &iri("next"), &iri("p2"))
        .unwrap();
    tx.remove(PLANT, &iri("p3"), &iri("next"), &iri("unknown"))
        .unwrap();
    assert_eq!(
        tx.commit().unwrap(),
        Summary {
            added: 1,
            removed: 1
        }
    );
    assert_eq!(select(&store, "ASK { ex:x ex:y ex:z }"), ["true"]);
    assert_eq!(select(&store, "ASK { ex:p3 ex:next ex:p2 }"), ["false"]);
    // A snapshot keeps showing the state it was taken from.
    let ask = format!("{PREFIXES} ASK {{ ex:x ex:y ex:z }}");
    assert_eq!(sorted(&old.query(&ask).unwrap()), ["false"]);
}

#[test]
fn the_last_change_to_a_triple_wins() {
    let (_dir, store) = filled();
    let (s, p, o) = (iri("x"), iri("y"), iri("z"));
    let mut tx = store.transaction(AUTHOR, None).unwrap();
    tx.add(PLANT, &s, &p, &o).unwrap();
    tx.remove(PLANT, &s, &p, &o).unwrap();
    assert_eq!(tx.commit().unwrap(), Summary::default());
    let mut tx = store.transaction(AUTHOR, None).unwrap();
    tx.remove(PLANT, &s, &p, &o).unwrap();
    tx.add(PLANT, &s, &p, &o).unwrap();
    assert_eq!(
        tx.commit().unwrap(),
        Summary {
            added: 1,
            removed: 0
        }
    );
}

#[test]
fn a_reifier_can_be_removed() {
    let (_dir, store) = filled();
    let power = TermValue::Literal {
        lexical_form: "5.5".into(),
        datatype: "http://www.w3.org/2001/XMLSchema#decimal".into(),
        language: None,
        direction: None,
    };
    let triple = TermValue::Triple {
        s: purrdf::TermBox::new(iri("p1")),
        p: purrdf::TermBox::new(iri("power")),
        o: purrdf::TermBox::new(power),
    };
    let reifies = TermValue::Iri("http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies".into());
    let mut tx = store.transaction(AUTHOR, None).unwrap();
    tx.remove(PLANT, &iri("a1"), &reifies, &triple).unwrap();
    assert_eq!(
        tx.commit().unwrap(),
        Summary {
            added: 0,
            removed: 1
        }
    );
    for query in [
        "ASK { ex:a1 rdf:reifies ?t }",
        "ASK { ?r rdf:reifies <<( ex:p1 ex:power 5.5 )>> }",
        "ASK { ?r rdf:reifies <<( ?s ?p 5.5 )>> }",
    ] {
        assert_eq!(select(&store, query), ["false"], "{query}");
    }
}

#[test]
fn unsuitable_input_is_refused() {
    let (dir, store) = filled();
    let mut tx = store.transaction(AUTHOR, None).unwrap();
    let blank = TermValue::Blank {
        label: "b".into(),
        scope: BlankScope::DEFAULT,
    };
    let error = tx.add(PLANT, &iri("x"), &iri("y"), &blank).unwrap_err();
    assert!(matches!(error, StoreError::BlankNode(_)), "{error}");
    let relative = TermValue::Iri("x".into());
    assert!(tx.add(PLANT, &relative, &iri("y"), &iri("z")).is_err());
    assert!(tx.add("graph", &iri("x"), &iri("y"), &iri("z")).is_err());
    for graph in [OWL, REVISIONS_GRAPH, "urn:sk:other"] {
        let error = tx.add(graph, &iri("x"), &iri("y"), &iri("z")).unwrap_err();
        assert!(matches!(error, StoreError::Managed(_)), "{error}");
    }
    drop(tx);
    assert!(store.transaction("arne", None).is_err());

    let snapshot = store.snapshot().unwrap();
    for text in ["INSERT DATA { <urn:a> <urn:b> <urn:c> }", "SELECT"] {
        let error = snapshot.query(text).unwrap_err();
        assert!(matches!(error, StoreError::Query(_)), "{error}");
    }
    assert!(Store::open(dir.path()).is_err(), "a store has one owner");
}

#[test]
fn long_terms_are_found() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let long = "ä".repeat(100_000);
    let mut tx = store.transaction(AUTHOR, None).unwrap();
    tx.load(
        PLANT,
        &turtle(&format!("ex:a ex:b \"{long}\", \"{long}!\" .")),
    )
    .unwrap();
    tx.commit().unwrap();
    let rows = select(&store, &format!("SELECT * {{ ?s ?p \"{long}\" }}"));
    assert_eq!(rows.len(), 2);
}

#[test]
fn inference_reads_from_and_writes_to_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let mut tx = store.transaction(AUTHOR, None).unwrap();
    tx.load(
        "urn:g:ontology",
        &turtle("ex:Pump rdfs:subClassOf ex:Device ."),
    )
    .unwrap();
    tx.load(PLANT, &turtle("ex:p1 a ex:Pump . ex:p2 a ex:Pump ."))
        .unwrap();
    tx.commit().unwrap();
    let shapes = from_dataset(&turtle("")).unwrap();
    let update = || {
        let explicit = store.snapshot().unwrap().explicit().unwrap();
        let result = infer(&explicit, &shapes, InferenceOptions::default()).unwrap();
        store.replace_inferred(&result.owl, &result.shacl).unwrap()
    };
    let query = "SELECT ?s { GRAPH <urn:inferred:owl> { ?s a ex:Device } }";

    update();
    assert_eq!(select(&store, query).len(), 3);
    assert_eq!(update(), Summary::default(), "nothing changed");

    let rdf_type = TermValue::Iri("http://www.w3.org/1999/02/22-rdf-syntax-ns#type".into());
    let mut tx = store.transaction(AUTHOR, None).unwrap();
    tx.remove(PLANT, &iri("p2"), &rdf_type, &iri("Pump"))
        .unwrap();
    tx.commit().unwrap();
    update();
    assert_eq!(select(&store, query).len(), 2);
}
