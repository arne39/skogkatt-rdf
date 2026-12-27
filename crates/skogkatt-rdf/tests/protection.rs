//! The history cannot be changed from outside, and everything stored can be
//! read again.

use std::sync::Arc;

use purrdf::{RdfDataset, RdfTextDirection, TermBox, TermValue};
use skogkatt_rdf::store::{Store, StoreError, Summary, Transaction};
use skogkatt_rdf::turtle;

const PREFIXES: &str = "
PREFIX ex: <http://example.org/>
PREFIX sk: <https://w3id.org/skogkatt-rdf#>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
";
const PLANT: &str = "urn:g:plant";
const PLACES: &str = "urn:g:places";
const ARNE: &str = "http://example.org/arne";
const P1: &str = "http://example.org/p1";
const P2: &str = "http://example.org/p2";
const PUMP: &str = "ex:p1 a sk:RevisionedObject ; ex:power 5 .";

fn parse(text: &str) -> Arc<RdfDataset> {
    turtle::parse(&format!("{PREFIXES}{text}")).unwrap()
}

fn iri(name: &str) -> TermValue {
    TermValue::Iri(format!("http://example.org/{name}"))
}

fn literal(datatype: &str, language: Option<&str>) -> TermValue {
    TermValue::Literal {
        lexical_form: "x".to_owned(),
        datatype: datatype.to_owned(),
        language: language.map(str::to_owned),
        direction: None,
    }
}

fn triple(s: TermValue, p: TermValue, o: TermValue) -> TermValue {
    TermValue::Triple {
        s: TermBox::new(s),
        p: TermBox::new(p),
        o: TermBox::new(o),
    }
}

fn change(
    store: &Store,
    work: impl FnOnce(&mut Transaction<'_>) -> Result<(), StoreError>,
) -> Result<Summary, StoreError> {
    let mut tx = store.transaction(ARNE, None)?;
    work(&mut tx)?;
    tx.commit()
}

fn load(store: &Store, graph: &str, text: &str) -> Result<Summary, StoreError> {
    change(store, |tx| tx.load(graph, &parse(text)))
}

fn unload(store: &Store, text: &str) -> Result<Summary, StoreError> {
    change(store, |tx| tx.unload(PLANT, &parse(text)))
}

fn put(store: &Store, object: &str, text: &str) -> Result<Summary, StoreError> {
    change(store, |tx| tx.replace_object(PLANT, object, &parse(text)))
}

/// A store with `text` in the graph of the plant and `objects` published.
fn store(text: &str, objects: &[&str]) -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    load(&store, PLANT, text).unwrap();
    store.publish(objects, ARNE, None).unwrap();
    (dir, store)
}

fn state(store: &Store, object: &str, number: u64) -> Vec<String> {
    let state = store.snapshot().unwrap().state(object, number).unwrap();
    let show = |term| turtle::term(term).replace("http://example.org/", "");
    state
        .iter()
        .map(|s| [&s.subject, &s.predicate, &s.object].map(show).join(" "))
        .filter(|line| !line.contains("RevisionedObject"))
        .collect()
}

/// The reifier of `ex:p1 ex:power 5`.
fn reifier(store: &Store) -> String {
    let five = parse("ex:a ex:b 5 .");
    let five = five.term_value(five.quads().next().unwrap().o);
    let snapshot = store.snapshot().unwrap();
    let found = snapshot.reifier(PLANT, &iri("p1"), &iri("power"), &five);
    found.unwrap().unwrap()
}

#[test]
fn documents_cannot_forge_history() {
    let (_dir, store) = store(PUMP, &[P1]);
    let before = state(&store, P1, 1);
    let r1 = "<http://example.org/p1/r1>";
    for forged in [
        format!("ex:p1 ex:power 9 {{| sk:validFrom {r1} |}} ."),
        format!("[] sk:validFrom {r1} ; rdf:reifies <<( ex:p1 ex:power 5 )>> ."),
        format!("[] sk:validUntil {r1} ."),
        format!("{r1} sk:status sk:Open ."),
        format!("{r1} sk:revisionNumber 7 ."),
        "<urn:sk:transaction:x> rdfs:comment 'mine' .".to_owned(),
    ] {
        let result = load(&store, PLACES, &forged);
        assert!(matches!(result, Err(StoreError::Managed(_))), "{forged}");
        let result = load(&store, PLANT, &forged);
        assert!(matches!(result, Err(StoreError::Managed(_))), "{forged}");
    }
    let r = reifier(&store);
    for text in ["", "ex:x ex:y ex:z ."] {
        assert!(matches!(put(&store, &r, text), Err(StoreError::Managed(_))));
    }
    // Reifiers without history are ordinary data.
    load(
        &store,
        PLANT,
        "ex:p1 ex:power 5 ~ ex:mine {| ex:by ex:eva |} .",
    )
    .unwrap();
    unload(&store, "ex:p1 ex:power 5 .").unwrap();
    assert_eq!(state(&store, P1, 1), before);
    assert_eq!(state(&store, P1, 2), [""; 0]);
}

