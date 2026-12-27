use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use purrdf::{RdfDataset, RdfDatasetBuilder, RdfTextDirection, TermBox, TermValue};
use purrdf_core::{CANON_CORPUS_POLICY, CanonicalizationControl, rdfc12};
use skogkatt_rdf::export::{self, ExportError};
use skogkatt_rdf::store::{PARTS_GRAPH, Store, StoreError};
use skogkatt_rdf::turtle;

const PREFIXES: &str = "
PREFIX ex: <http://example.org/>
PREFIX sk: <https://w3id.org/skogkatt-rdf#>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
";
const PLANT: &str = "urn:g:plant";
const PLACES: &str = "urn:g:places";
const ARNE: &str = "http://example.org/arne";
const P1: &str = "http://example.org/p1";

fn parse(text: &str) -> Arc<RdfDataset> {
    turtle::parse(&format!("{PREFIXES}{text}")).unwrap()
}

/// All rows in a form that does not depend on blank node labels.
fn canonical(data: &RdfDataset) -> String {
    let mut control = CanonicalizationControl::new(CANON_CORPUS_POLICY, None);
    let canonical = rdfc12::try_canonicalize(data, &mut control).unwrap();
    canonical.nquads().to_owned()
}

/// All rows, no matter in which table purrdf keeps them.
fn rows(data: &RdfDataset) -> std::collections::BTreeSet<String> {
    data.quads()
        .chain(data.reifier_quads())
        .chain(data.annotation_quads())
        .map(|quad| {
            let [s, p, o] = [quad.s, quad.p, quad.o].map(|id| turtle::term(&data.term_value(id)));
            format!("{s} {p} {o}")
        })
        .collect()
}

fn replace(store: &Store, graph: &str, text: &str) {
    let mut tx = store.transaction(ARNE, Some("why \"so\"\n")).unwrap();
    tx.replace_graph(graph, &parse(text)).unwrap();
    tx.commit().unwrap();
}

/// Two revisions in two graphs with parts and a removed value.
fn filled(path: &Path) -> Store {
    let store = Store::open(path).unwrap();
    replace(
        &store,
        PLANT,
        "ex:p1 a sk:RevisionedObject ; ex:power 5.5 ; ex:hasPart [ ex:kw 3 ] .
        ex:hasPart a sk:PartProperty . ex:plain ex:note 'x'@de .",
    );
    store.publish(&[P1], ARNE, None).unwrap();
    replace(&store, PLACES, "ex:p1 ex:site ex:hall .");
    let snapshot = store.snapshot().unwrap();
    let data = turtle::write(&snapshot.graph(PLANT).unwrap()).replace(" 5.5", " 7.5");
    drop(snapshot);
    let mut tx = store.transaction(ARNE, None).unwrap();
    // The reifier next to the old value now stands at the new one.
    assert!(matches!(
        tx.replace_graph(PLANT, &turtle::parse(&data).unwrap()),
        Err(StoreError::Managed(_))
    ));
    drop(tx);
    let [s, p] = ["p1", "power"].map(|n| TermValue::Iri(format!("http://example.org/{n}")));
    let value = |text: &str| TermValue::Literal {
        lexical_form: text.to_owned(),
        datatype: "http://www.w3.org/2001/XMLSchema#decimal".to_owned(),
        language: None,
        direction: None,
    };
    let mut tx = store.transaction(ARNE, None).unwrap();
    tx.remove(PLANT, &s, &p, &value("5.5")).unwrap();
    tx.add(PLANT, &s, &p, &value("7.5")).unwrap();
    assert_eq!(tx.commit().unwrap().added, 1);
    store
}

