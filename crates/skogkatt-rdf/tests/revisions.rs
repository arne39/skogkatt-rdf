use std::sync::Arc;

use purrdf::shapes::shapes::from_dataset;
use purrdf::{RdfDataset, TermValue, parse_dataset};
use skogkatt_rdf::inference::{InferenceOptions, infer};
use skogkatt_rdf::store::{Store, StoreError, Summary};
use tempfile::TempDir;

const PREFIXES: &str = "
PREFIX ex: <http://example.org/>
PREFIX sk: <https://w3id.org/skogkatt-rdf#>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX pav: <http://purl.org/pav/>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX owl: <http://www.w3.org/2002/07/owl#>
PREFIX sh: <http://www.w3.org/ns/shacl#>
";

const PLANT: &str = "urn:g:plant";
const PLACES: &str = "urn:g:places";
const ARNE: &str = "http://example.org/arne";
const EVA: &str = "http://example.org/eva";

fn turtle(text: &str) -> Arc<RdfDataset> {
    parse_dataset(format!("{PREFIXES}{text}").as_bytes(), "text/turtle", None).unwrap()
}

/// The solutions as text, with short IRIs and one line per solution.
fn select(store: &Store, query: &str) -> Vec<String> {
    let result = store
        .snapshot()
        .unwrap()
        .query(&format!("{PREFIXES}{query}"))
        .unwrap_or_else(|error| panic!("{query}: {error}"));
    if let purrdf::SparqlResult::Boolean(answer) = result {
        return vec![answer.to_string()];
    }
    let (_, rows) = result.solutions().unwrap();
    let mut lines: Vec<_> = rows
        .iter()
        .map(|row| row.iter().map(show).collect::<Vec<_>>().join(" "))
        .collect();
    lines.sort();
    lines
}

fn show(term: &Option<TermValue>) -> String {
    match term {
        None => "-".to_owned(),
        Some(TermValue::Iri(iri)) => iri.rsplit(['/', '#', ':']).next().unwrap().to_owned(),
        Some(TermValue::Literal { lexical_form, .. }) => lexical_form.clone(),
        Some(other) => format!("{other:?}"),
    }
}

/// Property, value, first and last revision of everything recorded about a node.
fn history(store: &Store, node: &str) -> Vec<String> {
    select(
        store,
        &format!(
            "SELECT ?p ?o ?from ?until {{
               ?r rdf:reifies <<( ex:{node} ?p ?o )>> ; sk:validFrom ?from .
               OPTIONAL {{ ?r sk:validUntil ?until }} }}"
        ),
    )
}

/// The state of ex:p1 at a revision, with the query from the plan.
fn state(store: &Store, revision: u32) -> Vec<String> {
    select(
        store,
        &format!(
            "SELECT ?p ?o {{
               ?r rdf:reifies <<( ex:p1 ?p ?o )>> ; sk:validFrom/sk:revisionNumber ?from .
               OPTIONAL {{ ?r sk:validUntil/sk:revisionNumber ?until }}
               FILTER(?from <= {revision} && (!BOUND(?until) || ?until > {revision})) }}"
        ),
    )
}

struct Fixture {
    store: Store,
    _dir: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        Self { store, _dir: dir }
    }

    fn change(&self, graph: &str, remove: &str, add: &str) -> Result<Summary, StoreError> {
        let mut tx = self.store.transaction(ARNE, Some("test"))?;
        let removed = turtle(remove);
        for quad in removed.quads() {
            let term = |id| removed.term_value(id);
            tx.remove(graph, &term(quad.s), &term(quad.p), &term(quad.o))?;
        }
        tx.load(graph, &turtle(add))?;
        tx.commit()
    }

    fn publish(&self, object: &str) {
        let object = format!("http://example.org/{object}");
        self.store.publish(&[&object], EVA, None).unwrap();
    }
}

const PUMP: &str = "ex:p1 a sk:RevisionedObject, ex:Pump ; ex:power 5 .";