#[test]
fn reifiers_and_literals_are_not_parts() {
    let text = format!(
        "ex:hasPart a sk:PartProperty . {PUMP}
        ex:p1 ex:hasPart 'M8' . ex:p2 a sk:RevisionedObject ; ex:hasPart 'M8' ."
    );
    let (_dir, store) = store(&text, &[P1, P2]);
    let r = reifier(&store);
    let link = format!("ex:p2 ex:hasPart <{r}> .");
    load(&store, PLANT, &link).unwrap();
    assert_eq!(state(&store, P2, 2).len(), 2);
    unload(&store, "ex:p1 ex:power 5 .").unwrap();
    put(&store, P2, "ex:p2 a sk:RevisionedObject .").unwrap();
    load(&store, PLANT, &link).unwrap();
    change(&store, |tx| tx.revert(P2, 1)).unwrap();
    load(&store, PLANT, &link).unwrap();
    unload(&store, &link).unwrap();
    assert_eq!(state(&store, P1, 1).len(), 2);
    assert_eq!(state(&store, P1, 2).len(), 1);
}

#[test]
fn a_revert_leaves_other_objects_alone() {
    let motor = "http://example.org/motor";
    let (_dir, store) = store(
        "ex:hasPart a sk:PartProperty . ex:p1 a sk:RevisionedObject ; ex:hasPart ex:motor .
        ex:motor ex:hasPart ex:shaft . ex:shaft ex:mm 8 .",
        &[P1],
    );
    change(&store, |tx| {
        tx.load(PLANT, &parse("ex:motor a sk:RevisionedObject ."))?;
        tx.unload(PLANT, &parse("ex:shaft ex:mm 8 ."))?;
        tx.load(PLANT, &parse("ex:shaft ex:mm 9 ."))
    })
    .unwrap();
    store.publish(&[P1, motor], ARNE, None).unwrap();
    change(&store, |tx| tx.revert(P1, 1)).unwrap();
    let snapshot = store.snapshot().unwrap();
    assert_eq!(snapshot.revisions(motor).unwrap().len(), 1);
    assert_eq!(state(&store, motor, 1).len(), 2);

    // The motor drops the shaft, which then belongs to nobody.
    change(&store, |tx| {
        tx.unload(PLANT, &parse("ex:motor ex:hasPart ex:shaft ."))
    })
    .unwrap();
    let reverted = change(&store, |tx| tx.revert(P1, 1)).unwrap();
    assert_eq!(reverted, Summary::default());

    // Parts from the same transaction disappear completely.
    change(&store, |tx| {
        let gear = "ex:p1 ex:hasPart ex:gear . ex:gear ex:kw 1 .";
        tx.load(PLANT, &parse(gear))?;
        tx.revert(P1, 1)
    })
    .unwrap();
    let graph = store.snapshot().unwrap().graph(PLANT).unwrap();
    assert!(!turtle::write(&graph).contains("gear"));
}

#[test]
fn replacing_an_object_is_exact_for_new_parts() {
    let (_dir, store) = store(
        "ex:hasPart a sk:PartProperty . ex:p1 a sk:RevisionedObject .
        ex:fan ex:blades 3 ; ex:hasPart ex:hub . ex:hub ex:mm 5 .",
        &[P1],
    );
    let document = "ex:p1 a sk:RevisionedObject ; ex:hasPart ex:fan . ex:fan ex:blades 4 .";
    put(&store, P1, document).unwrap();
    let expected = ["<fan> <blades> 4", "<p1> <hasPart> <fan>"];
    assert_eq!(state(&store, P1, 2), expected);
    assert_eq!(put(&store, P1, document).unwrap(), Summary::default());
    // The hub never became a part, so it stays.
    let graph = store.snapshot().unwrap().graph(PLANT).unwrap();
    assert!(turtle::write(&graph).contains("example.org/mm> 5"));
}

#[test]
fn a_declaration_opens_no_empty_revision() {
    let text = "ex:p1 a sk:RevisionedObject ; ex:hasPart ex:leaf, 'text' .";
    let (_dir, store) = store(text, &[P1]);
    let part = "http://example.org/hasPart";
    store.declare_parts(&[part], ARNE, None).unwrap();
    assert_eq!(store.snapshot().unwrap().revisions(P1).unwrap().len(), 1);
}

