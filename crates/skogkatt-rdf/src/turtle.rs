//! Reading Turtle, and writing it so that changes make small diffs.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::Arc;

use purrdf::{QuadIds, RdfDataset, RdfTextDirection, TermId, TermRef, TermValue, parse_dataset};

use crate::vocab;

/// The prefixes of every written document. They do not depend on the content,
/// so a new term never changes the rest of a file.
const PREFIXES: [(&str, &str); 8] = [
    ("owl", "http://www.w3.org/2002/07/owl#"),
    ("pav", "http://purl.org/pav/"),
    ("prov", "http://www.w3.org/ns/prov#"),
    ("rdf", "http://www.w3.org/1999/02/22-rdf-syntax-ns#"),
    ("rdfs", "http://www.w3.org/2000/01/rdf-schema#"),
    ("sh", "http://www.w3.org/ns/shacl#"),
    ("sk", vocab::NAMESPACE),
    ("xsd", "http://www.w3.org/2001/XMLSchema#"),
];

/// Text that is not valid Turtle.
#[derive(Debug, Clone, thiserror::Error)]
#[error("Turtle: {0}")]
pub struct TurtleError(String);

/// How deep triples may be nested in a document. purrdf reads them recursively,
/// so without a limit a small document could exhaust the stack.
const NESTING: usize = 64;

/// Reads a Turtle document.
///
/// # Errors
///
/// Fails if `text` is not valid Turtle, has relative IRIs without a base, or
/// nests triples more than 64 levels deep.
pub fn parse(text: &str) -> Result<Arc<RdfDataset>, TurtleError> {
    if nesting(text.as_bytes()) > NESTING {
        let message = format!("triples are nested more than {NESTING} levels deep");
        return Err(TurtleError(message));
    }
    parse_dataset(text.as_bytes(), "text/turtle", None)
        .map_err(|error| TurtleError(error.to_string()))
}

/// The deepest nesting of `<<` in a Turtle document.
fn nesting(mut text: &[u8]) -> usize {
    let (mut depth, mut deepest) = (0_usize, 0);
    let after = |text: &[u8], end: u8| text.iter().position(|byte| *byte == end).map(|at| at + 1);
    while let Some(first) = text.first() {
        let length = match first {
            b'<' if text.starts_with(b"<<") => {
                depth += 1;
                deepest = deepest.max(depth);
                Some(2)
            }
            b'>' if text.starts_with(b">>") => {
                depth = depth.saturating_sub(1);
                Some(2)
            }
            b'<' => after(text, b'>'),
            b'#' => after(text, b'\n'),
            b'"' | b'\'' => Some(string_length(text)),
            b'\\' => Some(2),
            _ => Some(1),
        };
        text = length.and_then(|length| text.get(length..)).unwrap_or(&[]);
    }
    deepest
}

/// The length of the string at the start of `text`, with its quotes.
fn string_length(text: &[u8]) -> usize {
    let quote = text[0];
    let long = [quote; 3];
    let end = if text.starts_with(&long) {
        &long[..]
    } else {
        &long[..1]
    };
    let mut at = end.len();
    while at < text.len() && !text[at..].starts_with(end) {
        at += if text[at] == b'\\' { 2 } else { 1 };
    }
    at + end.len()
}

/// Writes the default graph of `data` as Turtle.
///
/// Subjects, properties and values are sorted, and every value has its own
/// line. A reifier stands next to its triple if the triple is asserted. The
/// order of blank nodes follows their labels.
#[must_use]
pub fn write(data: &RdfDataset) -> String {
    Writer::new(data).write()
}

/// Writes one term in Turtle syntax, without prefixes.
#[must_use]
pub fn term(value: &TermValue) -> String {
    match value {
        TermValue::Iri(iri) => full_iri(iri),
        TermValue::Blank { label, .. } => format!("_:{label}"),
        TermValue::Literal {
            lexical_form,
            datatype,
            language,
            direction,
        } => literal(
            lexical_form,
            datatype,
            language.as_deref(),
            *direction,
            full_iri,
        ),
        TermValue::Triple { s, p, o } => {
            format!("<<( {} {} {} )>>", term(s), term(p), term(o))
        }
    }
}

