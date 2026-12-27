use std::collections::BTreeSet;
use std::sync::Arc;

use purrdf::shapes::shapes::{Shapes, from_dataset};
use purrdf::{RdfDataset, parse_dataset};
use skogkatt_rdf::inference::{InferenceError, InferenceOptions, Inferred, infer};

const PREFIXES: &str = r#"
PREFIX ex: <http://example.org/>
PREFIX sk: <https://example.org/skogkatt#>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX owl: <http://www.w3.org/2002/07/owl#>
PREFIX sh: <http://www.w3.org/ns/shacl#>
PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
ex:decl sh:declare
  [ sh:prefix "ex" ; sh:namespace "http://example.org/"^^xsd:anyURI ],
  [ sh:prefix "sk" ; sh:namespace "https://example.org/skogkatt#"^^xsd:anyURI ],
  [ sh:prefix "rdf" ; sh:namespace "http://www.w3.org/1999/02/22-rdf-syntax-ns#"^^xsd:anyURI ] .
"#;

const ONTOLOGY: &str = "
ex:Pump rdfs:subClassOf ex:Device .
ex:Important rdfs:subClassOf ex:Inspectable .
ex:Device owl:disjointWith ex:Person .
";

/// Devices are important (SHACL), important things are inspectable (OWL), and
/// inspectable things get interval 12 unless one is stated (SHACL).
const RULES: &str = r#"
ex:S1 a sh:NodeShape ; sh:targetClass ex:Device ;
  sh:rule [ a sh:TripleRule ; sh:subject sh:this ; sh:predicate rdf:type ; sh:object ex:Important ] .
ex:S2 a sh:NodeShape ; sh:targetClass ex:Inspectable ;
  sh:rule [ a sh:SPARQLRule ; sh:prefixes ex:decl ;
    sh:construct "CONSTRUCT { $this ex:defaultInterval 12 } WHERE { FILTER NOT EXISTS { $this ex:interval ?x } }" ] .
"#;

fn turtle(text: &str) -> Arc<RdfDataset> {
    parse_dataset(format!("{PREFIXES}{text}").as_bytes(), "text/turtle", None).unwrap()
}

fn rules(text: &str) -> Shapes {
    from_dataset(&turtle(text)).unwrap()
}

fn run(data: &str, shapes: &str) -> Result<Inferred, InferenceError> {
    infer(
        &turtle(&format!("{ONTOLOGY}{data}")),
        &rules(shapes),
        InferenceOptions::default(),
    )
}

/// Triples about `ex:` subjects, as `subject predicate object` local names.
fn triples(data: &RdfDataset) -> BTreeSet<String> {
    data.owned_quads()
        .map(|q| format!("{} {} {}", q.subject, q.predicate, q.object))
        .map(|line| {
            line.replace("http://example.org/", "")
                .replace("http://www.w3.org/1999/02/22-rdf-syntax-ns#", "")
                .replace(['<', '>'], "")
        })
        .collect()
}

fn has(data: &RdfDataset, needle: &str) -> bool {
    triples(data).iter().any(|line| line.starts_with(needle))
}

#[test]
fn reasoners_build_on_each_other() {
    let result = run("ex:p1 a ex:Pump .", RULES).unwrap();
    assert!(has(&result.owl, "p1 type Device"));
    assert!(has(&result.shacl, "p1 type Important"));
    assert!(has(&result.owl, "p1 type Inspectable"));
    assert!(has(&result.shacl, "p1 defaultInterval"));
}

#[test]
fn explicit_and_trivial_triples_are_left_out() {
    let result = run("ex:p1 a ex:Pump .", RULES).unwrap();
    assert!(!has(&result.owl, "p1 type Pump"));
    let all = triples(&result.owl);
    assert!(all.iter().all(|line| !line.contains("sameAs")), "{all:#?}");
    assert!(triples(&result.shacl).is_disjoint(&all));
}

#[test]
fn a_later_triple_withdraws_a_default() {
    let result = run("ex:p1 a ex:Pump ; ex:interval 3 .", RULES).unwrap();
    assert!(!has(&result.shacl, "p1 defaultInterval"));
}

#[test]
fn a_contradiction_is_reported() {
    let error = run("ex:p1 a ex:Pump, ex:Person .", RULES).unwrap_err();
    assert!(
        matches!(error, InferenceError::Contradiction { .. }),
        "{error}"
    );
}

#[test]
fn reasoners_that_undo_each_other_hit_the_limit() {
    // SHACL adds ex:A unless ex:B is present, and OWL derives ex:B from ex:A.
    let shapes = r#"
ex:S a sh:NodeShape ; sh:targetClass ex:Pump ;
  sh:rule [ a sh:SPARQLRule ; sh:prefixes ex:decl ;
    sh:construct "CONSTRUCT { $this ex:a ex:x } WHERE { FILTER NOT EXISTS { $this ex:b ex:x } }" ] .
"#;
    let error = run("ex:a rdfs:subPropertyOf ex:b . ex:p1 a ex:Pump .", shapes).unwrap_err();
    assert!(matches!(error, InferenceError::NoFixpoint(16)), "{error}");
}

