//! Measures one full recomputation on generated data.
//!
//! `cargo run --release --example inference_scale -- <objects> [plain|revisions]`

use std::sync::Arc;
use std::time::Instant;

use purrdf::shapes::shapes::from_dataset;
use purrdf::{RdfDataset, parse_dataset};
use skogkatt_rdf::inference::{InferenceOptions, infer};
use std::fmt::Write as _;

const PREFIXES: &str = r#"
PREFIX ex: <http://example.org/>
PREFIX sk: <https://example.org/skogkatt#>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX pav: <http://purl.org/pav/>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX owl: <http://www.w3.org/2002/07/owl#>
PREFIX sh: <http://www.w3.org/ns/shacl#>
PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
"#;

const ONTOLOGY: &str = "
ex:Pump rdfs:subClassOf ex:Rotating . ex:Motor rdfs:subClassOf ex:Rotating .
ex:Valve rdfs:subClassOf ex:Device . ex:Rotating rdfs:subClassOf ex:Device .
ex:Important rdfs:subClassOf ex:Inspectable .
ex:partOf a owl:TransitiveProperty ; owl:inverseOf ex:hasPart .
ex:connectedTo a owl:SymmetricProperty .
";

const RULES: &str = r#"
ex:decl sh:declare
  [ sh:prefix "ex" ; sh:namespace "http://example.org/"^^xsd:anyURI ],
  [ sh:prefix "sk" ; sh:namespace "https://example.org/skogkatt#"^^xsd:anyURI ],
  [ sh:prefix "rdf" ; sh:namespace "http://www.w3.org/1999/02/22-rdf-syntax-ns#"^^xsd:anyURI ] .
ex:S1 a sh:NodeShape ; sh:targetClass ex:Rotating ;
  sh:rule [ a sh:TripleRule ; sh:subject sh:this ; sh:predicate rdf:type ; sh:object ex:Important ] .
ex:S2 a sh:NodeShape ; sh:targetClass ex:Inspectable ;
  sh:rule [ a sh:SPARQLRule ; sh:prefixes ex:decl ;
    sh:construct "CONSTRUCT { $this ex:defaultInterval 12 } WHERE { FILTER NOT EXISTS { $this ex:interval ?x } }" ] .
"#;

/// Nine triples per object; with revisions, 21 more rows: a reifier with
/// `validFrom` for seven of them and seven triples about the revision.
fn data(objects: usize, revisions: bool) -> String {
    let mut out = format!("{PREFIXES}{ONTOLOGY}");
    for i in 0..objects {
        let class = ["Pump", "Motor", "Valve"][i % 3];
        // Trees of 1000 objects, at most three levels deep.
        let block = i / 1000 * 1000;
        let parent = block + (i - block) / 10;
        let next = if i % 1000 == 999 { block } else { i + 1 };
        let mark = |n: usize| {
            if revisions {
                format!(" ~ <urn:sk:{i}-{n}> {{| sk:validFrom <http://example.org/o{i}/r1> |}}")
            } else {
                String::new()
            }
        };
        let _ = writeln!(
            out,
            "ex:o{i} a sk:RevisionedObject, ex:{class}{} ; ex:name \"Object {i}\"{} ; \
             ex:power {}{} ; ex:mass {}{} ; ex:site ex:site{}{} ; \
             ex:partOf ex:o{parent}{} ; ex:connectedTo ex:o{next}{} ; ex:serial \"SN-{i}\" .",
            mark(0),
            mark(1),
            i % 500,
            mark(2),
            i % 900,
            mark(3),
            i % 50,
            mark(4),
            mark(5),
            mark(6),
        );
        if revisions {
            let _ = writeln!(
                out,
                "<http://example.org/o{i}/r1> a sk:Revision, prov:Entity ; \
                 prov:specializationOf ex:o{i} ; sk:revisionNumber 1 ; pav:version \"1\" ; \
                 sk:status sk:Published ; prov:wasAttributedTo ex:user{} .",
                i % 20
            );
        }
    }
    out
}

fn parse(text: &str) -> Arc<RdfDataset> {
    parse_dataset(text.as_bytes(), "text/turtle", None).expect("generated Turtle is valid")
}

fn peak_memory() -> String {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            let line = s.lines().find(|line| line.starts_with("VmHWM:"))?;
            let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
            Some(format!("{} MiB", kib / 1024))
        })
        .unwrap_or_else(|| "unknown".into())
}

fn main() {
    let mut args = std::env::args().skip(1);
    let objects: usize = args
        .next()
        .and_then(|arg| arg.parse().ok())
        .expect("usage: inference_scale <objects> [plain|revisions]");
    let revisions = args.next().is_none_or(|arg| arg != "plain");

    let mut text = data(objects, revisions);
    if std::env::var_os("NO_LITERALS").is_some() {
        // Turns every literal into an IRI, to separate its cost from the rest.
        text = text
            .replace("ex:name \"Object ", "ex:name ex:n\"")
            .replace("ex:serial \"SN-", "ex:serial ex:s\"")
            .replace("ex:power ", "ex:power ex:v")
            .replace("ex:mass ", "ex:mass ex:m")
            .replace("sk:revisionNumber ", "sk:revisionNumber ex:v")
            .replace("pav:version \"", "pav:version ex:v\"")
            .replace('"', "");
    }
    let explicit = parse(&text);
    let shapes = from_dataset(&parse(&format!("{PREFIXES}{RULES}"))).expect("rules are valid");
    println!(
        "objects={objects} revisions={revisions} rows={} loaded_peak={}",
        explicit.rdf_row_count(),
        peak_memory()
    );

    let start = Instant::now();
    match infer(&explicit, &shapes, InferenceOptions::default()) {
        Ok(result) => {
            for (n, round) in result.rounds.iter().enumerate() {
                println!(
                    "  round {} owl={:.2?} shacl={:.2?}",
                    n + 1,
                    round.owl,
                    round.shacl
                );
            }
            println!(
                "  total={:.2?} owl_triples={} shacl_triples={} peak={}",
                start.elapsed(),
                result.owl.quad_count(),
                result.shacl.quad_count(),
                peak_memory()
            );
        }
        Err(error) => println!("  failed after {:.2?}: {error}", start.elapsed()),
    }
}