#[test]
fn changes_collect_in_a_draft_until_it_is_published() {
    let f = Fixture::new();
    let summary = f.change(PLANT, "", PUMP).unwrap();
    assert_eq!(
        summary,
        Summary {
            added: 3,
            removed: 0
        }
    );
    f.change(PLANT, "", "ex:p1 ex:name \"Pump 1\" .").unwrap();
    assert_eq!(
        history(&f.store, "p1"),
        [
            "name Pump 1 r1 -",
            "power 5 r1 -",
            "type Pump r1 -",
            "type RevisionedObject r1 -"
        ]
    );
    f.publish("p1");
    f.change(PLANT, "ex:p1 ex:power 5 .", "ex:p1 ex:power 7 .")
        .unwrap();
    assert_eq!(
        history(&f.store, "p1"),
        [
            "name Pump 1 r1 -",
            "power 5 r1 r2",
            "power 7 r2 -",
            "type Pump r1 -",
            "type RevisionedObject r1 -"
        ]
    );
    // The data holds the draft only.
    assert_eq!(select(&f.store, "SELECT ?w { ex:p1 ex:power ?w }"), ["7"]);
    let common = ["type Pump", "type RevisionedObject"];
    assert_eq!(
        state(&f.store, 1),
        [&["name Pump 1", "power 5"][..], &common].concat()
    );
    assert_eq!(
        state(&f.store, 2),
        [&["name Pump 1", "power 7"][..], &common].concat()
    );
}

#[test]
fn a_revision_is_described() {
    let f = Fixture::new();
    f.change(PLANT, "", PUMP).unwrap();
    f.publish("p1");
    f.change(PLANT, "", "ex:p1 ex:power 6 .").unwrap();
    let query = "SELECT ?r ?n ?s ?v ?a ?old { GRAPH <urn:sk:revisions> {
        ex:p1 pav:hasVersion ?r . ?r a sk:Revision, prov:Entity ; prov:specializationOf ex:p1 ;
          sk:revisionNumber ?n ; sk:status ?s .
        OPTIONAL { ?r pav:version ?v ; prov:wasAttributedTo ?a ; prov:generatedAtTime ?t }
        OPTIONAL { ?r prov:wasRevisionOf ?old ; pav:previousVersion ?old } } }";
    assert_eq!(
        select(&f.store, query),
        ["r1 1 Published 1 eva -", "r2 2 Open - - r1"]
    );
    // Two changes with a reason, one publication without.
    let query = "SELECT ?who ?why { ?t a prov:Activity ; prov:wasAssociatedWith ?who ;
        prov:endedAtTime ?time OPTIONAL { ?t rdfs:comment ?why } }";
    assert_eq!(select(&f.store, query), ["arne test", "arne test", "eva -"]);
    // Every triple leads to its transaction.
    let query = "SELECT ?w ?who { ?r rdf:reifies <<( ex:p1 ex:power ?w )>> ;
        prov:wasGeneratedBy/prov:wasAssociatedWith ?who }";
    assert_eq!(select(&f.store, query), ["5 arne", "6 arne"]);
}

#[test]
fn a_draft_leaves_no_trace_of_what_it_takes_back() {
    let f = Fixture::new();
    f.change(PLANT, "", PUMP).unwrap();
    f.publish("p1");
    let before = f
        .store
        .snapshot()
        .unwrap()
        .graph(PLANT)
        .unwrap()
        .rdf_row_count();
    let published = history(&f.store, "p1");

    f.change(PLANT, "ex:p1 ex:power 5 .", "ex:p1 ex:power 6 .")
        .unwrap();
    f.change(PLANT, "ex:p1 ex:power 6 .", "ex:p1 ex:power 7 .")
        .unwrap();
    assert_eq!(
        history(&f.store, "p1")[..2],
        ["power 5 r1 r2", "power 7 r2 -"]
    );
    f.change(PLANT, "ex:p1 ex:power 7 .", "ex:p1 ex:power 5 .")
        .unwrap();
    assert_eq!(history(&f.store, "p1"), published);
    let after = f
        .store
        .snapshot()
        .unwrap()
        .graph(PLANT)
        .unwrap()
        .rdf_row_count();
    assert_eq!(after, before);
}