struct Writer<'a> {
    data: &'a RdfDataset,
    /// The text of every term that occurred, in order of the term ids.
    texts: Vec<Option<Arc<str>>>,
    /// All triples by subject, without the reifiers that stand at a triple.
    subjects: HashMap<TermId, Vec<(TermId, TermId)>>,
    /// The reifiers that stand at the triple.
    attached: HashMap<(TermId, TermId, TermId), Vec<TermId>>,
}

impl<'a> Writer<'a> {
    fn new(data: &'a RdfDataset) -> Self {
        let mut subjects: HashMap<TermId, Vec<_>> = HashMap::new();
        for QuadIds { s, p, o, .. } in data
            .quads()
            .chain(data.annotation_quads())
            .filter(|quad| quad.g.is_none())
        {
            subjects.entry(s).or_default().push((p, o));
        }
        for values in subjects.values_mut() {
            values.sort_unstable();
        }
        let asserted = |s: TermId, p, o| {
            subjects
                .get(&s)
                .is_some_and(|values| values.binary_search(&(p, o)).is_ok())
        };
        let mut targets: HashMap<TermId, Vec<QuadIds<TermId>>> = HashMap::new();
        for quad in data.reifier_quads().filter(|quad| quad.g.is_none()) {
            targets.entry(quad.s).or_default().push(quad);
        }
        // Subjects that need an entry of their own, because one of their
        // triples has a reifier itself.
        let reified: HashSet<TermId> = targets
            .values()
            .flatten()
            .filter_map(|quad| match data.resolve(quad.o) {
                TermRef::Triple { s, .. } => Some(s),
                _ => None,
            })
            .collect();
        let mut attached: HashMap<_, Vec<_>> = HashMap::new();
        let mut separate = Vec::new();
        for (reifier, quads) in targets {
            if let [quad] = quads[..]
                && let TermRef::Triple { s, p, o } = data.resolve(quad.o)
                && !reified.contains(&reifier)
                && asserted(s, p, o)
            {
                attached.entry((s, p, o)).or_default().push(reifier);
            } else {
                separate.extend(quads);
            }
        }
        for quad in separate {
            subjects.entry(quad.s).or_default().push((quad.p, quad.o));
        }
        Self {
            data,
            texts: vec![None; data.term_count()],
            subjects,
            attached,
        }
    }

    fn write(mut self) -> String {
        let mut out = String::new();
        for (prefix, namespace) in PREFIXES {
            let _ = writeln!(out, "@prefix {prefix}: <{namespace}> .");
        }
        let inline: HashSet<TermId> = self.attached.values().flatten().copied().collect();
        let mut subjects: Vec<(Arc<str>, TermId)> = self
            .subjects
            .keys()
            .copied()
            .filter(|subject| !inline.contains(subject))
            .collect::<Vec<_>>()
            .into_iter()
            .map(|subject| (self.text(subject), subject))
            .collect();
        subjects.sort_unstable();
        for (text, subject) in subjects {
            let _ = write!(out, "\n{text}");
            self.properties(subject, 1, &mut out);
            out.push_str(" .\n");
        }
        out
    }

