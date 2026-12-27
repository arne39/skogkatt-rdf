//! The configuration file.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::num::{NonZeroU64, NonZeroUsize};
use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::http::uri::Authority;
use serde::Deserialize;
use skogkatt_rdf::service::{self, Timing};
use skogkatt_rdf::store::{INFERRED_PREFIX, MANAGED_PREFIX};

/// Why a configuration cannot be used.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The file could not be read.
    #[error("{0}: {1}")]
    Read(PathBuf, std::io::Error),
    /// The file is not valid.
    #[error("{0}: {1}")]
    Syntax(PathBuf, Box<toml::de::Error>),
    /// A graph has an unsuitable IRI.
    #[error("the graph {0} needs an absolute IRI outside {INFERRED_PREFIX} and {MANAGED_PREFIX}")]
    Graph(String),
    /// A graph has a name that no URL can contain as one step.
    #[error("the graph name {0:?} must not be empty or contain a slash")]
    Name(String),
    /// An entry of `hosts` is more or less than a name.
    #[error("{0:?} in hosts is not a plain host name without scheme and port")]
    Host(String),
}

/// The content of the configuration file. Relative paths start at the
/// directory of the file.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The directory of the store.
    pub data: PathBuf,
    /// The address to listen on. The server does not check who is asking, so
    /// think twice before opening it to a network.
    #[serde(default = "default_listen")]
    pub listen: SocketAddr,
    /// Names, without port, under which other machines or a proxy reach the
    /// server. Websites with these names may use it. On a loopback address,
    /// `localhost` and the loopback addresses always work.
    #[serde(default)]
    pub hosts: Vec<String>,
    /// After how many seconds a query is stopped.
    #[serde(default = "default_query_timeout")]
    pub query_timeout_seconds: NonZeroU64,
    /// The name in the URL and the IRI of every graph that can be changed.
    #[serde(default)]
    pub graphs: BTreeMap<String, String>,
    /// Rules and when to apply them.
    #[serde(default)]
    pub inference: Inference,
    /// The Turtle files.
    pub export: Option<Export>,
}

/// Rules and when to apply them.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Inference {
    /// Files with ontologies.
    pub ontology_files: Vec<PathBuf>,
    /// Files with SHACL shapes and rules.
    pub shapes_files: Vec<PathBuf>,
    /// IRIs of graphs with SHACL shapes and rules.
    pub shapes_graphs: Vec<String>,
    /// Whether to compute only on request.
    pub manual: bool,
    /// Seconds without a change before a computation starts.
    pub quiet_seconds: Option<u64>,
    /// Seconds after which it starts even if changes keep coming.
    pub max_wait_seconds: Option<u64>,
    /// Rounds after which the reasoners give up.
    pub max_rounds: Option<NonZeroUsize>,
}

/// The Turtle files.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Export {
    /// Where to write them.
    pub directory: PathBuf,
    /// Seconds without a change before they are written.
    pub quiet_seconds: Option<u64>,
    /// Seconds after which they are written even if changes keep coming.
    pub max_wait_seconds: Option<u64>,
}

fn default_listen() -> SocketAddr {
    ([127, 0, 0, 1], 7878).into()
}

fn default_query_timeout() -> NonZeroU64 {
    const { NonZeroU64::new(60).unwrap() }
}

fn timing(quiet: Option<u64>, max_wait: Option<u64>) -> Timing {
    let default = Timing::default();
    Timing {
        quiet: quiet.map_or(default.quiet, Duration::from_secs),
        max_wait: max_wait.map_or(default.max_wait, Duration::from_secs),
    }
}

impl Config {
    /// Reads a configuration file.
    ///
    /// # Errors
    ///
    /// Fails if the file cannot be read or is not valid.
    pub fn read(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| ConfigError::Read(path.to_owned(), error))?;
        let mut config: Self = toml::from_str(&text)
            .map_err(|error| ConfigError::Syntax(path.to_owned(), Box::new(error)))?;
        let base = path.parent().unwrap_or(Path::new(""));
        let files = config.inference.ontology_files.iter_mut();
        let files = files.chain(&mut config.inference.shapes_files);
        let export = config.export.iter_mut().map(|export| &mut export.directory);
        for path in files.chain(export).chain([&mut config.data]) {
            *path = base.join(&*path);
        }
        config.check()?;
        Ok(config)
    }

    /// Checks the graphs and hosts.
    ///
    /// # Errors
    ///
    /// Fails if a graph cannot be written or a host can never match.
    pub fn check(&self) -> Result<(), ConfigError> {
        for host in &self.hosts {
            let authority = host.parse::<Authority>();
            if !authority.is_ok_and(|authority| authority.host() == host) {
                return Err(ConfigError::Host(host.clone()));
            }
        }
        for (name, iri) in &self.graphs {
            if name.is_empty() || name.contains('/') {
                return Err(ConfigError::Name(name.clone()));
            }
            let managed = iri.starts_with(INFERRED_PREFIX) || iri.starts_with(MANAGED_PREFIX);
            if managed || purrdf::iri::is_absolute(iri).ok() != Some(true) {
                return Err(ConfigError::Graph(name.clone()));
            }
        }
        Ok(())
    }

    /// The part that concerns the background work.
    #[must_use]
    pub fn service(&self) -> service::Config {
        let Inference {
            ontology_files,
            shapes_files,
            shapes_graphs,
            manual,
            quiet_seconds,
            max_wait_seconds,
            max_rounds,
        } = self.inference.clone();
        let mut config = service::Config {
            ontology_files,
            shapes_files,
            shapes_graphs,
            inference: (!manual).then(|| timing(quiet_seconds, max_wait_seconds)),
            ..service::Config::default()
        };
        if let Some(rounds) = max_rounds {
            config.inference_options.max_rounds = rounds.get();
        }
        if let Some(export) = &self.export {
            config.export_directory = Some(export.directory.clone());
            config.export = Some(timing(export.quiet_seconds, export.max_wait_seconds));
        }
        config
    }
}