#[test]
fn a_draft_keeps_reifiers_that_others_refer_to() {
    let f = Fixture::new();
    f.change(PLANT, "", PUMP).unwrap();
    let node = |name: &str| TermValue::Iri(format!("http://example.org/{name}"));
    let number = |text: &str| {
        let data = turtle(&format!("ex:a ex:b {text} ."));
        let quad = data.quads().next().unwrap();
        data.term_value(quad.o)
    };
    let reifier = |graph: &str, value: &str| {
        let snapshot = f.store.snapshot().unwrap();
        snapshot
            .reifier(graph, &node("p1"), &node("power"), &number(value))
            .unwrap()
    };
    let five = reifier(PLANT, "5").unwrap();
    assert_eq!(reifier(PLACES, "5"), None);
    assert_eq!(reifier(PLANT, "6"), None);
    f.change(
        PLACES,
        "",
        &format!("ex:report a sk:RevisionedObject ; ex:uses <{five}> ."),
    )
    .unwrap();

    // The draft takes the value back, but the reference still leads to it.
    f.change(PLANT, "ex:p1 ex:power 5 .", "ex:p1 ex:power 6 .")
        .unwrap();
    assert_eq!(
        history(&f.store, "p1")[..2],
        ["power 5 r1 r1", "power 6 r1 -"]
    );
    assert_eq!(reifier(PLANT, "5"), None, "no longer current");
    let query = "SELECT ?w ?until { ex:report ex:uses ?r . ?r rdf:reifies <<( ?s ?p ?w )>>
        OPTIONAL { ?r sk:validUntil ?until } }";
    assert_eq!(select(&f.store, query), ["5 r1"]);
    // No revision contains it.
    assert_eq!(state(&f.store, 1)[0], "power 6");

    // Taking the value up again continues the same reifier.
    f.change(PLANT, "ex:p1 ex:power 6 .", "ex:p1 ex:power 5 .")
        .unwrap();
    assert_eq!(reifier(PLANT, "5").as_ref(), Some(&five));
    assert_eq!(history(&f.store, "p1")[0], "power 5 r1 -");

    // A published reference counts even after it was removed.
    f.store
        .publish(&["http://example.org/report"], EVA, None)
        .unwrap();
    f.change(PLACES, &format!("ex:report ex:uses <{five}> ."), "")
        .unwrap();
    f.change(PLANT, "ex:p1 ex:power 5 .", "").unwrap();
    assert_eq!(history(&f.store, "p1")[0], "power 5 r1 r1");
}

#[test]
fn a_draft_reference_that_is_gone_does_not_count() {
    let f = Fixture::new();
    f.change(PLANT, "", PUMP).unwrap();
    let query = "SELECT ?r { ?r rdf:reifies <<( ex:p1 ex:power 5 )>> }";
    let id = select(&f.store, query).remove(0);
    let uses = format!("ex:report ex:uses <urn:sk:reifier:{id}> .");
    f.change(PLACES, "", &uses).unwrap();
    f.change(PLACES, &uses, "").unwrap();
    f.change(PLANT, "ex:p1 ex:power 5 .", "").unwrap();
    assert!(select(&f.store, query).is_empty());
}

#[test]
fn a_value_can_return_in_a_later_revision() {
    let f = Fixture::new();
    f.change(PLANT, "", PUMP).unwrap();
    f.publish("p1");
    f.change(PLANT, "ex:p1 ex:power 5 .", "").unwrap();
    f.publish("p1");
    f.change(PLANT, "", "ex:p1 ex:power 5 .").unwrap();
    assert_eq!(
        history(&f.store, "p1")[..2],
        ["power 5 r1 r2", "power 5 r3 -"]
    );
    // The second period can end as well.
    f.publish("p1");
    f.change(PLANT, "ex:p1 ex:power 5 .", "").unwrap();
    assert_eq!(
        history(&f.store, "p1")[..2],
        ["power 5 r1 r2", "power 5 r3 r4"]
    );
}

#[test]
fn graphs_share_the_revision_of_an_object() {
    let f = Fixture::new();
    f.change(PLANT, "", PUMP).unwrap();
    f.change(PLACES, "", "ex:p1 ex:site ex:hall ; ex:power 5 .")
        .unwrap();
    let query = "SELECT ?g ?p ?from { GRAPH ?g {
        ?r rdf:reifies <<( ex:p1 ?p ?o )>> ; sk:validFrom ?from } FILTER(?p != rdf:type) }";
    let expected = ["places power r1", "places site r1", "plant power r1"];
    assert_eq!(select(&f.store, query), expected);
    f.publish("p1");
    // The same triple ends in one graph only.
    f.change(PLACES, "ex:p1 ex:power 5 .", "").unwrap();
    let query = "SELECT ?g ?until { GRAPH ?g { ?r rdf:reifies <<( ex:p1 ex:power 5 )>>
        OPTIONAL { ?r sk:validUntil ?until } } }";
    assert_eq!(select(&f.store, query), ["places r2", "plant -"]);
}