#[test]
fn a_rule_can_select_the_published_value() {
    let data = "
ex:p1 a ex:Pump ; ex:power 7.5 ~ ex:a2 {| sk:validFrom ex:r2 |} .
ex:a1 rdf:reifies <<( ex:p1 ex:power 5.5 )>> ; sk:validFrom ex:r1 ; sk:validUntil ex:r2 .
ex:r1 sk:status sk:Published . ex:r2 sk:status sk:Open .
";
    let shapes = r#"
ex:S a sh:NodeShape ; sh:targetClass ex:Pump ;
  sh:rule [ a sh:SPARQLRule ; sh:prefixes ex:decl ; sh:construct """
    CONSTRUCT { $this ex:publishedPower ?v } WHERE {
      ?r rdf:reifies <<( $this ex:power ?v )>> ; sk:validFrom/sk:status sk:Published .
      FILTER NOT EXISTS { ?r sk:validUntil/sk:status sk:Published }
    }""" ] .
"#;
    let result = run(data, shapes).unwrap();
    let published: Vec<_> = triples(&result.shacl)
        .into_iter()
        .filter(|line| line.contains("publishedPower"))
        .collect();
    assert_eq!(published.len(), 1, "{published:?}");
    assert!(published[0].contains("5.5"));
}

#[test]
fn owl_conclusions_keep_their_literals() {
    let result = run(
        "ex:power rdfs:subPropertyOf ex:quantity . ex:p1 ex:power 7.5 ; ex:name \"P\"@de .",
        RULES,
    )
    .unwrap();
    let all = triples(&result.owl);
    assert!(
        all.iter()
            .any(|line| line.starts_with("p1 quantity") && line.contains("7.5")),
        "{all:#?}"
    );
    assert!(
        all.iter().all(|line| !line.contains("skogkatt:literal")),
        "{all:#?}"
    );
}

#[test]
fn a_literal_in_the_ontology_still_matches() {
    let result = run(
        "ex:Big owl:onProperty ex:size ; owl:hasValue \"L\" . ex:p1 a ex:Big . ex:p2 ex:size \"L\" .",
        RULES,
    )
    .unwrap();
    assert!(has(&result.owl, "p1 size"));
    assert!(has(&result.owl, "p2 type Big"));
}

#[test]
fn two_values_of_a_functional_property_contradict() {
    let ontology = "ex:serial a owl:FunctionalProperty .";
    let error = run(&format!("{ontology} ex:p1 ex:serial 1, 2 ."), RULES).unwrap_err();
    assert!(
        matches!(error, InferenceError::Contradiction { .. }),
        "{error}"
    );
    // Same value, different spelling.
    run(&format!("{ontology} ex:p1 ex:serial 1, 01 ."), RULES).unwrap();
}

#[test]
fn contradictions_with_values_from_the_ontology_are_found() {
    let ontology = "ex:size a owl:FunctionalProperty .
        ex:Big owl:onProperty ex:size ; owl:hasValue 'L' .
        ex:Small owl:oneOf ( 'S' 'XS' ) .";
    for data in [
        "ex:p1 ex:size 'L', 'M' .",
        "ex:p1 ex:size 'M', 'L' .",
        "ex:p1 ex:size 'XS', 'M' .",
        "ex:p1 ex:size 'X', 'M' .",
        "ex:p1 a ex:Big ; ex:size 'M' .",
    ] {
        let result = run(&format!("{ontology} {data}"), "");
        let Err(InferenceError::Contradiction { triples, .. }) = result else {
            panic!("{data}: {result:?}");
        };
        assert!(triples.iter().any(|t| t.contains("\"M\"")), "{triples:?}");
    }
    let fine = run(&format!("{ontology} ex:p1 a ex:Big ; ex:size 'L' ."), "").unwrap();
    assert!(!triples(&fine.owl).iter().any(|t| t.contains("\"M\"")));
}

#[test]
fn nodes_that_reify_something_are_classified() {
    let claim = "ex:Claim rdfs:subClassOf ex:Statement . ex:Claim owl:disjointWith ex:Person .
        ex:c a ex:Claim ; rdf:reifies <<( ex:a ex:b ex:d )>> .";
    let result = run(claim, "").unwrap();
    let found = triples(&result.owl);
    assert!(found.iter().any(|t| t == "c type Statement"), "{found:?}");
    // What is stated already is not inferred again.
    assert!(
        !found
            .iter()
            .any(|t| t.starts_with("c ") && t.contains("Claim")),
        "{found:?}"
    );
    let wrong = run(&format!("{claim} ex:c a ex:Person ."), "");
    assert!(
        matches!(wrong, Err(InferenceError::Contradiction { .. })),
        "{wrong:?}"
    );
}

#[test]
fn many_values_of_general_properties_are_fast() {
    let mut data = String::new();
    for n in 0..5000 {
        data += &format!("ex:n{n} rdf:value 'value {n}' ; owl:versionInfo 'version {n}' .\n");
    }
    let start = std::time::Instant::now();
    run(&data, "").unwrap();
    assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
}