    /// Writes the properties of `subject`, sorted, one value per line.
    fn properties(&mut self, subject: TermId, depth: usize, out: &mut String) {
        let mut properties: BTreeMap<(bool, Arc<str>), Vec<_>> = BTreeMap::new();
        for (p, o) in self.subjects.remove(&subject).unwrap_or_default() {
            let name = match self.data.resolve(p) {
                TermRef::Iri(vocab::RDF_TYPE) => (false, "a".into()),
                _ => (true, self.text(p)),
            };
            let value = (self.text(o), p, o);
            properties.entry(name).or_default().push(value);
        }
        let indent = "    ".repeat(depth);
        for (index, ((_, name), mut values)) in properties.into_iter().enumerate() {
            values.sort_unstable();
            values.dedup();
            out.push_str(if index == 0 { "\n" } else { " ;\n" });
            let _ = write!(out, "{indent}{name}");
            let several = values.len() > 1;
            for (index, (text, p, o)) in values.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                if several {
                    let _ = write!(out, "\n{indent}    {text}");
                } else {
                    let _ = write!(out, " {text}");
                }
                self.reifiers((subject, p, o), depth + 1 + usize::from(several), out);
            }
        }
    }

    fn reifiers(&mut self, triple: (TermId, TermId, TermId), depth: usize, out: &mut String) {
        let mut reifiers: Vec<_> = self
            .attached
            .remove(&triple)
            .unwrap_or_default()
            .into_iter()
            .map(|reifier| (self.text(reifier), reifier))
            .collect();
        reifiers.sort_unstable();
        for (text, reifier) in reifiers {
            let _ = write!(out, " ~ {text}");
            if self.subjects.contains_key(&reifier) {
                out.push_str(" {|");
                self.properties(reifier, depth, out);
                out.push_str(" |}");
            }
        }
    }

    fn text(&mut self, id: TermId) -> Arc<str> {
        if let Some(text) = &self.texts[id.index()] {
            return text.clone();
        }
        let text: Arc<str> = match self.data.resolve(id) {
            TermRef::Iri(iri) => short_iri(iri).into(),
            TermRef::Blank { label, scope } => {
                format!("_:b{}x{}", scope.ordinal(), hex(label)).into()
            }
            TermRef::Literal {
                lexical,
                datatype,
                language,
                direction,
            } => {
                let datatype = match self.data.resolve(datatype) {
                    TermRef::Iri(iri) => iri,
                    _ => unreachable!("a datatype is an IRI"),
                };
                literal(lexical, datatype, language, direction, short_iri).into()
            }
            TermRef::Triple { s, p, o } => {
                format!("<<( {} {} {} )>>", self.text(s), self.text(p), self.text(o)).into()
            }
        };
        self.texts[id.index()] = Some(text.clone());
        text
    }
}

/// Blank node labels may contain characters that Turtle does not allow.
fn hex(label: &str) -> String {
    label.bytes().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}

fn short_iri(iri: &str) -> String {
    for (prefix, namespace) in PREFIXES {
        if let Some(local) = iri.strip_prefix(namespace)
            && local.starts_with(|c: char| c.is_ascii_alphabetic())
            && local
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return format!("{prefix}:{local}");
        }
    }
    full_iri(iri)
}

fn full_iri(iri: &str) -> String {
    let mut out = String::with_capacity(iri.len() + 2);
    out.push('<');
    for c in iri.chars() {
        if c <= ' ' || "<>\"{}|^`\\".contains(c) {
            let _ = write!(out, "\\u{:04X}", u32::from(c));
        } else {
            out.push(c);
        }
    }
    out.push('>');
    out
}

fn literal(
    text: &str,
    datatype: &str,
    language: Option<&str>,
    direction: Option<RdfTextDirection>,
    iri: fn(&str) -> String,
) -> String {
    if language.is_none() && is_plain(text, datatype) {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04X}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    if let Some(language) = language {
        let _ = write!(out, "@{language}");
        match direction {
            Some(RdfTextDirection::Ltr) => out.push_str("--ltr"),
            Some(RdfTextDirection::Rtl) => out.push_str("--rtl"),
            None => {}
        }
    } else if datatype != vocab::XSD_STRING {
        let _ = write!(out, "^^{}", iri(datatype));
    }
    out
}

/// Whether Turtle reads the bare `text` as a literal of this type.
fn is_plain(text: &str, datatype: &str) -> bool {
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    match datatype {
        vocab::XSD_BOOLEAN => text == "true" || text == "false",
        vocab::XSD_INTEGER => digits(unsigned),
        vocab::XSD_DECIMAL => unsigned.split_once('.').is_some_and(|(whole, fraction)| {
            digits(fraction) && (whole.is_empty() || digits(whole))
        }),
        _ => false,
    }
}
