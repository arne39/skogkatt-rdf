//! Generated data shared by the measurements.

use std::fmt::Write as _;
use std::sync::Arc;

use purrdf::{RdfDataset, parse_dataset};

pub const PREFIXES: &str = r#"
PREFIX ex: <http://example.org/>
PREFIX sk: <https://w3id.org/skogkatt-rdf#>
PREFIX prov: <http://www.w3.org/ns/prov#>
PREFIX pav: <http://purl.org/pav/>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX owl: <http://www.w3.org/2002/07/owl#>
PREFIX sh: <http://www.w3.org/ns/shacl#>
PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
"#;

pub const ONTOLOGY: &str = "
ex:Pump rdfs:subClassOf ex:Rotating . ex:Motor rdfs:subClassOf ex:Rotating .
ex:Valve rdfs:subClassOf ex:Device . ex:Rotating rdfs:subClassOf ex:Device .
ex:Important rdfs:subClassOf ex:Inspectable .
ex:partOf a owl:TransitiveProperty ; owl:inverseOf ex:hasPart .
ex:connectedTo a owl:SymmetricProperty .
";

/// Nine triples per object; with revisions, 21 more rows: a reifier with
/// `validFrom` for seven of them and seven triples about the revision.
pub fn data(objects: usize, revisions: bool) -> String {
    let mut out = format!("{PREFIXES}{ONTOLOGY}");
    for i in 0..objects {
        let class = ["Pump", "Motor", "Valve"][i % 3];
        // Trees of 1000 objects, at most three levels deep.
        let block = i / 1000 * 1000;
        let parent = block + (i - block) / 10;
        let next = if i % 1000 == 999 { block } else { i + 1 };
        let mark = |n: usize| {
            if revisions {
                format!(
                    " ~ <urn:sk:reifier:{i}-{n}> {{| sk:validFrom <http://example.org/o{i}/r1> |}}"
                )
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

pub fn parse(text: &str) -> Arc<RdfDataset> {
    parse_dataset(text.as_bytes(), "text/turtle", None).expect("generated Turtle is valid")
}

pub fn peak_memory() -> String {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            let line = s.lines().find(|line| line.starts_with("VmHWM:"))?;
            let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
            Some(format!("{} MiB", kib / 1024))
        })
        .unwrap_or_else(|| "unknown".into())
}
