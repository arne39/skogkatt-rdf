//! Random changes, compared with a simple model of the rules.

use purrdf::TermValue;
use skogkatt_rdf::store::{Store, StoreError};
use skogkatt_rdf::turtle;
use std::collections::{BTreeMap, BTreeSet};

const G: [&str; 2] = ["urn:g:a", "urn:g:b"];
const ONT: &str = "urn:g:ont";
const PG: &str = "urn:sk:parts";
const A: &str = "http://example.org/arne";
const TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
const REV: &str = "https://w3id.org/skogkatt-rdf#RevisionedObject";
const PART: &str = "https://w3id.org/skogkatt-rdf#PartProperty";
type T = (String, String, String, String); // g s p o
type S = BTreeSet<T>;
fn n(x: &str) -> String {
    format!("http://example.org/{x}")
}
fn iri(x: &str) -> TermValue {
    TermValue::Iri(x.to_owned())
}
fn typed(m: &S, x: &str) -> bool {
    m.iter().any(|t| t.1 == x && t.2 == TYPE && t.3 == REV)
}
fn props(m: &S) -> BTreeSet<String> {
    m.iter()
        .filter(|t| t.2 == TYPE && t.3 == PART)
        .map(|t| t.1.clone())
        .collect()
}
/// nodes of the object without independent parts
fn closure(m: &S, o: &str) -> BTreeSet<String> {
    let pr = props(m);
    let mut seen = BTreeSet::from([o.to_owned()]);
    let mut q = vec![o.to_owned()];
    while let Some(x) = q.pop() {
        for t in m.iter().filter(|t| t.1 == x && pr.contains(&t.2)) {
            if !typed(m, &t.3) && seen.insert(t.3.clone()) {
                q.push(t.3.clone());
            }
        }
    }
    seen
}
fn has_owner(m: &S, x: &str) -> bool {
    m.iter()
        .any(|t| t.2 == TYPE && t.3 == REV && closure(m, &t.1).contains(x))
}
fn live(m: &S, o: &str) -> S {
    if !typed(m, o) {
        return S::new();
    }
    let c = closure(m, o);
    m.iter().filter(|t| c.contains(&t.1)).cloned().collect()
}
fn conflict(m: &S) -> bool {
    let objs: BTreeSet<_> = m
        .iter()
        .filter(|t| t.2 == TYPE && t.3 == REV)
        .map(|t| t.1.clone())
        .collect();
    let mut owner: BTreeMap<String, String> = BTreeMap::new();
    for o in objs {
        for x in closure(m, &o) {
            if owner.insert(x, o.clone()).is_some() {
                return true;
            }
        }
    }
    false
}
fn state(s: &Store, o: &str, k: u64) -> S {
    s.snapshot()
        .unwrap()
        .state(o, k)
        .unwrap()
        .into_iter()
        .map(|t| {
            let f = |t: &TermValue| match t {
                TermValue::Iri(i) => i.clone(),
                _ => panic!(),
            };
            (
                t.graph.clone(),
                f(&t.subject),
                f(&t.predicate),
                f(&t.object),
            )
        })
        .collect()
}
fn rows(s: &Store, q: &str) -> Vec<Vec<String>> {
    let r = s.snapshot().unwrap().query(q).unwrap();
    r.solutions()
        .unwrap()
        .1
        .iter()
        .map(|r| {
            r.iter()
                .map(|t| match t {
                    Some(TermValue::Iri(i)) => i.clone(),
                    None => "-".into(),
                    Some(x) => turtle::term(x),
                })
                .collect()
        })
        .collect()
}
const Q: &str = "PREFIX sk: <https://w3id.org/skogkatt-rdf#> PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> PREFIX prov: <http://www.w3.org/ns/prov#> ";