#[test]
fn only_open_revisions_can_be_published_and_only_together() {
    let f = Fixture::new();
    f.change(PLANT, "", PUMP).unwrap();
    f.change(PLANT, "", "ex:p2 a sk:RevisionedObject . ex:p3 a ex:Pump .")
        .unwrap();
    let open = "SELECT ?r { ?r sk:status sk:Open }";
    let both = ["http://example.org/p1", "http://example.org/p3"];
    let error = f.store.publish(&both, EVA, None).unwrap_err();
    assert!(matches!(error, StoreError::NothingToPublish(_)), "{error}");
    assert_eq!(select(&f.store, open).len(), 2, "nothing was published");

    let both = [
        "http://example.org/p1",
        "http://example.org/p2",
        "http://example.org/p1",
    ];
    f.store.publish(&both, EVA, Some("release")).unwrap();
    assert!(select(&f.store, open).is_empty());
    let query = "SELECT DISTINCT ?why { ?r a sk:Revision ; prov:wasGeneratedBy/rdfs:comment ?why }";
    assert_eq!(select(&f.store, query), ["release"]);
    let query = "SELECT DISTINCT ?t { ?r a sk:Revision ; prov:wasGeneratedBy ?t }";
    assert_eq!(select(&f.store, query).len(), 1);
    assert!(
        f.store.publish(&both, EVA, None).is_err(),
        "published already"
    );
}

#[test]
fn objects_without_the_type_have_no_history() {
    let f = Fixture::new();
    f.change(PLANT, "", "ex:p1 a ex:Pump ; ex:power 5 .")
        .unwrap();
    f.change(PLANT, "ex:p1 ex:power 5 .", "ex:p1 ex:power 6 .")
        .unwrap();
    assert!(history(&f.store, "p1").is_empty());
    // The history starts with everything that is there at that moment.
    f.change(PLACES, "", "ex:p1 a sk:RevisionedObject .")
        .unwrap();
    assert_eq!(
        history(&f.store, "p1"),
        [
            "power 6 r1 -",
            "type Pump r1 -",
            "type RevisionedObject r1 -"
        ]
    );
    f.publish("p1");
    // It ends with the type, but what was recorded stays.
    f.change(PLACES, "ex:p1 a sk:RevisionedObject .", "")
        .unwrap();
    assert_eq!(
        history(&f.store, "p1"),
        [
            "power 6 r1 r2",
            "type Pump r1 r2",
            "type RevisionedObject r1 r2"
        ]
    );
    f.publish("p1");
    f.change(PLANT, "ex:p1 ex:power 6 .", "ex:p1 ex:power 7 .")
        .unwrap();
    assert_eq!(history(&f.store, "p1").len(), 3);
}

#[test]
fn parts_belong_to_the_revision_of_their_object() {
    let f = Fixture::new();
    f.change("urn:g:ontology", "", "ex:hasPart a sk:PartProperty .")
        .unwrap();
    f.change(PLANT, "", PUMP).unwrap();
    f.change(
        PLANT,
        "",
        "ex:p1 ex:hasPart ex:motor . ex:motor ex:hasPart ex:shaft ; ex:kw 3 .
        ex:shaft ex:length 40 .",
    )
    .unwrap();
    assert_eq!(history(&f.store, "shaft"), ["length 40 r1 -"]);
    let revisions = "SELECT ?o { ?o pav:hasVersion ?r }";
    assert_eq!(select(&f.store, revisions), ["p1"]);
    f.publish("p1");
    f.change(PLANT, "ex:shaft ex:length 40 .", "ex:shaft ex:length 41 .")
        .unwrap();
    assert_eq!(
        history(&f.store, "shaft"),
        ["length 40 r1 r2", "length 41 r2 -"]
    );

    // Taking the motor off ends everything below it.
    f.publish("p1");
    f.change(PLANT, "ex:p1 ex:hasPart ex:motor .", "").unwrap();
    assert_eq!(
        history(&f.store, "motor"),
        ["hasPart shaft r1 r3", "kw 3 r1 r3"]
    );
    assert_eq!(
        history(&f.store, "shaft"),
        ["length 40 r1 r2", "length 41 r2 r3"]
    );

    // Moving it to another object starts there.
    f.change(
        PLANT,
        "",
        "ex:p2 a sk:RevisionedObject ; ex:hasPart ex:motor .",
    )
    .unwrap();
    let query = "SELECT ?from ?until { ?r rdf:reifies <<( ex:motor ex:kw 3 )>> ;
        sk:validFrom/prov:specializationOf ?from
        OPTIONAL { ?r sk:validUntil/prov:specializationOf ?until } }";
    assert_eq!(select(&f.store, query), ["p1 p1", "p2 -"]);

    let error = f
        .change(PLANT, "", "ex:p1 ex:hasPart ex:shaft .")
        .unwrap_err();
    assert!(matches!(error, StoreError::SharedPart { .. }), "{error}");
}

