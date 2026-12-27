//! HTTP endpoints for a [`Service`].
//!
//! | Request | Purpose |
//! | --- | --- |
//! | `GET` or `POST /sparql` | SPARQL queries, read-only |
//! | `POST /graphs/{name}/changes` | add and remove triples in one transaction |
//! | `PUT /graphs/{name}/object?iri=…` | replace what a graph says about an object |
//! | `POST /publish` | publish the open revisions of some objects together |
//! | `GET /inference` | the state of the inferences, with violations |
//! | `POST /inference` | compute the inferences now |
//!
//! Every change needs the parameter `author` with an IRI and accepts `reason`.
//! The server trusts both: it belongs behind an application that knows its
//! users.

pub mod config;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, Path, Query, RawQuery, Request, State};
use axum::http::uri::Authority;
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post, put};
use axum::{Json, Router};
use purrdf::sparql::protocol::{
    ProtocolError, ProtocolRequest, ResultKind, format_media_type, negotiate,
};
use purrdf::sparql::{ResultProvenance, SparqlResultsFormat, serialize};
use purrdf::{RdfDataset, SerializeGraph, SparqlResult, serialize_dataset};
use serde::Deserialize;
use serde_json::json;
use skogkatt_rdf::service::{Service, ServiceError};
use skogkatt_rdf::store::{StoreError, Summary, Transaction};
use skogkatt_rdf::turtle;

pub use config::Config;

/// The largest request body.
const BODY_BYTES: usize = 64 << 20;

struct App {
    service: Arc<Service>,
    graphs: BTreeMap<String, String>,
    /// `None` if every name is allowed.
    hosts: Option<Vec<String>>,
    query_timeout: Duration,
}

/// The endpoints for `service`, as `config` describes them.
pub fn router(service: Arc<Service>, config: &Config) -> Router {
    let mut hosts = config.hosts.clone();
    if config.listen.ip().is_loopback() {
        hosts.extend(["localhost", "127.0.0.1", "[::1]"].map(String::from));
    }
    let app = Arc::new(App {
        service,
        graphs: config.graphs.clone(),
        hosts: (!hosts.is_empty()).then_some(hosts),
        query_timeout: Duration::from_secs(config.query_timeout_seconds),
    });
    Router::new()
        .route("/sparql", any(sparql))
        .route("/graphs/{name}/changes", post(changes))
        .route("/graphs/{name}/object", put(object))
        .route("/publish", post(publish))
        .route("/inference", get(status).post(infer))
        .layer(DefaultBodyLimit::max(BODY_BYTES))
        .layer(middleware::from_fn_with_state(app.clone(), refuse_websites))
        .with_state(app)
}

/// A refused or failed request.
struct Failure(StatusCode, String);

