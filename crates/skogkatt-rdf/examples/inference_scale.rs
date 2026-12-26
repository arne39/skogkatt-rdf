//! Measures one full recomputation on generated data.
//!
//! `cargo run --release --example inference_scale -- <objects> [plain|revisions]`

use std::time::Instant;

use purrdf::shapes::shapes::from_dataset;
use skogkatt_rdf::inference::{InferenceOptions, infer};

mod common;
use common::{PREFIXES, data, parse, peak_memory};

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
