# skogkatt-rdf

An opinionated RDF 1.2 store for Rust and Python: revisions per object,
automatic OWL-RL and SHACL inference, HTTP endpoints. Built on
[purrdf](https://github.com/Blackcat-Informatics/purrdf) and fjall.

**Status:** early. Two parts of `crates/skogkatt-rdf` exist so far:

- `store`: named graphs on disk, atomic transactions, read-only SPARQL
- `inference`: full recomputation of the OWL-RL and SHACL graphs

Without `GRAPH`, a query sees all graphs except those starting with
`urn:inferred:`. Blank nodes are refused, because they have no identity outside
their document.

## Development

```bash
cargo test --release
cargo run --release --example inference_scale -- 10000 revisions
cargo run --release --example store_scale -- 30000
```

Use the release profile for tests as well: purrdf is large, and a second debug
build takes about 3 GB of disk space.

## Cost of one full recomputation

Generated data, purrdf 5.1.3, 16 threads, 2026-12-26, single runs on a machine
with other services running. Each run needed two rounds.

| Objects | Rows | Time | Peak memory |
| ---: | ---: | ---: | ---: |
| 10,000 without revisions | 90,008 | 8.3 s | 0.8 GiB |
| 10,000 with revisions | 300,008 | 15.3 s | 1.5 GiB |
| 25,000 with revisions | 750,008 | 39.8 s | 3.2 GiB |

## Cost of queries

900,008 rows (30,000 objects with revisions) in one graph, same machine, median
of five runs with warm caches. The last column is purrdf's own dataset in
memory. Loading took 14 s, the store takes 124 MiB on disk.

| Query | Store | In memory |
| --- | ---: | ---: |
| One object | 0.15 ms | 0.02 ms |
| One object at an old revision | 0.55 ms | 0.07 ms |
| One site with a filter, 40 results | 5.9 ms | 0.7 ms |
| Average over all pumps | 77 ms | 6 ms |
| Count all triples | 294 ms | 66 ms |
