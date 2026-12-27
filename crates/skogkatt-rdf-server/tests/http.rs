use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use serde_json::{Value, json};
use skogkatt_rdf::service::Service;
use skogkatt_rdf::store::Store;
use skogkatt_rdf_server::config::ConfigError;
use skogkatt_rdf_server::{Config, router};
use tower::ServiceExt;

const PREFIXES: &str = "PREFIX ex: <http://example.org/>
PREFIX sk: <https://w3id.org/skogkatt-rdf#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
";
const BY: &str = "author=http%3A%2F%2Fexample.org%2Farne&reason=because";
const P1: &str = "http://example.org/p1";

struct Server {
    router: Router,
    _dir: tempfile::TempDir,
}

struct Reply {
    status: StatusCode,
    content_type: String,
    body: String,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("{e}: {}", self.body))
    }
}

impl Server {
    fn new() -> Self {
        Self::with("query_timeout_seconds = 20")
    }

    fn with(settings: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let ontology = "ex:Pump rdfs:subClassOf ex:Device . ex:hasPart a sk:PartProperty .";
        std::fs::write(dir.path().join("onto.ttl"), format!("{PREFIXES}{ontology}")).unwrap();
        let path = dir.path().join("config.toml");
        let text = format!(
            "data = \"store\"\n{settings}\n
            [graphs]\nplant = \"urn:g:plant\"\nplaces = \"urn:g:places\"\n
            [inference]\nmanual = true\nontology_files = [\"onto.ttl\"]\n
            [export]\ndirectory = \"files\"\nquiet_seconds = 1000"
        );
        std::fs::write(&path, text).unwrap();
        let config = Config::read(&path).unwrap();
        let store = Store::open(&config.data).unwrap();
        let service = Service::start(store, config.service()).unwrap();
        let router = router(Arc::new(service), &config);
        Self { router, _dir: dir }
    }

    async fn send(&self, request: Request<Body>) -> Reply {
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let content_type = response.headers().get("content-type");
        let content_type = content_type.map_or("", |v| v.to_str().unwrap()).to_owned();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        Reply {
            status,
            content_type,
            body: String::from_utf8(body.to_vec()).unwrap(),
        }
    }

    async fn call(&self, method: &str, uri: &str, kind: &str, body: impl Into<Body>) -> Reply {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header("host", "localhost:7878");
        let request = if kind.is_empty() {
            request
        } else {
            request.header("content-type", kind)
        };
        self.send(request.body(body.into()).unwrap()).await
    }

    async fn change(&self, graph: &str, remove: &str, add: &str) -> Reply {
        let body = json!({
            "remove": format!("{PREFIXES}{remove}"),
            "add": format!("{PREFIXES}{add}"),
        });
        let uri = format!("/graphs/{graph}/changes?{BY}");
        let body = body.to_string();
        self.call("POST", &uri, "application/json", body).await
    }

    async fn ask(&self, pattern: &str) -> bool {
        let query = format!("{PREFIXES}ASK {{ {pattern} }}");
        let kind = "application/sparql-query";
        let reply = self.call("POST", "/sparql", kind, query).await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        reply.json()["boolean"].as_bool().unwrap()
    }
}

const PUMP: &str = "ex:p1 a sk:RevisionedObject, ex:Pump ; ex:power 5 ; ex:hasPart ex:m .
    ex:m ex:kw 3 .";

#[tokio::test]
async fn changes_are_published_and_replaced() {
    let server = Server::new();
    let reply = server.change("plant", "", PUMP).await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert_eq!(reply.json(), json!({ "added": 5, "removed": 0 }));
    let reply = server
        .change("plant", "ex:p1 ex:power 5 .", "ex:p1 ex:power 6 .")
        .await;
    assert_eq!(reply.json(), json!({ "added": 1, "removed": 1 }));
    assert!(server.ask("GRAPH <urn:g:plant> { ex:p1 ex:power 6 }").await);
    let recorded = "?t <http://www.w3.org/ns/prov#wasAssociatedWith> ex:arne ;
        rdfs:comment 'because'";
    assert!(server.ask(recorded).await);

    let body = json!({ "objects": [P1] }).to_string();
    let uri = format!("/publish?{BY}");
    let publish = || server.call("POST", &uri, "application/json", body.clone());
    let reply = publish().await;
    assert_eq!(reply.json(), json!({ "published": [P1] }));
    let reply = publish().await;
    assert_eq!(reply.status, 409);
    assert!(reply.json()["error"].as_str().unwrap().contains(P1));

    let uri = format!("/graphs/plant/object?iri=http%3A%2F%2Fexample.org%2Fp1&{BY}");
    let new = format!("{PREFIXES}ex:p1 a sk:RevisionedObject, ex:Pump ; ex:power 6 .");
    let reply = server
        .call("PUT", &uri, "text/turtle; charset=utf-8", new)
        .await;
    assert_eq!(reply.json(), json!({ "added": 0, "removed": 2 }));
    assert!(
        server
            .ask("ex:p1 <http://purl.org/pav/hasVersion> <http://example.org/p1/r2>")
            .await
    );
}

#[tokio::test]
async fn inferences_are_computed_on_request() {
    let server = Server::new();
    server.change("plant", "", PUMP).await;
    let status = server.call("GET", "/inference", "", "").await.json();
    assert_eq!(
        (&status["stale"], &status["report"]),
        (&json!(true), &Value::Null)
    );
    let status = server.call("POST", "/inference", "", "").await.json();
    assert_eq!(status["stale"], json!(false));
    assert_eq!(status["report"]["conforms"], json!(true));
    let inferred = "GRAPH <urn:inferred:owl> { ex:p1 a ex:Device }";
    assert!(server.ask(inferred).await);
    assert!(!server.ask("ex:p1 a ex:Device").await);
}

#[tokio::test]
async fn queries_follow_the_protocol() {
    let server = Server::new();
    server.change("plant", "", PUMP).await;
    let get = |query: &str, accept: &str| {
        let encoded: String = query.bytes().map(|byte| format!("%{byte:02X}")).collect();
        let request = Request::builder()
            .uri(format!("/sparql?query={encoded}"))
            .header("host", "127.0.0.1")
            .header("accept", accept)
            .body(Body::empty())
            .unwrap();
        server.send(request)
    };
    let select = "SELECT ?w { ?s <http://example.org/power> ?w }";
    let reply = get(select, "*/*").await;
    assert_eq!(reply.content_type, "application/sparql-results+json");
    assert_eq!(reply.json()["results"]["bindings"][0]["w"]["value"], "5");
    let reply = get(select, "text/csv;q=0.9, text/html").await;
    assert_eq!(
        (&*reply.content_type, &*reply.body),
        ("text/csv", "w\r\n5\r\n")
    );
    let construct = "CONSTRUCT { ?s ?p ?o } WHERE { ?s ?p ?o . ?s <http://example.org/kw> 3 }";
    let reply = get(construct, "text/turtle").await;
    assert_eq!(reply.content_type, "text/turtle");
    assert!(
        reply.body.contains("<http://example.org/m>"),
        "{}",
        reply.body
    );
    let reply = get(select, "application/json").await;
    assert_eq!(reply.content_type, "application/sparql-results+json");
    assert_eq!(get(select, "image/png").await.status, 406);
    assert_eq!(get("SELECT nonsense", "*/*").await.status, 400);
    let remote = "SELECT * { SERVICE <http://127.0.0.1:9/sparql> { ?s ?p ?o } }";
    let reply = get(remote, "*/*").await;
    assert_eq!(reply.status, 400, "{}", reply.body);

    let form = "application/x-www-form-urlencoded";
    let reply = server
        .call(
            "POST",
            "/sparql",
            form,
            "query=ASK%20%7B%20%3Fs%20%3Fp%205%20%7D",
        )
        .await;
    assert_eq!(reply.json()["boolean"], json!(true));
    for (kind, body) in [
        (form, "update=CLEAR%20ALL"),
        ("application/sparql-update", "CLEAR ALL"),
        ("application/sparql-query", "CLEAR ALL"),
    ] {
        let status = server.call("POST", "/sparql", kind, body).await.status;
        assert!(status.is_client_error(), "{kind} {status}");
    }
    assert!(server.ask("ex:p1 ex:power 5").await);
    assert_eq!(server.call("DELETE", "/sparql", "", "").await.status, 405);
    let reply = server.call("GET", "/nothing", "", "").await;
    assert_eq!(reply.status, 404);
    assert!(reply.json()["error"].is_string());
}

#[tokio::test]
async fn unsuitable_changes_are_refused() {
    let server = Server::new();
    server.change("plant", "", PUMP).await;
    assert_eq!(server.change("other", "", "").await.status, 404);
    assert_eq!(server.change("plant", "", "nonsense").await.status, 400);
    let history = "<urn:sk:reifier:1> ex:a ex:b .";
    assert_eq!(server.change("plant", "", history).await.status, 403);
    let shared = "ex:p2 a sk:RevisionedObject ; ex:hasPart ex:m .";
    assert_eq!(server.change("plant", "", shared).await.status, 409);

    let json = "application/json";
    let uri = "/graphs/plant/changes";
    for (uri, kind, body, status) in [
        (uri.to_owned(), json, "{}", 400),
        (format!("{uri}?author=arne"), json, "{}", 400),
        (format!("{uri}?{BY}&resaon=x"), json, "{}", 400),
        (format!("{uri}?{BY}"), "text/plain", "{}", 415),
        (format!("{uri}?{BY}"), json, r#"{"added":""}"#, 422),
        (format!("/publish?{BY}"), json, r#"{"objects":[]}"#, 400),
        (format!("/graphs/plant/object?{BY}"), "text/turtle", "", 400),
    ] {
        let reply = server.call("POST", &uri, kind, body).await;
        let reply = if uri.contains("object?") {
            assert_eq!(reply.status, 405);
            assert!(reply.json()["error"].is_string());
            server.call("PUT", &uri, kind, body).await
        } else {
            reply
        };
        assert_eq!(reply.status, status, "{uri} {body}: {}", reply.body);
        assert!(reply.json()["error"].is_string(), "{uri}");
    }
    let uri = format!("/graphs/plant/object?iri={P1}&{BY}");
    let reply = server.call("PUT", &uri, "application/json", "").await;
    assert_eq!(reply.status, 415);
    let other = format!("{PREFIXES}ex:p2 ex:power 1 .");
    let reply = server.call("PUT", &uri, "text/turtle", other).await;
    assert_eq!(reply.status, 400);
    assert!(server.ask("ex:p1 ex:power 5").await);
    // This would have exhausted the stack.
    let nested = format!("ex:a ex:b {}", "<<( ex:a ex:b ".repeat(50_000));
    assert_eq!(server.change("plant", "", &nested).await.status, 400);
}

#[tokio::test]
async fn websites_cannot_use_a_local_server() {
    let send = |server: &Server, host: &str, origin: Option<&str>| {
        let mut request = Request::builder().uri("/inference").header("host", host);
        if let Some(origin) = origin {
            request = request.header("origin", origin);
        }
        let request = request.body(Body::empty()).unwrap();
        let router = server.router.clone();
        async move { router.oneshot(request).await.unwrap().status().as_u16() }
    };
    let server = Server::new();
    assert_eq!(send(&server, "localhost:7878", None).await, 200);
    assert_eq!(send(&server, "[::1]:7878", None).await, 200);
    assert_eq!(send(&server, "evil.example", None).await, 403);
    assert_eq!(
        send(&server, "localhost.evil.example:7878", None).await,
        403
    );
    let local = "localhost:7878";
    assert_eq!(
        send(&server, local, Some("https://evil.example")).await,
        403
    );
    assert_eq!(send(&server, local, Some("null")).await, 403);
    assert_eq!(
        send(&server, local, Some("http://localhost:7878")).await,
        200
    );

    let server = Server::with("hosts = [\"rdf.example\"]");
    assert_eq!(send(&server, "rdf.example", None).await, 200);
    assert_eq!(send(&server, "rdf.example:8080", None).await, 200);
    // A proxy may replace the host but not the origin.
    let origin = Some("https://rdf.example");
    assert_eq!(send(&server, local, origin).await, 200);
    let origin = Some("https://rdf.example.evil.example");
    assert_eq!(send(&server, local, origin).await, 403);
    let server = Server::with("listen = \"127.0.0.2:7878\"");
    assert_eq!(send(&server, "127.0.0.2:7878", None).await, 200);
    assert_eq!(send(&server, "127.0.0.3:7878", None).await, 403);

    // Links and images send no origin.
    let server = Server::new();
    for (site, status) in [("cross-site", 403), ("same-site", 403), ("none", 200)] {
        let request = Request::builder()
            .uri("/sparql?query=ASK%20%7B%7D")
            .header("host", local)
            .header("sec-fetch-site", site);
        let request = request.body(Body::empty()).unwrap();
        assert_eq!(server.send(request).await.status, status, "{site}");
    }
    let server = Server::with("listen = \"0.0.0.0:7878\"");
    assert_eq!(send(&server, "anything.example", None).await, 200);
}

#[tokio::test]
async fn long_queries_end() {
    let server = Server::with("query_timeout_seconds = 1");
    let many: String = (0..300).map(|n| format!("ex:n{n} ex:v {n} . ")).collect();
    server.change("plant", "", &many).await;
    let slow = "SELECT (COUNT(*) AS ?n) { ?a <http://example.org/v> ?x . ?b <http://example.org/v> ?y .
        ?c <http://example.org/v> ?z . ?d <http://example.org/v> ?w FILTER(?x + ?y + ?z + ?w = -1) }";
    let start = Instant::now();
    let kind = "application/sparql-query";
    assert_eq!(server.call("POST", "/sparql", kind, slow).await.status, 503);
    assert!(start.elapsed() < Duration::from_secs(8));
}

/// Without that, the queries of impatient clients would block all others.
#[tokio::test]
async fn abandoned_queries_stop() {
    let server = Server::with("query_timeout_seconds = 100");
    let many: String = (0..300).map(|n| format!("ex:n{n} ex:v {n} . ")).collect();
    server.change("plant", "", &many).await;
    let slow = "SELECT (COUNT(*) AS ?n) { ?a <http://example.org/v> ?x . ?b <http://example.org/v> ?y .
        ?c <http://example.org/v> ?z . ?d <http://example.org/v> ?w FILTER(?x + ?y + ?z + ?w = -1) }";
    let kind = "application/sparql-query";
    let start = Instant::now();
    for _ in 0..40 {
        let request = server.call("POST", "/sparql", kind, slow);
        let limit = Duration::from_millis(50);
        assert!(tokio::time::timeout(limit, request).await.is_err());
    }
    assert!(server.ask("ex:n1 ex:v 1").await);
    assert!(start.elapsed() < Duration::from_secs(20));
}

#[test]
fn unsuitable_configurations_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let read = |text: &str| {
        std::fs::write(&path, text).unwrap();
        Config::read(&path)
    };
    let config = read("data = \"d\"").unwrap();
    assert_eq!(config.data, dir.path().join("d"));
    assert!(config.listen.ip().is_loopback());
    assert!(config.service().inference.is_some());
    assert!(matches!(read("data = 1"), Err(ConfigError::Syntax(..))));
    assert!(matches!(
        read("data = \"d\"\ndate = 1"),
        Err(ConfigError::Syntax(..))
    ));
    for iri in ["plant", "urn:inferred:owl", "urn:sk:revisions"] {
        let text = format!("data = \"d\"\n[graphs]\na = \"{iri}\"");
        assert!(matches!(read(&text), Err(ConfigError::Graph(_))), "{iri}");
    }
    for name in ["", "a/b"] {
        let text = format!("data = \"d\"\n[graphs]\n\"{name}\" = \"urn:g:a\"");
        assert!(matches!(read(&text), Err(ConfigError::Name(_))), "{name}");
    }
    for host in ["rdf.example:80", "https://rdf.example", "::1", ""] {
        let text = format!("data = \"d\"\nhosts = [\"{host}\"]");
        assert!(matches!(read(&text), Err(ConfigError::Host(_))), "{host}");
    }
    assert!(read("data = \"d\"\nhosts = [\"rdf.example\", \"[::1]\"]").is_ok());
    for setting in ["query_timeout_seconds = 0", "[inference]\nmax_rounds = 0"] {
        let text = format!("data = \"d\"\n{setting}");
        assert!(matches!(read(&text), Err(ConfigError::Syntax(..))));
    }
}
