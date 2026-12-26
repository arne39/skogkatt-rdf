//! Measures loading and typical queries against purrdf's dataset in memory.
//!
//! `cargo run --release --example store_scale -- <objects> [directory]`

use std::path::Path;
use std::time::{Duration, Instant};

use purrdf::RdfDatasetBuilder;
use purrdf::sparql::{NativeSparqlEngine, QueryOptions};
use skogkatt_rdf::store::Store;

mod common;
use common::{PREFIXES, data, parse, peak_memory};

const GRAPH: &str = "urn:g:plant";

const QUERIES: [(&str, &str); 6] = [
    ("one object", "SELECT * { ex:o4711 ?p ?o }"),
    (
        "one object at revision 1",
        "SELECT ?p ?o { ?r rdf:reifies <<( ex:o4711 ?p ?o )>> ; sk:validFrom/sk:revisionNumber ?from
           OPTIONAL { ?r sk:validUntil/sk:revisionNumber ?until }
           FILTER(?from <= 1 && (!BOUND(?until) || ?until > 1)) }",
    ),
    (
        "neighbours of one object",
        "SELECT * { ex:o4711 ex:connectedTo/ex:connectedTo ?x . ?x a ?c ; ex:name ?n }",
    ),
    (
        "one site with filter",
        "SELECT ?s ?w { ?s ex:site ex:site7 ; a ex:Pump ; ex:power ?w FILTER(?w > 400) }",
    ),
    (
        "average over all pumps",
        "SELECT (AVG(?w) AS ?a) { ?s a ex:Pump ; ex:power ?w }",
    ),
    ("count everything", "SELECT (COUNT(*) AS ?n) { ?s ?p ?o }"),
];

/// The median of five runs, so the caches are warm.
fn median(mut run: impl FnMut() -> usize) -> (Duration, usize) {
    let mut rows = 0;
    let mut times: Vec<Duration> = (0..5)
        .map(|_| {
            let start = Instant::now();
            rows = run();
            start.elapsed()
        })
        .collect();
    times.sort();
    (times[2], rows)
}

fn size_on_disk(path: &Path) -> u64 {
    std::fs::read_dir(path).map_or(0, |entries| {
        entries
            .flatten()
            .map(|entry| match entry.metadata() {
                Ok(meta) if meta.is_dir() => size_on_disk(&entry.path()),
                Ok(meta) => meta.len(),
                Err(_) => 0,
            })
            .sum()
    })
}

fn main() {
    let mut args = std::env::args().skip(1);
    let objects: usize = args
        .next()
        .and_then(|arg| arg.parse().ok())
        .expect("usage: store_scale <objects> [directory]");
    let parent = args.next().map_or_else(std::env::temp_dir, Into::into);
    let dir = tempfile::tempdir_in(parent).expect("the directory is writable");

    let triples = parse(&data(objects, true));
    println!("objects={objects} rows={}", triples.rdf_row_count());

    let store = Store::open(dir.path()).expect("a new store opens");
    let start = Instant::now();
    let mut tx = store.transaction().expect("no other writer");
    tx.load(GRAPH, &triples).expect("the data is valid");
    tx.commit().expect("the disk has space");
    println!("  load={:.2?} peak={}", start.elapsed(), peak_memory());
    // A server stays open long enough for fjall to finish writing its tables.
    std::thread::sleep(Duration::from_secs(5));
    drop(store);
    let start = Instant::now();
    let store = Store::open(dir.path()).expect("the store reopens");
    println!(
        "  reopen={:.2?} disk={} MiB",
        start.elapsed(),
        size_on_disk(dir.path()) >> 20
    );

    let mut builder = RdfDatasetBuilder::new();
    builder.push_dataset(&triples).expect("fits in memory");
    let memory = builder.freeze().expect("valid data");
    let engine = NativeSparqlEngine::new();
    let snapshot = store.snapshot().expect("the store is readable");

    for (name, query) in QUERIES {
        let query = format!("{PREFIXES}{query}");
        let (disk, rows) = median(|| {
            let result = snapshot.query(&query).expect("the query is valid");
            result.solutions().map_or(0, |(_, rows)| rows.len())
        });
        let prepared = engine
            .prepare_query(&query, None)
            .expect("the query is valid");
        let (ram, expected) = median(|| {
            let result = engine
                .query_prepared_view(&*memory, &prepared, &[], &QueryOptions::EMPTY)
                .expect("the query runs");
            result.solutions().map_or(0, |(_, rows)| rows.len())
        });
        assert_eq!(rows, expected, "{name}");
        println!("  {name}: store={disk:.2?} memory={ram:.2?} rows={rows}");
    }
}
