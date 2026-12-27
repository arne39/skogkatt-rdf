//! Measures writing with history, and typical queries compared with purrdf's
//! dataset in memory. Needs at least 4712 objects.
//!
//! `cargo run --release --example store_scale -- <objects> [directory]`

use std::path::Path;
use std::time::{Duration, Instant};

use purrdf::TermValue;
use purrdf::sparql::{NativeSparqlEngine, QueryOptions};
use skogkatt_rdf::export;
use skogkatt_rdf::store::Store;

mod common;
use common::{PREFIXES, data, parse, peak_memory};

const GRAPH: &str = "urn:g:plant";
const AUTHOR: &str = "http://example.org/arne";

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

fn timed(name: &str, work: impl FnOnce()) {
    let start = Instant::now();
    work();
    println!("  {name}: {:.2?}", start.elapsed());
}

fn main() {
    let mut args = std::env::args().skip(1);
    let objects: usize = args
        .next()
        .and_then(|arg| arg.parse().ok())
        .expect("usage: store_scale <objects> [directory]");
    // The system's temporary directory is often in memory.
    let parent = args.next().unwrap_or_else(|| "bench-data".into());
    std::fs::create_dir_all(&parent).expect("the directory is writable");
    let dir = tempfile::tempdir_in(&parent).expect("the directory is writable");

    let triples = parse(&data(objects, false));
    println!("objects={objects} triples={}", triples.rdf_row_count());

    let store = Store::open(dir.path()).expect("a new store opens");
    timed("load as first revisions", || {
        let mut tx = store.transaction(AUTHOR, None).expect("a valid author");
        tx.load(GRAPH, &triples).expect("the data is valid");
        tx.commit().expect("the disk has space");
    });
    let iris: Vec<_> = (0..objects)
        .map(|i| format!("http://example.org/o{i}"))
        .collect();
    let iris: Vec<_> = iris.iter().map(String::as_str).collect();
    timed("publish all", || {
        store.publish(&iris, AUTHOR, None).expect("all are open");
    });
    println!("  peak={}", peak_memory());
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

    // Single changes, once the store is at rest.
    let change = |object: &str, old: &str, new: &str| {
        let value = |text: &str| TermValue::Literal {
            lexical_form: text.into(),
            datatype: "http://www.w3.org/2001/XMLSchema#integer".into(),
            language: None,
            direction: None,
        };
        let (s, p) = (
            TermValue::Iri(object.into()),
            TermValue::Iri("http://example.org/power".into()),
        );
        let mut tx = store.transaction(AUTHOR, None).expect("a valid author");
        tx.remove(GRAPH, &s, &p, &value(old)).expect("readable");
        tx.add(GRAPH, &s, &p, &value(new)).expect("valid");
        assert_eq!(tx.commit().expect("the disk has space").removed, 1);
    };
    let object = iris[4711];
    timed("change one value, new revision", || {
        change(object, "211", "1")
    });
    timed("change it again", || change(object, "1", "2"));
    timed("publish one", || {
        store.publish(&[object], AUTHOR, None).expect("open");
    });
    timed("compare two revisions", || {
        let snapshot = store.snapshot().expect("readable");
        let diff = snapshot.diff(object, 1, 2).expect("both exist");
        assert_eq!(diff.added.len(), 1);
    });
    timed("revert to the first revision", || {
        let mut tx = store.transaction(AUTHOR, None).expect("a valid author");
        tx.revert(object, 1).expect("the revision exists");
        assert_eq!(tx.commit().expect("the disk has space").added, 1);
    });

    let files = tempfile::tempdir_in(&parent).expect("a writable directory");
    timed("export all graphs", || {
        export::write(&store.snapshot().expect("readable"), files.path()).expect("writable");
    });
    timed("export without changes", || {
        export::write(&store.snapshot().expect("readable"), files.path()).expect("writable");
    });
    let copy = tempfile::tempdir_in(&parent).expect("a writable directory");
    timed("rebuild", || {
        Store::rebuild(copy.path(), files.path()).expect("a complete export");
    });

    let engine = NativeSparqlEngine::new();
    let snapshot = store.snapshot().expect("the store is readable");
    let memory = snapshot.explicit().expect("the store is readable");
    println!("  rows with history={}", memory.rdf_row_count());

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
