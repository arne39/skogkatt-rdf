//! Term ids and the byte form of terms.

use fjall::Slice;
use purrdf::{RdfTextDirection, TermRef, TermValue};
use purrdf_core::dataset_view::{TermGuard, ViewTermId};

use super::{ReadError, StoreError};

const IRI: u8 = 0;
const LITERAL: u8 = 1;
const TRIPLE: u8 = 2;
const HASHED: u8 = 255;

/// Longer encodings are looked up by hash, because fjall limits the key size.
const MAX_PLAIN_KEY: usize = 128;

/// Identifies a term within one store. Ids are never reused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(pub(super) u64);

impl NodeId {
    pub(super) fn from_bytes(bytes: &[u8]) -> Result<Self, ReadError> {
        bytes
            .try_into()
            .map(|bytes| Self(u64::from_be_bytes(bytes)))
            .map_err(|_| ReadError::Corrupt("term id"))
    }
}

impl ViewTermId for NodeId {
    type JoinKeyAtom = u64;

    fn encode(self) -> u64 {
        debug_assert!(self.0 < 1 << 63, "term ids use 63 bits");
        self.0
    }

    fn encode_computed(scratch_index: u32) -> u64 {
        1 << 63 | u64::from(scratch_index)
    }
}

/// Encodes `term`. `id_of` supplies the ids of the terms inside it; the result
/// is `None` if one of them has no id.
///
/// Fails on blank nodes, which have no identity outside their document.
pub(super) fn encode<E: From<StoreError>>(
    term: &TermValue,
    mut id_of: impl FnMut(&TermValue) -> Result<Option<NodeId>, E>,
) -> Result<Option<Vec<u8>>, E> {
    let mut out = Vec::new();
    match term {
        TermValue::Iri(iri) => {
            out.push(IRI);
            out.extend_from_slice(iri.as_bytes());
        }
        TermValue::Blank { label, .. } => {
            return Err(StoreError::BlankNode(label.clone()).into());
        }
        TermValue::Literal {
            lexical_form,
            datatype,
            language,
            direction,
        } => {
            let Some(datatype) = id_of(&TermValue::Iri(datatype.clone()))? else {
                return Ok(None);
            };
            let language = language.as_deref().unwrap_or_default().to_ascii_lowercase();
            let length = u8::try_from(language.len())
                .map_err(|_| StoreError::Invalid(format!("language tag too long: {language}")))?;
            out.push(LITERAL);
            out.extend_from_slice(&datatype.0.to_be_bytes());
            out.push(match direction {
                None => 0,
                Some(RdfTextDirection::Ltr) => 1,
                Some(RdfTextDirection::Rtl) => 2,
            });
            out.push(length);
            out.extend_from_slice(language.as_bytes());
            out.extend_from_slice(lexical_form.as_bytes());
        }
        TermValue::Triple { s, p, o } => {
            out.push(TRIPLE);
            for part in [s, p, o] {
                let Some(id) = id_of(part)? else {
                    return Ok(None);
                };
                out.extend_from_slice(&id.0.to_be_bytes());
            }
        }
    }
    Ok(Some(out))
}

/// The key under which the id of an encoded term is stored.
pub(super) fn lookup_key(encoded: &[u8]) -> Vec<u8> {
    if encoded.len() <= MAX_PLAIN_KEY {
        return encoded.to_vec();
    }
    let mut key = vec![HASHED];
    key.extend_from_slice(blake3::hash(encoded).as_bytes());
    key
}

fn decode(bytes: &[u8]) -> Result<TermRef<'_, NodeId>, ReadError> {
    const CORRUPT: ReadError = ReadError::Corrupt("term");
    let text = |bytes| std::str::from_utf8(bytes).map_err(|_| CORRUPT);
    let (tag, rest) = bytes.split_first().ok_or(CORRUPT)?;
    match *tag {
        IRI => Ok(TermRef::Iri(text(rest)?)),
        LITERAL => {
            let (datatype, rest) = rest.split_at_checked(8).ok_or(CORRUPT)?;
            let [direction, length, rest @ ..] = rest else {
                return Err(CORRUPT);
            };
            let (language, lexical) = rest.split_at_checked(usize::from(*length)).ok_or(CORRUPT)?;
            Ok(TermRef::Literal {
                lexical: text(lexical)?,
                datatype: NodeId::from_bytes(datatype)?,
                language: (!language.is_empty()).then(|| text(language)).transpose()?,
                direction: match direction {
                    0 => None,
                    1 => Some(RdfTextDirection::Ltr),
                    2 => Some(RdfTextDirection::Rtl),
                    _ => return Err(CORRUPT),
                },
            })
        }
        TRIPLE if rest.len() == 24 => Ok(TermRef::Triple {
            s: NodeId::from_bytes(&rest[..8])?,
            p: NodeId::from_bytes(&rest[8..16])?,
            o: NodeId::from_bytes(&rest[16..])?,
        }),
        _ => Err(CORRUPT),
    }
}

/// A stored term that has been read and checked.
#[derive(Debug)]
pub struct StoredTerm(Slice);

impl StoredTerm {
    pub(super) fn new(bytes: Slice) -> Result<Self, ReadError> {
        decode(&bytes)?;
        Ok(Self(bytes))
    }
}

impl TermGuard<NodeId> for StoredTerm {
    fn term(&self) -> TermRef<'_, NodeId> {
        decode(&self.0).expect("checked when the term was read")
    }
}
