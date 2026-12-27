# Data model and vocabulary

The prefix `sk:` stands for `https://w3id.org/skogkatt-rdf#`.
[vocabulary.ttl](vocabulary.ttl) defines the terms as RDF. Everything else comes
from [PROV-O](https://www.w3.org/TR/prov-o/) and
[PAV](https://pav-ontology.github.io/pav/), which are used as vocabularies and
not loaded as ontologies.

## Terms

| Term | Meaning |
| --- | --- |
| `sk:RevisionedObject` | An object with a history. State the type explicitly; an inferred one has no effect. |
| `sk:PartProperty` | A property whose value is a part of the subject. A part has exactly one object. |
| `sk:Revision` | A version of an object |
| `sk:revisionNumber` | Its position, starting at 1 |
| `sk:status` | `sk:Open` while it changes, `sk:Published` afterwards |
| `sk:validFrom` | On a reifier: the first revision with the triple |
| `sk:validUntil` | On a reifier: the first revision without the triple. If it is missing, the triple is current. |

## Example

The power of a pump was changed from 5.5 to 7.5 in the open revision 2:

```turtle
ex:pump1 a sk:RevisionedObject ;
    ex:power 7.5 ~ <urn:sk:reifier:a3> {|
        sk:validFrom <http://example.org/pump1/r2> ;
        prov:wasGeneratedBy <urn:sk:transaction:t2> |} .

# The old value is described but not asserted.
<urn:sk:reifier:a2> rdf:reifies <<( ex:pump1 ex:power 5.5 )>> ;
    sk:validFrom <http://example.org/pump1/r1> ;
    sk:validUntil <http://example.org/pump1/r2> ;
    prov:wasGeneratedBy <urn:sk:transaction:t1> ;
    prov:wasInvalidatedBy <urn:sk:transaction:t2> .
```

These triples are in the graph of the data. Revisions and transactions are in
`urn:sk:revisions`:

```turtle
<http://example.org/pump1/r2> a sk:Revision, prov:Entity ;
    prov:specializationOf ex:pump1 ;
    prov:wasRevisionOf <http://example.org/pump1/r1> ;
    pav:previousVersion <http://example.org/pump1/r1> ;
    sk:revisionNumber 2 ;
    sk:status sk:Open .

<urn:sk:transaction:t2> a prov:Activity ;
    prov:wasAssociatedWith ex:arne ;
    prov:endedAtTime "2026-12-27T10:00:00Z"^^xsd:dateTime ;
    rdfs:comment "measured" .
```

Publishing adds `pav:version`, `prov:generatedAtTime`, `prov:wasAttributedTo` and
`prov:wasGeneratedBy` to the revision.

Another triple can have a reifier as its value, for example
`ex:note1 ex:about <urn:sk:reifier:a3>`. Such a reifier stays when its triple is
removed, even if the triple was never published. A mention inside a triple term
does not have this effect. Reifiers and literals are never parts of an object.

Only the store writes `sk:validFrom`, `sk:validUntil`, `sk:revisionNumber`,
`sk:status` and triples about `urn:sk:reifier:` and `urn:sk:transaction:`. It
refuses them in your data.

## Graphs

| Graph | Content | Written by |
| --- | --- | --- |
| Any other IRI | Data with its reifiers | You |
| `urn:sk:revisions` | Revisions and transactions | The store |
| `urn:sk:parts` | Part properties from ontology files | The store |
| `urn:inferred:owl` | Conclusions of OWL-RL | The store |
| `urn:inferred:shacl` | Conclusions of the SHACL rules | The store |

Without `GRAPH`, a query sees all graphs except the inferred ones. Do not use
`FROM` when a query needs reifiers: purrdf 5.1.3
[leaves them out](https://github.com/Blackcat-Informatics/purrdf/issues/2114)
without an error.

## Queries

The state of an object in revision 1:

```sparql
SELECT ?p ?o {
  ?r rdf:reifies <<( ex:pump1 ?p ?o )>> ;
     sk:validFrom/sk:revisionNumber ?from .
  OPTIONAL { ?r sk:validUntil/sk:revisionNumber ?until }
  FILTER(?from <= 1 && (!BOUND(?until) || ?until > 1))
}
```

Rules see the current state, drafts included. A SPARQL rule can ask for the last
published value instead:

```sparql
?r rdf:reifies <<( $this ex:power ?value )>> ;
   sk:validFrom/sk:status sk:Published .
FILTER NOT EXISTS { ?r sk:validUntil/sk:status sk:Published }
```

## Blank nodes

Blank nodes in a document become IRIs starting with `urn:sk:node:`. They depend
on the graph and on everything the document says about the connected blank nodes.
Reading the same document again gives the same IRIs; a changed description gives
new ones.
