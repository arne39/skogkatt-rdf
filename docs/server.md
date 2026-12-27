# HTTP server

```bash
cargo run --release -p skogkatt-rdf-server -- config.toml
```

## Configuration

Relative paths start at the directory of the file. Only `data` is required.

```toml
data = "store"
listen = "127.0.0.1:7878"
# Names, without port, under which a proxy or other machines reach the server.
hosts = []
query_timeout_seconds = 60

# Name in the URL = IRI of the graph. Only these graphs can be changed.
[graphs]
plant = "urn:g:plant"

[inference]
ontology_files = ["ontology.ttl"]
shapes_files = ["shapes.ttl"]
shapes_graphs = []
manual = false          # true: only on POST /inference
quiet_seconds = 30
max_wait_seconds = 300
max_rounds = 16

# Leave this section out if you do not want Turtle files.
[export]
directory = "files"
quiet_seconds = 30
max_wait_seconds = 300
```

## Endpoints

| Request | Purpose |
| --- | --- |
| `GET` or `POST /sparql` | SPARQL queries, read-only |
| `POST /graphs/{name}/changes` | Add and remove triples in one transaction |
| `PUT /graphs/{name}/object?iri=…` | Replace what this graph says about an object and its parts |
| `POST /publish` | Publish the open revisions of one or more objects together |
| `GET /inference` | State of the inferences, with violations and contradictions |
| `POST /inference` | Compute the inferences now and wait for the result |

Every change needs the query parameter `author` with an IRI and accepts `reason`.
Encode both, because an IRI may contain `#` or `&`.

```bash
curl 'http://127.0.0.1:7878/graphs/plant/changes?author=http%3A%2F%2Fexample.org%2Farne' \
  -H 'Content-Type: application/json' \
  -d '{"remove": "<http://example.org/p1> <http://example.org/power> 5 .",
       "add":    "<http://example.org/p1> <http://example.org/power> 6 ."}'

curl -X PUT 'http://127.0.0.1:7878/graphs/plant/object?iri=http%3A%2F%2Fexample.org%2Fp1&author=http%3A%2F%2Fexample.org%2Farne' \
  -H 'Content-Type: text/turtle' --data-binary @p1.ttl

curl 'http://127.0.0.1:7878/publish?author=http%3A%2F%2Fexample.org%2Farne' \
  -H 'Content-Type: application/json' -d '{"objects": ["http://example.org/p1"]}'
```

`remove` is applied before `add`. Both are Turtle documents. Changes answer with
the number of added and removed triples, errors with `{"error": "…"}`.

A query that takes too long ends with status 503. A single large step, such as
sorting millions of rows, is not interrupted, so it can take longer than the limit.
At most half as many queries run at the same time as the machine has threads; the
others wait.

## Security

The server has no login. It believes the author it is told, so it belongs behind
an application that knows its users. By default it only listens on this machine.

It refuses requests that a browser sends for a website, unless the name of the
website is in `hosts`. If the server listens on a network and `hosts` is empty, it
accepts any host name, and a website can get around this protection. The server
warns about that when it starts.