#[test]
fn a_part_that_is_an_object_has_its_own_history() {
    let f = Fixture::new();
    f.change(
        PLANT,
        "",
        "ex:hasPart a sk:PartProperty . ex:motor a sk:RevisionedObject ; ex:kw 3 .
        ex:p1 a sk:RevisionedObject ; ex:hasPart ex:motor .
        ex:p2 a sk:RevisionedObject ; ex:hasPart ex:motor .",
    )
    .unwrap();
    let query = "SELECT ?o { ?r rdf:reifies <<( ex:motor ex:kw 3 )>> ;
        sk:validFrom/prov:specializationOf ?o }";
    assert_eq!(select(&f.store, query), ["motor"]);
}

#[test]
fn declaring_a_part_property_later_includes_existing_parts() {
    let f = Fixture::new();
    f.change(PLANT, "", PUMP).unwrap();
    f.change(PLANT, "", "ex:p1 ex:hasPart ex:motor . ex:motor ex:kw 3 .")
        .unwrap();
    assert!(history(&f.store, "motor").is_empty());
    f.publish("p1");
    f.change(PLANT, "", "ex:hasPart a sk:PartProperty .")
        .unwrap();
    assert_eq!(history(&f.store, "motor"), ["kw 3 r2 -"]);
    f.publish("p1");
    f.change(PLANT, "ex:hasPart a sk:PartProperty .", "")
        .unwrap();
    assert_eq!(history(&f.store, "motor"), ["kw 3 r2 r3"]);
}

#[test]
fn replacing_a_graph_keeps_the_history() {
    let f = Fixture::new();
    f.change(PLANT, "", PUMP).unwrap();
    f.publish("p1");
    let exported = f.store.snapshot().unwrap().graph(PLANT).unwrap();
    let replace = |data: &RdfDataset| {
        let mut tx = f.store.transaction(ARNE, None).unwrap();
        tx.replace_graph(PLANT, data)?;
        tx.commit()
    };
    // Neither the export nor the plain triples change anything.
    assert_eq!(replace(&exported).unwrap(), Summary::default());
    assert_eq!(replace(&turtle(PUMP)).unwrap(), Summary::default());

    let edited = turtle("ex:p1 a sk:RevisionedObject, ex:Pump ; ex:power 8 .");
    assert_eq!(
        replace(&edited).unwrap(),
        Summary {
            added: 1,
            removed: 1
        }
    );
    assert_eq!(
        history(&f.store, "p1")[..2],
        ["power 5 r1 r2", "power 8 r2 -"]
    );
}

#[test]
fn history_cannot_be_written_directly() {
    let f = Fixture::new();
    f.change(PLANT, "", PUMP).unwrap();
    for forged in [
        "ex:p1 ex:power 9 ~ ex:mine {| sk:validFrom <http://example.org/p1/r1> |} .",
        "<urn:sk:reifier:1> rdf:reifies <<( ex:p1 ex:power 9 )>> .",
        "<urn:sk:reifier:1> ex:note 1 .",
    ] {
        let error = f.change(PLANT, "", forged).unwrap_err();
        assert!(matches!(error, StoreError::Managed(_)), "{forged}: {error}");
    }
    let mut tx = f.store.transaction(ARNE, None).unwrap();
    let graph = f.store.snapshot().unwrap().graph(PLANT).unwrap();
    let row = graph.reifier_quads().next().unwrap();
    let term = |id| graph.term_value(id);
    let error = tx
        .remove(PLANT, &term(row.s), &term(row.p), &term(row.o))
        .unwrap_err();
    assert!(matches!(error, StoreError::Managed(_)), "{error}");
    drop(tx);
    // Other reifiers are ordinary data.
    f.change(
        PLANT,
        "",
        "ex:p1 ex:power 5 ~ ex:mine {| ex:source ex:sheet |} .",
    )
    .unwrap();
    f.change(PLANT, "ex:p1 ex:power 5 .", "").unwrap();
    assert_eq!(
        select(
            &f.store,
            "ASK { ex:mine rdf:reifies ?t ; ex:source ex:sheet }"
        ),
        ["true"]
    );
}

