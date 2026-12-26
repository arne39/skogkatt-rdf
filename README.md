# skogkatt-rdf

An opinionated RDF 1.2 store for Rust and Python: revisions per object,
automatic OWL-RL and SHACL inference, HTTP endpoints. Built on
[purrdf](https://github.com/Blackcat-Informatics/purrdf) and fjall.

**Status:** early. Only the inference step exists so far
(`crates/skogkatt-rdf/src/inference.rs`).

## Development

```bash
cargo test --release
cargo run --release --example inference_scale -- 10000 revisions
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
