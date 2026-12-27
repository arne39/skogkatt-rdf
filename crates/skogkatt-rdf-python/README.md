# skogkatt-rdf for Python

An RDF 1.2 store with revisions per object and automatic OWL-RL and SHACL
inference. The [main README](https://github.com/arne39/skogkatt-rdf) explains
the data model.

```python
from skogkatt_rdf import Namespace, Store

EX = Namespace("http://example.org/")
arne = EX.arne

with Store("data", shapes_files=["shapes.ttl"], export_directory="files") as store:
    plant = store.graph("urn:g:plant")

    with plant.transaction(author=arne) as tx:
        tx.load(open("plant.ttl").read())
    store.publish([EX.pump1], author=arne)

    with plant.transaction(author=arne, reason="measured") as tx:
        tx.remove(EX.pump1, EX.power, 5.5)
        tx.add(EX.pump1, EX.power, 7.5)

    store.publish([EX.pump1], author=arne, reason="approved")

    for row in store.query("SELECT * { <http://example.org/pump1> ?p ?o }"):
        print(row["p"], row["o"])

    print(store.diff(EX.pump1, 1, 2))
    print(store.infer_now().report)
```

- **Transactions** collect their changes and write them when the block ends. If
  the block raises an exception, nothing is written.
- **IRIs** as values must be `IRI` objects, which is what `Namespace` returns. A
  plain `str` is a string literal. `EX["pump-1"]` works for names that Python does
  not allow.
- **Numbers** mean what they mean in Turtle: `5` is an `xsd:integer`, `5.5` an
  `xsd:decimal` and `1e300` an `xsd:double`.
- **Results** of `SELECT` are a list of dictionaries, `ASK` returns a `bool`,
  `CONSTRUCT` and `DESCRIBE` return Turtle. `Literal.value` converts a literal to
  a Python value.
- **One process:** Only one process can open a store. Others use the HTTP server.
  This includes processes that `multiprocessing` forks.

## Development

```bash
uvx maturin develop --release   # in this directory, with an active venv
python -m pytest tests
```