impl Failure {
    fn bad(message: impl ToString) -> Self {
        Self(StatusCode::BAD_REQUEST, message.to_string())
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        if self.0.is_server_error() {
            eprintln!("{}: {}", self.0, self.1);
        }
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

impl From<StoreError> for Failure {
    fn from(error: StoreError) -> Self {
        let status = match error {
            StoreError::BlankNode(_) | StoreError::Invalid(_) | StoreError::Query(_) => {
                StatusCode::BAD_REQUEST
            }
            StoreError::Managed(_) => StatusCode::FORBIDDEN,
            StoreError::NoRevision { .. } => StatusCode::NOT_FOUND,
            StoreError::SharedPart { .. } | StoreError::NothingToPublish(_) => StatusCode::CONFLICT,
            StoreError::Timeout => StatusCode::SERVICE_UNAVAILABLE,
            StoreError::Read(_) | StoreError::Format(_) | StoreError::Locked(_) => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
        };
        Self(status, error.to_string())
    }
}

impl From<ServiceError> for Failure {
    fn from(error: ServiceError) -> Self {
        match error {
            ServiceError::Store(error) => error.into(),
            error => Self(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
        }
    }
}

impl From<ProtocolError> for Failure {
    fn from(error: ProtocolError) -> Self {
        let status = match error {
            ProtocolError::UnsupportedMethod { .. } => StatusCode::METHOD_NOT_ALLOWED,
            ProtocolError::MissingContentType | ProtocolError::UnsupportedContentType { .. } => {
                StatusCode::UNSUPPORTED_MEDIA_TYPE
            }
            _ => StatusCode::BAD_REQUEST,
        };
        Self(status, error.to_string())
    }
}

impl From<QueryRejection> for Failure {
    fn from(rejection: QueryRejection) -> Self {
        Self(rejection.status(), rejection.body_text())
    }
}

impl From<JsonRejection> for Failure {
    fn from(rejection: JsonRejection) -> Self {
        Self(rejection.status(), rejection.body_text())
    }
}

type Parameters<T> = Result<Query<T>, QueryRejection>;
type Document<T> = Result<Json<T>, JsonRejection>;
type Answer<T = Response> = Result<T, Failure>;

/// Keeps websites in a browser on the same machine from using the server: they
/// may not send requests from their own origin, and a name of theirs that
/// points to this machine is not accepted.
async fn refuse_websites(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    match check_origin(&app, &request) {
        Ok(()) => next.run(request).await,
        Err(failure) => failure.into_response(),
    }
}

fn check_origin(app: &App, request: &Request) -> Answer<()> {
    let refused = |message: String| Err(Failure(StatusCode::FORBIDDEN, message));
    let text = |name| match request.headers().get(name) {
        Some(value) => value.to_str().map(Some).map_err(Failure::bad),
        None => Ok(None),
    };
    let authority = request.uri().authority().map(Authority::as_str);
    let host = text(header::HOST)?.or(authority).unwrap_or_default();
    if let Some(hosts) = &app.hosts {
        let name = host.parse::<Authority>().ok();
        let name = name.as_ref().map_or("", Authority::host);
        if !hosts.iter().any(|known| known.eq_ignore_ascii_case(name)) {
            return refused(format!("this server does not answer for the host {host:?}"));
        }
    }
    if let Some(origin) = text(header::ORIGIN)? {
        let authority = origin.split_once("://").map(|(_, authority)| authority);
        if !authority.is_some_and(|authority| authority.eq_ignore_ascii_case(host)) {
            return refused("requests from other websites are refused".to_owned());
        }
    }
    Ok(())
}

/// Runs work that reads or writes the store outside the async threads.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Answer<T> + Send + 'static,
) -> Answer<T> {
    let result = tokio::task::spawn_blocking(work).await;
    result.unwrap_or_else(|_| {
        let message = "the request failed unexpectedly".to_owned();
        Err(Failure(StatusCode::INTERNAL_SERVER_ERROR, message))
    })
}

async fn sparql(
    State(app): State<Arc<App>>,
    method: Method,
    headers: HeaderMap,
    RawQuery(parameters): RawQuery,
    body: Bytes,
) -> Answer {
    let text = |name| headers.get(name).and_then(|value| value.to_str().ok());
    let request = ProtocolRequest::parse(
        method.as_str(),
        text(header::CONTENT_TYPE),
        parameters.as_deref(),
        &body,
    )?;
    let Some(kind) = request.result_kind()? else {
        let message = "this endpoint is read-only".to_owned();
        return Err(Failure(StatusCode::FORBIDDEN, message));
    };
    let not_acceptable = || {
        let message = "none of the accepted formats is available".to_owned();
        Failure(StatusCode::NOT_ACCEPTABLE, message)
    };
    let accepts: Vec<&str> = headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .collect();
    let accept = (!accepts.is_empty()).then(|| accepts.join(","));
    let token = negotiate(accept.as_deref(), kind).ok_or_else(not_acceptable)?;
    let media_type = format_media_type(token).ok_or_else(not_acceptable)?;
    let query = request.effective_text()?;
    let body = blocking(move || {
        let snapshot = app.service.store().snapshot()?;
        let result = snapshot.query_within(&query, app.query_timeout)?;
        encode(&result, kind, token, media_type)
    })
    .await?;
    Ok(([(header::CONTENT_TYPE, media_type)], body).into_response())
}

fn encode(
    result: &SparqlResult,
    kind: ResultKind,
    token: &str,
    media_type: &str,
) -> Answer<Vec<u8>> {
    let failed = |error: &dyn std::fmt::Display| {
        Failure(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
    };
    match result {
        SparqlResult::Graph(graph) => {
            debug_assert_eq!(kind, ResultKind::Graph);
            serialize_dataset(&**graph, media_type, SerializeGraph::Dataset)
                .map_err(|error| failed(&error))
        }
        _ => {
            let format = SparqlResultsFormat::from_name(token)
                .ok_or_else(|| failed(&"unknown result format"))?;
            serialize(result, format, &ResultProvenance::default(), None)
                .map(|outcome| outcome.bytes)
                .map_err(|error| failed(&error))
        }
    }
}

/// Who makes a change, and why.
#[derive(Deserialize)]
struct By {
    author: String,
    reason: Option<String>,
}

/// Changes one graph in one transaction.
async fn change(
    app: Arc<App>,
    name: String,
    by: By,
    work: impl FnOnce(&mut Transaction<'_>, &str) -> Answer<()> + Send + 'static,
) -> Answer {
    let Some(graph) = app.graphs.get(&name).cloned() else {
        let message = format!("there is no graph with the name {name:?}");
        return Err(Failure(StatusCode::NOT_FOUND, message));
    };
    let Summary { added, removed } = blocking(move || {
        let store = app.service.store();
        let mut transaction = store.transaction(&by.author, by.reason.as_deref())?;
        work(&mut transaction, &graph)?;
        Ok(transaction.commit()?)
    })
    .await?;
    Ok(Json(json!({ "added": added, "removed": removed })).into_response())
}

fn parse(text: &str) -> Answer<Arc<RdfDataset>> {
    turtle::parse(text).map_err(Failure::bad)
}

/// Triples as Turtle documents.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Changes {
    #[serde(default)]
    remove: String,
    #[serde(default)]
    add: String,
}

async fn changes(
    State(app): State<Arc<App>>,
    Path(name): Path<String>,
    by: Parameters<By>,
    changes: Document<Changes>,
) -> Answer {
    let (Query(by), Json(changes)) = (by?, changes?);
    // Parsing before the transaction keeps other writers from waiting.
    let (remove, add) =
        blocking(move || Ok((parse(&changes.remove)?, parse(&changes.add)?))).await?;
    change(app, name, by, move |transaction, graph| {
        transaction.unload(graph, &remove)?;
        Ok(transaction.load(graph, &add)?)
    })
    .await
}

#[derive(Deserialize)]
struct Object {
    iri: String,
}

async fn object(
    State(app): State<Arc<App>>,
    Path(name): Path<String>,
    by: Parameters<By>,
    object: Parameters<Object>,
    headers: HeaderMap,
    body: Bytes,
) -> Answer {
    let (Query(by), Query(Object { iri })) = (by?, object?);
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .unwrap_or_default();
    if !content_type.trim().eq_ignore_ascii_case("text/turtle") {
        let message = "expected a document of the type text/turtle".to_owned();
        return Err(Failure(StatusCode::UNSUPPORTED_MEDIA_TYPE, message));
    }
    let data = blocking(move || parse(std::str::from_utf8(&body).map_err(Failure::bad)?)).await?;
    change(app, name, by, move |transaction, graph| {
        Ok(transaction.replace_object(graph, &iri, &data)?)
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Objects {
    objects: Vec<String>,
}

async fn publish(
    State(app): State<Arc<App>>,
    by: Parameters<By>,
    objects: Document<Objects>,
) -> Answer {
    let (Query(by), Json(Objects { objects })) = (by?, objects?);
    if objects.is_empty() {
        return Err(Failure::bad("there is nothing to publish"));
    }
    let published = blocking(move || {
        let names: Vec<&str> = objects.iter().map(String::as_str).collect();
        let store = app.service.store();
        store.publish(&names, &by.author, by.reason.as_deref())?;
        Ok(objects)
    })
    .await?;
    Ok(Json(json!({ "published": published })).into_response())
}

async fn status(State(app): State<Arc<App>>) -> Answer {
    let status = blocking(move || Ok(app.service.status()?)).await?;
    Ok(Json(status).into_response())
}

async fn infer(State(app): State<Arc<App>>) -> Answer {
    let status = blocking(move || Ok(app.service.infer_now()?)).await?;
    Ok(Json(status).into_response())
}
