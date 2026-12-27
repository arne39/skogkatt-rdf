//! The IRIs that the store writes.

/// Namespace of the terms that neither PROV-O nor PAV offers.
pub const NAMESPACE: &str = "https://w3id.org/skogkatt-rdf#";

/// Type of an object whose changes are recorded in revisions.
pub const REVISIONED_OBJECT: &str = "https://w3id.org/skogkatt-rdf#RevisionedObject";
/// Type of a property that makes its value a part of the subject. Changes to
/// the part belong to the revision of the object.
pub const PART_PROPERTY: &str = "https://w3id.org/skogkatt-rdf#PartProperty";
/// Type of a revision.
pub const REVISION: &str = "https://w3id.org/skogkatt-rdf#Revision";
/// The position of a revision in the history of its object, starting at 1.
pub const REVISION_NUMBER: &str = "https://w3id.org/skogkatt-rdf#revisionNumber";
/// Whether a revision is [`OPEN`] or [`PUBLISHED`].
pub const STATUS: &str = "https://w3id.org/skogkatt-rdf#status";
/// Status of a revision that still changes.
pub const OPEN: &str = "https://w3id.org/skogkatt-rdf#Open";
/// Status of a revision that never changes again.
pub const PUBLISHED: &str = "https://w3id.org/skogkatt-rdf#Published";
/// The first revision that contains a triple.
pub const VALID_FROM: &str = "https://w3id.org/skogkatt-rdf#validFrom";
/// The first revision that no longer contains a triple. It equals
/// [`VALID_FROM`] if a draft took back a triple that others refer to.
pub const VALID_UNTIL: &str = "https://w3id.org/skogkatt-rdf#validUntil";

pub(crate) const REIFIER_PREFIX: &str = "urn:sk:reifier:";
pub(crate) const TRANSACTION_PREFIX: &str = "urn:sk:transaction:";
pub(crate) const NODE_PREFIX: &str = "urn:sk:node:";

pub(crate) const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
pub(crate) const RDF_LANG_STRING: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#langString";
pub(crate) const RDF_DIR_LANG_STRING: &str =
    "http://www.w3.org/1999/02/22-rdf-syntax-ns#dirLangString";
pub(crate) const RDF_REIFIES: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies";
pub(crate) const RDFS_COMMENT: &str = "http://www.w3.org/2000/01/rdf-schema#comment";
pub(crate) const XSD_STRING: &str = "http://www.w3.org/2001/XMLSchema#string";
pub(crate) const XSD_BOOLEAN: &str = "http://www.w3.org/2001/XMLSchema#boolean";
pub(crate) const XSD_DECIMAL: &str = "http://www.w3.org/2001/XMLSchema#decimal";
pub(crate) const XSD_INTEGER: &str = "http://www.w3.org/2001/XMLSchema#integer";
pub(crate) const XSD_DATE_TIME: &str = "http://www.w3.org/2001/XMLSchema#dateTime";

pub(crate) const PROV_ACTIVITY: &str = "http://www.w3.org/ns/prov#Activity";
pub(crate) const PROV_ENTITY: &str = "http://www.w3.org/ns/prov#Entity";
pub(crate) const PROV_ENDED_AT: &str = "http://www.w3.org/ns/prov#endedAtTime";
pub(crate) const PROV_GENERATED_AT: &str = "http://www.w3.org/ns/prov#generatedAtTime";
pub(crate) const PROV_ASSOCIATED_WITH: &str = "http://www.w3.org/ns/prov#wasAssociatedWith";
pub(crate) const PROV_ATTRIBUTED_TO: &str = "http://www.w3.org/ns/prov#wasAttributedTo";
pub(crate) const PROV_GENERATED_BY: &str = "http://www.w3.org/ns/prov#wasGeneratedBy";
pub(crate) const PROV_INVALIDATED_BY: &str = "http://www.w3.org/ns/prov#wasInvalidatedBy";
pub(crate) const PROV_REVISION_OF: &str = "http://www.w3.org/ns/prov#wasRevisionOf";
pub(crate) const PROV_SPECIALIZATION_OF: &str = "http://www.w3.org/ns/prov#specializationOf";
pub(crate) const PAV_HAS_VERSION: &str = "http://purl.org/pav/hasVersion";
pub(crate) const PAV_PREVIOUS_VERSION: &str = "http://purl.org/pav/previousVersion";
pub(crate) const PAV_VERSION: &str = "http://purl.org/pav/version";
