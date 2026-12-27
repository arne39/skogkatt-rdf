# skogkatt-rdf

An opinionated RDF 1.2 store for Rust and Python: revisions per object,
automatic OWL-RL and SHACL inference, HTTP endpoints. Built on
[purrdf](https://github.com/Blackcat-Informatics/purrdf) and fjall.

**Status:** early. The library, the HTTP server and the Python package work and are
tested with generated data. Nothing is released yet, and the format on disk may
still change.

| Part | Where |
| --- | --- |
| Rust library | `crates/skogkatt-rdf` |
| [HTTP server](docs/server.md) | `crates/skogkatt-rdf-server` |
| [Python package](crates/skogkatt-rdf-python/README.md) | `crates/skogkatt-rdf-python` |
| [Data model and vocabulary](docs/data-model.md) | `docs` |

## How it works

```rust
let store = Store::open("data")?;

let mut tx = store.transaction("http://example.org/arne", Some("measured"))?;
tx.load("urn:g:plant", &turtle)?;
tx.commit()?;

store.publish(&["http://example.org/pump1"], "http://example.org/arne", None)?;

let result = store.snapshot()?.query("SELECT * { ?s ?p ?o }")?;

// Keeps inferences, the report and the Turtle files up to date.
let service = Service::start(store, Config {
    shapes_files: vec!["shapes.ttl".into()],
    inference: Some(Timing::default()),
    export_directory: Some("files".into()),
    export: Some(Timing::default()),
    ..Config::default()
})?;
let status = service.infer_now()?;
```

- **Revisions:** An object of type `sk:RevisionedObject` has a history. Its first
  change opens a revision, `publish` fixes it. Every triple gets a reifier with
  `sk:validFrom` and, once removed, `sk:validUntil`. `sk:` is `https://w3id.org/skogkatt-rdf#`.
- **History:** `Snapshot::revisions`, `state` and `diff` read it.
  `Transaction::revert` gives an object the triples of an old revision, as a
  change in the open revision. History is never rewritten.
- **References to a triple:** `Snapshot::reifier` returns the IRI for a current
  triple. Other objects can use it as a value. The store keeps such a reifier even
  if a draft takes the triple back.
- **Parts:** Declare `ex:hasPart a sk:PartProperty` in any data graph, and changes
  to the value belong to the revision of the object. A part has exactly one object.
- **Transactions:** Each one is a `prov:Activity` in the graph `urn:sk:revisions`.
- **Inference:** A `Service` owns the store. After 30 seconds without a change, and
  after 5 minutes at the latest, it computes OWL-RL and the SHACL rules from
  scratch and exchanges both inferred graphs. Ontologies and shapes can be files
  or graphs. `owl:imports` is not followed.
- **Violations** never block a change. `Service::status` lists them. If the data
  contradicts the ontology, it names the triples, and the old inferences stay and
  count as stale.
- **Turtle files:** The service writes one sorted file per graph. `Store::rebuild`
  creates a new store from them, including the history. Do not edit the files: a
  rebuild refuses files that differ from the export. An export never overwrites the
  files of another store, so a lost store does not take its copy with it.
  If you restore an older backup of a store, save the files first: the next export
  brings them to the older state.
- **Blank nodes** become IRIs starting with `urn:sk:node:`. They depend on the
  graph and on everything said about the connected blank nodes. If that changes,
  so do the IRIs.
- **Queries:** Without `GRAPH`, a query sees all graphs except those starting with
  `urn:inferred:`.

## Development

```bash
cargo test --release
cargo run --release --example inference_scale -- 10000 revisions
cargo run --release --example store_scale -- 25000
```

Use the release profile for tests as well: purrdf is large, and a second debug
build takes about 3 GB of disk space.

## Cost of one full recomputation

Generated data, purrdf 5.1.3, 16 threads, 2026-12-26 and 27, single runs on a machine
with other services running. Each run needed two rounds.

| Objects | Rows | Time | Peak memory |
| ---: | ---: | ---: | ---: |
| 10,000 without revisions | 90,008 | 8.3 s | 0.8 GiB |
| 10,000 with revisions | 300,008 | 15.3 s | 1.5 GiB |
| 25,000 with revisions | 750,008 | 39.8 s | 3.2 GiB |
| 100,000 with revisions | 3,000,008 | 207 s | 12.6 GiB |

## Cost of writing and querying

25,000 revisioned objects: 225,008 triples, 1,150,056 rows with history, 202 MiB
on an SSD. Same machine, 2026-12-27, single runs for writing.

| Operation | Time |
| --- | ---: |
| Load everything as first revisions | 8.2 s |
| Publish all 25,000 revisions | 1.7 s |
| Change one value | 1 to 3 ms |
| Publish one revision | 0.9 ms |
| Compare two revisions of one object | 0.4 ms |
| Revert one object | 1.3 ms |
| Export all graphs | 6.5 s |
| Rebuild the store from the files | 14.2 s |

A single change took up to 1 s right after loading, while fjall was still writing
its tables.

Queries are the median of five runs with warm caches. The last column is
purrdf's own dataset in memory.

| Query | Store | In memory |
| --- | ---: | ---: |
| One object | 0.15 ms | 0.02 ms |
| One object at an old revision | 0.9 ms | 0.12 ms |
| One site with a filter, 33 results | 4.6 ms | 0.4 ms |
| Average over all pumps | 38 ms | 6 ms |
| Count all triples | 381 ms | 73 ms |

## Known limits

- OWL-RL does not report literals outside the `rdfs:range` of a property or with a
  text that their datatype does not allow. It does not treat `1` and `01` as equal.
  SHACL shapes can check all of that.
- A time limit for queries does not interrupt a single large step inside purrdf.
  In a test, sorting 16 million rows ended after 8 instead of 2 seconds.
- `FROM` in a query [drops reifiers](https://github.com/Blackcat-Informatics/purrdf/issues/2114).

## License

MIT or Apache-2.0, at your option. See `LICENSE-MIT` and `LICENSE-APACHE`.
