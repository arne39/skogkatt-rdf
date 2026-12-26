//! Opinionated RDF 1.2 store with object revisions and automatic inference.
//!
//! [`store`] keeps the data on disk and answers SPARQL queries.
//! [`inference`] derives the OWL-RL and SHACL graphs from the explicit data.

pub mod inference;
pub mod store;
pub mod vocab;