#[test]
fn turtle_is_sorted_and_compact() {
    let text =
        "ex:b ex:p 2, 1 ; a ex:T . ex:a ex:p 'x' ~ ex:r {| ex:by ex:me |} ; ex:q 1.5, true, 1e0 .
        ex:old rdf:reifies <<( ex:a ex:p 'gone' )>> ; ex:by ex:me .";
    let written = turtle::write(&parse(text));
    let body = written.split_once("\n\n").unwrap().1;
    let expected = "<http://example.org/a>
    <http://example.org/p> \"x\" ~ <http://example.org/r> {|
        <http://example.org/by> <http://example.org/me> |} ;
    <http://example.org/q>
        \"1e0\"^^xsd:double,
        1.5,
        true .

<http://example.org/b>
    a <http://example.org/T> ;
    <http://example.org/p>
        1,
        2 .

<http://example.org/old>
    <http://example.org/by> <http://example.org/me> ;
    rdf:reifies <<( <http://example.org/a> <http://example.org/p> \"gone\" )>> .
";
    assert_eq!(body, expected);
}

/// Datasets with awkward terms survive writing and reading.
#[test]
fn turtle_round_trips() {
    let iri = |iri: &str| TermValue::Iri(iri.to_owned());
    let literal = |text: &str, datatype: &str| TermValue::Literal {
        lexical_form: text.to_owned(),
        datatype: format!("http://www.w3.org/2001/XMLSchema#{datatype}"),
        language: None,
        direction: None,
    };
    let tagged = |direction: Option<RdfTextDirection>| TermValue::Literal {
        lexical_form: "a\"b\\c'".to_owned(),
        datatype: if direction.is_none() {
            "http://www.w3.org/1999/02/22-rdf-syntax-ns#langString"
        } else {
            "http://www.w3.org/1999/02/22-rdf-syntax-ns#dirLangString"
        }
        .to_owned(),
        language: Some("de-ch".to_owned()),
        direction,
    };
    let subjects = [
        iri("http://example.org/a"),
        iri("http://example.org/ü/%20?q=1#x"),
        iri("http://www.w3.org/ns/prov#a.b"),
        iri("http://www.w3.org/ns/prov#"),
        iri("http://www.w3.org/ns/prov#Agent"),
        iri("urn:x:-1"),
    ];
    let predicates = [
        iri("http://www.w3.org/1999/02/22-rdf-syntax-ns#type"),
        iri("http://example.org/p"),
        iri("http://www.w3.org/ns/prov#used"),
    ];
    let mut objects = vec![
        literal("", "string"),
        literal("line\nbreak\r\ttab \u{1}\u{7f}\u{85} 😀 \u{feff}", "string"),
        literal("5", "integer"),
        literal("-05", "integer"),
        literal("+5", "integer"),
        literal("five", "integer"),
        literal("5.", "decimal"),
        literal(".5", "decimal"),
        literal("-5.50", "decimal"),
        literal("5", "decimal"),
        literal("1e0", "double"),
        literal("INF", "double"),
        literal("true", "boolean"),
        literal("1", "boolean"),
        literal("2026-01-01", "date"),
        tagged(None),
        tagged(Some(RdfTextDirection::Ltr)),
        tagged(Some(RdfTextDirection::Rtl)),
        iri("http://example.org/a"),
    ];
    let triple = |s: &TermValue, p: &TermValue, o: &TermValue| TermValue::Triple {
        s: TermBox::new(s.clone()),
        p: TermBox::new(p.clone()),
        o: TermBox::new(o.clone()),
    };
    objects.push(triple(&subjects[0], &predicates[1], &objects[1]));
    objects.push(triple(
        &subjects[1],
        &predicates[2],
        objects.last().unwrap(),
    ));

    let mut random = 0x9E37_79B9_7F4A_7C15_u64;
    let mut pick = |n: usize| {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        usize::try_from(random % n as u64).unwrap()
    };
    let mut attached = 0;
    for round in 0..400 {
        let mut builder = RdfDatasetBuilder::new();
        let mut intern = |value: &TermValue| {
            let term = value.to_rdf_term().unwrap();
            builder.intern_owned_term(&term).unwrap()
        };
        let s: Vec<_> = subjects.iter().map(&mut intern).collect();
        let p: Vec<_> = predicates.iter().map(&mut intern).collect();
        let o: Vec<_> = objects.iter().map(&mut intern).collect();
        let mut asserted = Vec::new();
        for _ in 0..=pick(12) {
            let row = (s[pick(s.len())], p[pick(p.len())], o[pick(o.len())]);
            builder.push_quad(row.0, row.1, row.2, None).unwrap();
            asserted.push(row);
        }
        for _ in 0..pick(5) {
            // Some reify triples that are not asserted, or each other's.
            let row = if pick(3) == 0 {
                (s[pick(s.len())], p[pick(p.len())], o[pick(o.len())])
            } else {
                asserted[pick(asserted.len())]
            };
            let target = builder.intern_triple(row.0, row.1, row.2).unwrap();
            builder.push_reifier(s[pick(s.len())], target).unwrap();
        }
        let data = builder.freeze().unwrap();
        let text = turtle::write(&data);
        attached += usize::from(text.contains("{|"));
        let again = turtle::parse(&text).unwrap_or_else(|e| panic!("{round}: {e}\n{text}"));
        assert_eq!(rows(&again), rows(&data), "{round}\n{text}");
        assert_eq!(turtle::write(&again), text, "{round}");
    }
    assert!(attached > 20, "{attached}");
}

#[test]
fn blank_nodes_survive_turtle() {
    let data = parse("[] ex:p [ ex:q ( 1 2 ) ] . _:a.b ex:p _:a.b .");
    let text = turtle::write(&data);
    assert_eq!(
        canonical(&turtle::parse(&text).unwrap()),
        canonical(&data),
        "{text}"
    );
}

#[test]
fn a_store_can_be_rebuilt_from_its_files() {
    let dir = tempfile::tempdir().unwrap();
    let store = filled(&dir.path().join("old"));
    let part = "http://example.org/connects";
    store.declare_parts(&[part], ARNE, None).unwrap();
    let files = dir.path().join("files");
    export::write(&store.snapshot().unwrap(), &files).unwrap();
    let text = fs::read_to_string(files.join("urn_g_plant.ttl")).unwrap();
    assert!(text.starts_with("# Graph <urn:g:plant>\n"));
    assert!(text.contains("<http://example.org/power> 7.5 ~ <urn:sk:reifier:"));

    let rebuilt = Store::rebuild(dir.path().join("new"), &files).unwrap();
    let (old, new) = (store.snapshot().unwrap(), rebuilt.snapshot().unwrap());
    let graphs = old.explicit_graphs().unwrap();
    assert_eq!(graphs, [PLACES, PLANT, PARTS_GRAPH, "urn:sk:revisions"]);
    assert_eq!(new.explicit_graphs().unwrap(), graphs);
    for graph in &graphs {
        let (old, new) = (old.graph(graph).unwrap(), new.graph(graph).unwrap());
        assert_eq!(canonical(&new), canonical(&old), "{graph}");
    }
    assert_eq!(new.diff(P1, 1, 2).unwrap(), old.diff(P1, 1, 2).unwrap());

    // The history goes on where it ended.
    rebuilt.publish(&[P1], ARNE, None).unwrap();
    let mut tx = rebuilt.transaction(ARNE, None).unwrap();
    tx.revert(P1, 1).unwrap();
    tx.commit().unwrap();
    let snapshot = rebuilt.snapshot().unwrap();
    assert_eq!(snapshot.revisions(P1).unwrap().len(), 3);
    assert_eq!(snapshot.state(P1, 3).unwrap(), old.state(P1, 1).unwrap());
}

#[test]
fn an_export_only_touches_what_changed() {
    let dir = tempfile::tempdir().unwrap();
    let store = filled(&dir.path().join("store"));
    let files = dir.path().join("files");
    let write = || export::write(&store.snapshot().unwrap(), &files).unwrap();
    let modified = |name: &str| fs::metadata(files.join(name)).unwrap().modified().unwrap();
    write();
    fs::write(files.join("own.ttl"), "mine").unwrap();
    let (plant, places) = (modified("urn_g_plant.ttl"), modified("urn_g_places.ttl"));
    std::thread::sleep(std::time::Duration::from_millis(20));
    replace(&store, "urn:g:other", "ex:a ex:b ex:c .");
    // The names of files must differ even in contrived cases.
    let hash = blake3::hash(b"urn:x:a").to_hex();
    let trap = format!("urn:x/a-{}", &hash[..12]);
    for graph in ["urn:x/a", &trap, "urn:x:a"] {
        replace(&store, graph, "ex:a ex:b ex:e .");
    }
    // The same file name as the graph before, apart from the case.
    replace(&store, "urn:G:other", "ex:a ex:b ex:d .");
    let mut tx = store.transaction(ARNE, None).unwrap();
    tx.load(PLANT, &parse("ex:plain ex:note 'y' .")).unwrap();
    tx.commit().unwrap();
    write();
    assert_ne!(modified("urn_g_plant.ttl"), plant);
    assert_eq!(modified("urn_g_places.ttl"), places);
    let rebuilt = Store::rebuild(dir.path().join("new"), &files).unwrap();
    for graph in ["urn:g:other", "urn:G:other", "urn:x/a", &trap, "urn:x:a"] {
        let snapshot = rebuilt.snapshot().unwrap();
        assert_eq!(snapshot.graph(graph).unwrap().rdf_row_count(), 1);
    }

    let mut tx = store.transaction(ARNE, None).unwrap();
    tx.replace_graph("urn:g:other", &parse("")).unwrap();
    tx.commit().unwrap();
    write();
    let mut names: Vec<_> = fs::read_dir(&files)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.retain(|name| !name.starts_with("urn_x_a"));
    names.sort_unstable();
    let expected = [
        "manifest.json",
        "own.ttl",
        "urn_G_other.ttl",
        "urn_g_places.ttl",
        "urn_g_plant.ttl",
        "urn_sk_revisions.ttl",
    ];
    assert_eq!(names, expected);
    Store::rebuild(dir.path().join("newer"), &files).unwrap();
}

#[test]
fn a_rebuild_refuses_other_files() {
    let dir = tempfile::tempdir().unwrap();
    let store = filled(&dir.path().join("store"));
    let files = dir.path().join("files");
    export::write(&store.snapshot().unwrap(), &files).unwrap();
    let rebuild = |name: &str| Store::rebuild(dir.path().join(name), &files).err();
    drop(store);
    assert!(matches!(rebuild("store"), Some(ExportError::NotEmpty)));

    let path = files.join("urn_g_plant.ttl");
    let original = fs::read_to_string(&path).unwrap();
    let mut changed = original.clone();
    writeln!(changed, "<urn:a> <urn:b> <urn:c> .").unwrap();
    fs::write(&path, changed).unwrap();
    assert!(matches!(rebuild("a"), Some(ExportError::Mismatch(_))));
    fs::remove_file(&path).unwrap();
    assert!(matches!(rebuild("a"), Some(ExportError::File { .. })));
    fs::write(&path, original).unwrap();
    let manifest = files.join(export::MANIFEST);
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, text.replace("urn_g_plant", "../urn_g_plant")).unwrap();
    assert!(matches!(rebuild("a"), Some(ExportError::Manifest(_))));

    // Files of another version or with a damaged manifest are not overwritten.
    let other = filled(&dir.path().join("other"));
    for bad in [
        text.replace("\"format\": 2", "\"format\": 1"),
        "{".to_owned(),
    ] {
        assert_ne!(bad, text);
        fs::write(&manifest, bad).unwrap();
        let result = export::write(&other.snapshot().unwrap(), &files);
        assert!(matches!(result, Err(ExportError::Manifest(_))));
        assert!(path.exists());
    }
    fs::write(&manifest, text).unwrap();
    assert!(rebuild("a").is_none());
}
