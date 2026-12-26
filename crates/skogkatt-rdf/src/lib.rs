//! Opinionated RDF 1.2 store with object revisions and automatic inference.
//!
//! So far this crate holds only the inference step: [`inference::infer`]
//! derives the OWL-RL and SHACL graphs from the explicit data.

pub mod inference;
