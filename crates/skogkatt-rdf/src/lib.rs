//! Opinionated RDF 1.2 store with object revisions and automatic inference.
//!
//! [`store`] keeps the data on disk and answers SPARQL queries.
//! [`service`] keeps inferences, the report and Turtle files up to date.
//! [`inference`] derives the OWL-RL and SHACL graphs from the explicit data.
//! [`export`] writes one Turtle file per graph and rebuilds a store from them.

pub mod export;
pub mod inference;
pub mod service;
pub mod store;
pub mod turtle;
pub mod vocab;