#[test]
fn terms_without_a_turtle_form_are_refused() {
    const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
    const STRING: &str = "http://www.w3.org/2001/XMLSchema#string";
    let lang_string = format!("{RDF}langString");
    let string = || literal(STRING, None);
    let mut directed = literal(&format!("{RDF}dirLangString"), None);
    if let TermValue::Literal { direction, .. } = &mut directed {
        *direction = Some(RdfTextDirection::Rtl);
    }
    let mut deep = iri("o");
    for _ in 0..32 {
        deep = triple(iri("s"), iri("p"), deep);
    }
    let bad = [
        literal(&lang_string, None),
        literal(&lang_string, Some("")),
        literal(&lang_string, Some("de_DE")),
        literal(&lang_string, Some("de de")),
        literal(STRING, Some("de")),
        literal("no-iri", None),
        directed,
        triple(string(), iri("p"), iri("o")),
        triple(iri("s"), string(), iri("o")),
        triple(triple(iri("s"), iri("p"), iri("o")), iri("p"), iri("o")),
        triple(iri("s"), iri("p"), literal(&lang_string, None)),
        TermValue::Iri("http://example.org/a b".to_owned()),
        deep.clone(),
    ];
    let (_dir, store) = store(PUMP, &[]);
    // The reifier of this value contains the refused term.
    let TermValue::Triple { o, .. } = &deep else {
        unreachable!()
    };
    change(&store, |tx| tx.add(PLANT, &iri("p1"), &iri("p"), o)).unwrap();
    for term in bad {
        for p in [iri("p"), TermValue::Iri(format!("{RDF}reifies"))] {
            let result = change(&store, |tx| tx.add(PLANT, &iri("s"), &p, &term));
            assert!(matches!(result, Err(StoreError::Invalid(_))), "{term:?}");
        }
    }

    // What is accepted can be written and read. The history adds a level.
    let mut deep = literal(&lang_string, Some("de-419-DE"));
    for _ in 0..31 {
        deep = triple(iri("s"), iri("p"), deep);
    }
    change(&store, |tx| tx.add(PLANT, &iri("p1"), &iri("p"), &deep)).unwrap();
    let graph = store.snapshot().unwrap().graph(PLANT).unwrap();
    let again = turtle::parse(&turtle::write(&graph)).unwrap();
    assert_eq!(again.rdf_row_count(), graph.rdf_row_count());
}

#[test]
fn deeply_nested_documents_are_refused() {
    let nested = |levels: usize, open: &str, close: &str| {
        format!(
            "<a:s> <a:p> {}<a:o>{} .",
            open.repeat(levels),
            close.repeat(levels)
        )
    };
    for (open, close) in [("<<( <a:s> <a:p> ", " )>>"), ("<< <a:s> <a:p> ", " >>")] {
        assert!(turtle::parse(&nested(20, open, close)).is_ok());
        assert!(turtle::parse(&nested(65, open, close)).is_err());
        assert!(turtle::parse(&nested(100_000, open, close)).is_err());
    }
    // These only look nested.
    let marks = "<<(".repeat(100);
    let text = format!(
        "# {marks}\n<a:s> <a:p> \"\\\"{marks}\", '{marks}', \"\"\"\"{marks}\\\"\"\"\", '''\n'{marks}''' ."
    );
    assert_eq!(turtle::parse(&text).unwrap().quad_count(), 4);
}

/// Every graph used to be read by going through the history of all of them.
#[test]
fn many_graphs_and_long_lists_stay_fast() {
    let start = std::time::Instant::now();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    change(&store, |tx| {
        for n in 0..3000 {
            let text = format!("ex:o{n} a sk:RevisionedObject ; ex:n {n} .");
            tx.load(&format!("urn:g:{n}"), &parse(&text))?;
        }
        let mut list = "rdf:rest a sk:PartProperty . ex:l0 a sk:RevisionedObject .".to_owned();
        for n in 0..3000 {
            list += &format!("ex:l{n} rdf:rest ex:l{} .", n + 1);
        }
        tx.load(PLACES, &parse(&list))?;
        tx.load(PLANT, &parse(&list))
    })
    .unwrap();
    let snapshot = store.snapshot().unwrap();
    for n in 0..3000 {
        assert_eq!(
            snapshot
                .graph(&format!("urn:g:{n}"))
                .unwrap()
                .rdf_row_count(),
            8
        );
    }
    assert_eq!(state(&store, "http://example.org/l0", 1).len(), 6000);
    let elapsed = start.elapsed();
    assert!(elapsed.as_secs() < 20, "{elapsed:?}");
}