#[test]
fn random_changes_agree_with_the_model() {
    let mut stats = BTreeMap::<&str, usize>::new();
    let seeds: u64 = std::env::var("SEEDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(8);
    for seed in 1..=seeds {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let mut r = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut pick = |k: usize| {
            r ^= r << 13;
            r ^= r >> 7;
            r ^= r << 17;
            (r % k as u64) as usize
        };
        let mut m = S::new();
        let mut published: BTreeMap<(String, u64), S> = BTreeMap::new();
        let nodes = ["p1", "p2", "m1", "m2", "m3"];
        let mut refs: BTreeSet<String> = BTreeSet::new();
        let mut kept: BTreeSet<String> = BTreeSet::new();
        {
            let mut tx = store.transaction(A, None).unwrap();
            for (g, s, p, o) in [
                (ONT, n("hasPart"), TYPE.to_owned(), PART.to_owned()),
                (G[0], n("p1"), TYPE.into(), REV.into()),
                (G[0], n("p2"), TYPE.into(), REV.into()),
            ] {
                tx.add(g, &iri(&s), &iri(&p), &iri(&o)).unwrap();
                m.insert((g.into(), s, p, o));
            }
            tx.commit().unwrap();
        }
        for step in 0..120 {
            let at = format!("{seed}/{step}");
            let mut next = m.clone();
            let mut log = String::new();
            let kind = pick(20);
            let result = match kind {
                0..=2 => {
                    let o = n(nodes[pick(5)]);
                    let revs = store.snapshot().unwrap().revisions(&o).unwrap();
                    if let Some(l) = revs.last().filter(|l| !l.published) {
                        store.publish(&[&o], A, None).unwrap();
                        published.insert((o.clone(), l.number), live(&m, &o));
                        *stats.entry("publish").or_default() += 1;
                    } else {
                        assert!(store.publish(&[&o], A, None).is_err());
                    }
                    Ok(None)
                }
                3 | 4 => {
                    let known: Vec<_> = published.keys().cloned().collect();
                    if known.is_empty() {
                        continue;
                    }
                    let (o, k) = known[pick(known.len())].clone();
                    let wanted = published[&(o.clone(), k)].clone();
                    let mut subj = if typed(&m, &o) {
                        closure(&m, &o)
                    } else {
                        BTreeSet::from([o.clone()])
                    };
                    // Old parts that are free by now, as far as links lead to them.
                    let pr = props(&m);
                    let mut seen = BTreeSet::from([o.clone()]);
                    let mut queue = vec![o.clone()];
                    while let Some(x) = queue.pop() {
                        for t in wanted.iter().filter(|t| t.1 == x && pr.contains(&t.2)) {
                            let free = subj.contains(&t.3) || !has_owner(&m, &t.3);
                            if free && seen.insert(t.3.clone()) {
                                subj.insert(t.3.clone());
                                queue.push(t.3.clone());
                            }
                        }
                    }
                    next.retain(|t| !subj.contains(&t.1));
                    next.extend(wanted.into_iter().filter(|t| subj.contains(&t.1)));
                    log = format!("revert {o} {k}");
                    let mut tx = store.transaction(A, None).unwrap();
                    tx.revert(&o, k).unwrap();
                    *stats.entry("revert").or_default() += 1;
                    tx.commit().map(Some)
                }
                5 | 6 => {
                    let list: Vec<String> = ["hasPart", "holds"]
                        .iter()
                        .filter(|_| pick(2) == 0)
                        .map(|p| n(p))
                        .collect();
                    next.retain(|t| t.0 != PG);
                    next.extend(
                        list.iter()
                            .map(|p| (PG.to_owned(), p.clone(), TYPE.to_owned(), PART.to_owned())),
                    );
                    log = format!("declare {list:?}");
                    *stats.entry("declare").or_default() += 1;
                    store
                        .declare_parts(
                            &list.iter().map(String::as_str).collect::<Vec<_>>(),
                            A,
                            None,
                        )
                        .map(Some)
                }
                7..=9 => {
                    let o = n(nodes[pick(5)]);
                    let g = G[pick(2)];
                    // a variation of the current description
                    let c = closure(&m, &o);
                    let mut doc: S = m
                        .iter()
                        .filter(|t| t.0 == g && c.contains(&t.1))
                        .cloned()
                        .collect();
                    for _ in 0..=pick(3) {
                        if pick(2) == 0 {
                            if let Some(t) = doc.iter().nth(pick(doc.len().max(1))).cloned() {
                                doc.remove(&t);
                            }
                        } else {
                            let c: Vec<_> = c.iter().cloned().collect();
                            let s = c[pick(c.len())].clone();
                            let t = match pick(3) {
                                0 => (n(["hasPart", "holds"][pick(2)]), n(nodes[2 + pick(3)])),
                                1 if s == o => (TYPE.to_owned(), REV.to_owned()),
                                _ => (n("v"), n(["x", "y"][pick(2)])),
                            };
                            doc.insert((g.into(), s, t.0, t.1));
                        }
                    }
                    next.retain(|t| !(t.0 == g && c.contains(&t.1)));
                    next.extend(doc.iter().cloned());
                    // New parts get exactly the triples of the document as well.
                    let mut linked = next.clone();
                    linked.retain(|t| t.0 != g || doc.contains(t) || t.2 == TYPE);
                    let c = closure(&linked, &o);
                    next.retain(|t| t.0 != g || !c.contains(&t.1) || doc.contains(t));
                    let text: String = doc
                        .iter()
                        .map(|t| format!("<{}> <{}> <{}> .\n", t.1, t.2, t.3))
                        .collect();
                    log = format!("put {g} {o}\n{text}");
                    let ok = doc.iter().all(|t| c.contains(&t.1));
                    let mut tx = store.transaction(A, None).unwrap();
                    let r = tx.replace_object(g, &o, &turtle::parse(&text).unwrap());
                    assert_eq!(r.is_ok(), ok, "{at} {log} {r:?}");
                    if !ok {
                        drop(tx);
                        *stats.entry("put refused").or_default() += 1;
                        Ok(None)
                    } else {
                        *stats.entry("put").or_default() += 1;
                        tx.commit().map(Some)
                    }
                }
                _ => {
                    let mut tx = store.transaction(A, None).unwrap();
                    let current: Vec<String> = rows(&store, &format!("{Q} SELECT DISTINCT ?r {{ ?r sk:validFrom ?f FILTER NOT EXISTS {{ ?r sk:validUntil ?u }} }} ORDER BY ?r")).into_iter().map(|mut r| r.remove(0)).collect();
                    for _ in 0..=pick(5) {
                        let s = n(["p1", "p2", "m1", "m2", "m3", "ref"][pick(6)]);
                        let mut g = G[pick(2)];
                        let (mut s, mut p, mut o) = match pick(9) {
                            0..=2 => (s, n(["hasPart", "holds"][pick(2)]), n(nodes[2 + pick(3)])),
                            3 => (
                                if pick(6) == 0 {
                                    s
                                } else {
                                    n(["p1", "p2", "ref"][pick(3)])
                                },
                                TYPE.to_owned(),
                                REV.to_owned(),
                            ),
                            4 | 5 if !current.is_empty() => {
                                (s, n("uses"), current[pick(current.len())].clone())
                            }
                            6 if pick(4) == 0 => {
                                g = ONT;
                                (
                                    n(["hasPart", "holds"][pick(2)]),
                                    TYPE.to_owned(),
                                    PART.to_owned(),
                                )
                            }
                            _ => (s, n("v"), n(["x", "y"][pick(2)])),
                        };
                        let mut add = pick(2) == 0;
                        if pick(4) == 0
                            && let Some(t) =
                                m.iter().nth(pick(m.len().max(1))).filter(|t| t.0 != PG)
                        {
                            g = if t.0 == ONT {
                                ONT
                            } else if t.0 == G[0] {
                                G[0]
                            } else {
                                G[1]
                            };
                            s = t.1.clone();
                            p = t.2.clone();
                            o = t.3.clone();
                            add = false;
                        }
                        log += &format!("{add} {g} {s} {p} {o}\n");
                        let t = (g.to_owned(), s.clone(), p.clone(), o.clone());
                        if add {
                            tx.add(g, &iri(&s), &iri(&p), &iri(&o)).unwrap();
                            next.insert(t);
                        } else {
                            tx.remove(g, &iri(&s), &iri(&p), &iri(&o)).unwrap();
                            next.remove(&t);
                        }
                    }
                    if pick(10) == 0 {
                        drop(tx);
                        next = m.clone();
                        Ok(None)
                    } else {
                        *stats.entry("change").or_default() += 1;
                        tx.commit().map(Some)
                    }
                }
            };
            let bad = conflict(&next);
            match result {
                Ok(Some(sum)) => {
                    assert!(!bad, "{at} conflict missed: {log}");
                    assert_eq!(
                        (sum.added, sum.removed),
                        (next.difference(&m).count(), m.difference(&next).count()),
                        "{at} {log}"
                    );
                    m = next;
                }
                Ok(None) => {}
                Err(StoreError::SharedPart { .. }) => {
                    assert!(bad, "{at} false conflict: {log}");
                    *stats.entry("shared").or_default() += 1;
                }
                Err(e) => panic!("{at} {e} {log}"),
            }
            // asserted data
            let data: S = rows(&store, "SELECT ?g ?s ?p ?o { GRAPH ?g { ?s ?p ?o } FILTER(?g != <urn:sk:revisions> && !STRSTARTS(STR(?s), \"urn:sk:reifier:\")) }").into_iter().map(|r| (r[0].clone(), r[1].clone(), r[2].clone(), r[3].clone())).collect();
            assert_eq!(data, m, "{at} data {log}");
            let snap = store.snapshot().unwrap();
            for o in nodes.iter().chain(&["ref"]) {
                let o = n(o);
                let revs = snap.revisions(&o).unwrap();
                for (i, r) in revs.iter().enumerate() {
                    assert_eq!(r.number, i as u64 + 1);
                    assert!(r.published || i + 1 == revs.len());
                }
                match revs.last() {
                    Some(l) => assert_eq!(
                        state(&store, &o, l.number),
                        live(&m, &o),
                        "{at} {o} r{} {log}",
                        l.number
                    ),
                    None => assert!(live(&m, &o).is_empty(), "{at} {o} {log}"),
                }
            }
            for ((o, k), want) in &published {
                assert_eq!(&state(&store, o, *k), want, "{at} {o} r{k} {log}");
            }
            // reifiers
            let reif = rows(
                &store,
                &format!(
                    "{Q} SELECT ?g ?r ?t ?f ?u ?a ?b {{ GRAPH ?g {{ ?r rdf:reifies ?t OPTIONAL {{ ?r sk:validFrom ?f }} OPTIONAL {{ ?r sk:validUntil ?u }} OPTIONAL {{ ?r prov:wasGeneratedBy ?a }} OPTIONAL {{ ?r prov:wasInvalidatedBy ?b }} }} }}"
                ),
            );
            let ids: BTreeSet<_> = reif.iter().map(|r| r[1].clone()).collect();
            assert_eq!(ids.len(), reif.len(), "{at} duplicate reifiers {log}");
            let mut cur = BTreeSet::new();
            for x in &reif {
                assert!(
                    x[3] != "-" && x[5] != "-" && (x[4] == "-") == (x[6] == "-"),
                    "{at} {x:?}"
                );
                if x[4] == "-" {
                    assert!(cur.insert((x[0].clone(), x[2].clone())), "{at} two current");
                }
                if x[4] == x[3] {
                    let used = m.iter().any(|t| t.3 == x[1])
                        || reif
                            .iter()
                            .any(|y| y[2].contains(&format!("<{}> )>>", x[1])));
                    // A reference that goes away later does not delete the reifier.
                    assert!(
                        used || kept.contains(&x[1]),
                        "{at} nothing refers to {x:?}\n{log}"
                    );
                    kept.insert(x[1].clone());
                }
            }
            let subjects: BTreeSet<_> = rows(
                &store,
                "SELECT DISTINCT ?s { ?s ?p ?o FILTER(STRSTARTS(STR(?s), \"urn:sk:reifier:\")) }",
            )
            .into_iter()
            .map(|mut r| r.remove(0))
            .collect();
            assert_eq!(subjects, ids, "{at} remains of reifiers {log}");
            // references
            for t in m.iter().filter(|t| t.2 == n("uses")) {
                if ids.contains(&t.3) {
                    refs.insert(t.3.clone());
                }
            }
            refs.retain(|r| m.iter().any(|t| &t.3 == r));
            for r in &refs {
                assert!(ids.contains(r), "{at} dangling {r} {log}");
            }
        }
    }
    for kind in ["publish", "revert", "declare", "put", "change", "shared"] {
        assert!(stats.get(kind).is_some_and(|count| *count > 0), "{stats:?}");
    }
}