#[test]
fn blank_nodes_get_fixed_iris() {
    let f = Fixture::new();
    let replace = |text: &str| {
        let mut tx = f.store.transaction(ARNE, None).unwrap();
        tx.replace_graph(PLANT, &turtle(text)).unwrap();
        tx.commit().unwrap()
    };
    let first =
        "ex:a ex:size [ ex:w 1 ; ex:h 2 ] , [ ex:w 1 ; ex:h 2 ] ; ex:list ( 1 2 [ ex:x 3 ] ) .
        ex:b ex:size [ ex:w 1 ; ex:h 2 ] ; ex:about <<( ex:a ex:next _:n )>> . _:n ex:x 4 .
        _:r rdf:reifies <<( ex:a ex:p ex:q )>> .";
    // Another order, other labels, and something unrelated.
    let second = "_:r5 rdf:reifies <<( ex:a ex:p ex:q )>> . _:z ex:x 4 .
        ex:b ex:about <<( ex:a ex:next _:z )>> ; ex:size [ ex:h 2 ; ex:w 1 ] ; ex:new 1 .
        ex:a ex:list ( 1 2 [ ex:x 3 ] ) ; ex:size [ ex:h 2 ; ex:w 1 ] , [ ex:w 1 ; ex:h 2 ] .";
    let rows = turtle(first).rdf_row_count();
    assert_eq!(
        replace(first),
        Summary {
            added: rows,
            removed: 0
        }
    );
    assert_eq!(
        replace(second),
        Summary {
            added: 1,
            removed: 0
        }
    );
    assert_eq!(
        select(&f.store, "SELECT ?w { ex:a ex:size/ex:w ?w }").len(),
        2
    );
    assert_eq!(
        select(
            &f.store,
            "SELECT ?x { ?s ex:list/rdf:rest+/rdf:first/ex:x ?x }"
        ),
        ["3"]
    );
    assert_eq!(
        select(
            &f.store,
            "SELECT ?x { ?s ex:about <<( ?a ?p ?n )>> . ?n ex:x ?x }"
        ),
        ["4"]
    );
    let query = "ASK { ?s ?p ?o FILTER(isBlank(?s) || isBlank(?o)) }";
    assert_eq!(select(&f.store, query), ["false"]);

    // The same description in another graph is another node.
    f.change(PLACES, "", "ex:a ex:size [ ex:w 1 ; ex:h 2 ] .")
        .unwrap();
    assert_eq!(
        select(&f.store, "SELECT ?w { ex:a ex:size/ex:w ?w }").len(),
        3
    );
}

#[test]
fn ontology_and_shapes_work_from_the_store() {
    let f = Fixture::new();
    f.change(
        "urn:g:ontology",
        "",
        "ex:Powered owl:equivalentClass
        [ a owl:Restriction ; owl:onProperty ex:drive ; owl:someValuesFrom ex:Motor ] .
        ex:Machine owl:unionOf ( ex:Pump ex:Fan ) .",
    )
    .unwrap();
    f.change("urn:g:shapes", "", "ex:S a sh:NodeShape ; sh:targetClass ex:Machine ;
        sh:rule [ a sh:TripleRule ; sh:subject sh:this ; sh:predicate ex:check ; sh:object true ;
          sh:condition [ sh:property [ sh:path ex:grade ; sh:in ( \"A\" \"B\" ) ; sh:minCount 1 ] ] ] .")
        .unwrap();
    f.change(
        PLANT,
        "",
        "ex:p1 a ex:Pump ; ex:grade \"A\" ; ex:drive ex:m1 . ex:m1 a ex:Motor .
        ex:p2 a ex:Fan ; ex:grade \"C\" .",
    )
    .unwrap();
    let snapshot = f.store.snapshot().unwrap();
    let shapes = from_dataset(&snapshot.graph("urn:g:shapes").unwrap()).unwrap();
    let explicit = snapshot.explicit().unwrap();
    let result = infer(&explicit, &shapes, InferenceOptions::default()).unwrap();
    f.store
        .replace_inferred(&result.owl, &result.shacl)
        .unwrap();
    let query = "SELECT ?s { GRAPH <urn:inferred:owl> { ?s a ex:Powered } }";
    assert_eq!(select(&f.store, query), ["p1"]);
    let query = "SELECT ?s { GRAPH <urn:inferred:owl> { ?s a ex:Machine } }";
    assert_eq!(select(&f.store, query), ["p1", "p2"]);
    let query = "SELECT ?s { GRAPH <urn:inferred:shacl> { ?s ex:check true } }";
    assert_eq!(select(&f.store, query), ["p1"]);
}
