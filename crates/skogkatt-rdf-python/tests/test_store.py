import copy
import multiprocessing
import os
import pickle
import signal
import threading
import time
from datetime import date, datetime, timedelta, timezone
from decimal import Decimal

import pytest
from skogkatt_rdf import (
    IRI,
    ConflictError,
    InvalidError,
    Literal,
    Namespace,
    QueryTimeout,
    SkogkattError,
    Store,
    Triple,
)

EX = Namespace("http://example.org/")
SK = Namespace("https://w3id.org/skogkatt-rdf#")
RDF = Namespace("http://www.w3.org/1999/02/22-rdf-syntax-ns#")
XSD = Namespace("http://www.w3.org/2001/XMLSchema#")
PLANT = "urn:g:anlagen"
PUMP = """
PREFIX ex: <http://example.org/>
PREFIX sk: <https://w3id.org/skogkatt-rdf#>
ex:pumpe1 a sk:RevisionedObject ; ex:name "Pumpe 1" ; ex:leistung 5.5 .
"""


@pytest.fixture
def store(tmp_path):
    with Store(tmp_path / "store", infer_after=None) as store:
        yield store


def load(store, text=PUMP, graph=PLANT):
    with store.graph(graph).transaction(author=EX.arne) as tx:
        tx.load(text)
    return tx.summary


def test_the_example_of_the_plan(store):
    assert load(store) == (3, 0)
    store.publish([EX.pumpe1], author=EX.arne)
    with store.graph(PLANT).transaction(author=EX.eva, reason="Messung") as tx:
        tx.remove(EX.pumpe1, EX.leistung, 5.5)
        tx.add(EX.pumpe1, EX.leistung, 7.5)
    assert tx.summary == (1, 1)

    first, second = store.revisions(EX.pumpe1)
    assert (first.number, first.published, second.published) == (1, True, False)
    diff = store.diff(EX.pumpe1, 1, 2)
    (removed,), (added,) = diff
    assert removed == (PLANT, EX.pumpe1, EX.leistung, Literal("5.5", XSD.decimal))
    assert added.o.value == Decimal("7.5")
    number, state = store.published_state(EX.pumpe1)
    assert (number, state) == (1, store.state(EX.pumpe1, 1))

    (origin,) = store.graph(PLANT).origins(EX.pumpe1, EX.leistung, 5.5)
    assert (origin.valid_from, origin.valid_until) == (first.iri, second.iri)
    assert (origin.added.author, origin.removed.author) == (EX.arne, EX.eva)
    assert origin.removed.reason == "Messung"
    age = datetime.now(timezone.utc) - origin.removed.time
    assert timedelta(0) <= age < timedelta(minutes=1)

    reifier = store.graph(PLANT).reifier(EX.pumpe1, EX.leistung, 7.5)
    with store.graph(PLANT).transaction(author=EX.arne) as tx:
        tx.add(EX.notiz, EX.betrifft, reifier)
    assert store.graph(PLANT).reifier(EX.pumpe1, EX.leistung, 1) is None

    store.publish([EX.pumpe1], author=EX.arne, reason="Freigabe")
    assert store.revert(EX.pumpe1, 1, author=EX.arne) == (1, 1)
    assert store.diff(EX.pumpe1, 1, 3) == ([], [])


def test_an_exception_discards_the_transaction(store):
    with pytest.raises(ZeroDivisionError):
        with store.graph(PLANT).transaction(author=EX.arne) as tx:
            tx.add(EX.a, EX.b, 1)
            1 / 0
    assert store.query("ASK { ?s ?p ?o }") is False
    with pytest.raises(SkogkattError):
        tx.add(EX.a, EX.b, 1)
    with pytest.raises(InvalidError):
        with store.graph(PLANT).transaction(author=EX.arne) as tx:
            tx.add(EX.a, EX.b, 1)
            tx.load("nonsense")
    assert store.query("ASK { ?s ?p ?o }") is False


VALUES = [
    (EX.b, EX.b),
    (EX["with space".replace(" ", "-")], IRI("http://example.org/with-space")),
    ("text", Literal("text")),
    (True, Literal("true", XSD.boolean)),
    (5, Literal("5", XSD.integer)),
    (-0.5, Literal("-0.5", XSD.decimal)),
    (1e300, Literal("1e300", XSD.double)),
    (1.5e-07, Literal("1.5e-7", XSD.double)),
    (2**70, Literal(str(2**70), XSD.integer)),
    (
        datetime(2026, 12, 27, 1, 2, 3, 40),
        Literal("2026-12-27T01:02:03.000040", XSD.dateTime),
    ),
    (float("-inf"), Literal("-INF", XSD.double)),
    (Decimal("1E+2"), Literal("100", XSD.decimal)),
    (date(2026, 12, 27), Literal("2026-12-27", XSD.date)),
    (
        datetime(2026, 12, 27, 1, 2, 3, tzinfo=timezone.utc),
        Literal("2026-12-27T01:02:03Z", XSD.dateTime),
    ),
    (Literal("Hallo", language="de"),) * 2,
    (Literal("שלום", language="he", direction="rtl"),) * 2,
    (Triple(EX.a, EX.p, Literal("x")),) * 2,
]


@pytest.mark.parametrize(("value", "stored"), VALUES)
def test_values_come_back(store, value, stored):
    with store.graph(PLANT).transaction(author=EX.arne) as tx:
        tx.add(EX.a, EX.p, value)
    (row,) = store.query("SELECT ?o { <http://example.org/a> ?p ?o }")
    assert row == {"o": stored}
    assert type(row["o"]) is type(stored)
    if not isinstance(value, (str, Triple, Literal)):
        assert row["o"].value == value
    # Turtle reads the same value, so it can be removed again.
    with store.graph(PLANT).transaction(author=EX.arne) as tx:
        tx.remove(EX.a, EX.p, value)
    assert tx.summary == (0, 1)


def test_unsuitable_terms_are_refused(store):
    tx = store.graph(PLANT).transaction(author=EX.arne)
    for value in (None, b"x", object(), [1], Decimal("NaN")):
        with pytest.raises((TypeError, ValueError)):
            tx.add(EX.a, EX.p, value)
    with pytest.raises(TypeError):
        tx.add(5, EX.p, 1)
    with pytest.raises(TypeError):
        tx.add(Literal("a"), EX.p, 1)
    with pytest.raises(ValueError):
        Literal("a", direction="ltr")
    zone = timezone(timedelta(hours=1, seconds=7))
    with pytest.raises(ValueError):
        tx.add(EX.a, EX.p, datetime(2026, 1, 1, tzinfo=zone))
    with pytest.raises(TypeError):
        store.publish(EX.pumpe1, author=EX.arne)
    with pytest.raises(TypeError):
        Store("nowhere", shapes_graphs="urn:g:shapes")
    with pytest.raises(InvalidError):
        with store.graph(PLANT).transaction(author="arne") as tx:
            tx.add(EX.a, EX.p, 1)


def test_literals_have_python_values():
    for name in ("unsignedLong", "negativeInteger", "byte"):
        assert Literal("-7", XSD[name]).value == -7
    for text in ("2026-12-27T01:02:03.5Z", "2026-12-27T01:02:03.500000000+00:00"):
        expected = datetime(2026, 12, 27, 1, 2, 3, 500_000, timezone.utc)
        assert Literal(text, XSD.dateTime).value == expected
    for text, name in (("x", "integer"), ("x", "dateTime"), ("7", "duration")):
        assert Literal(text, XSD[name]).value == text


def test_namespaces_hide_no_names():
    for name in ("title", "index", "count", "format", "_iri", "iri"):
        assert getattr(EX, name) == EX[name] == f"http://example.org/{name}"
    assert str(EX) == f"{EX}" == "http://example.org/"
    for other in (copy.copy(EX), copy.deepcopy(EX), pickle.loads(pickle.dumps(EX))):
        assert other == EX and other.a == EX.a
    with pytest.raises(AttributeError):
        EX.__wrapped__


def test_invalid_literals_are_refused(store):
    for literal in (
        Literal("x", language="de_DE"),
        Literal("x", language=""),
        Literal("x", RDF.langString),
    ):
        with pytest.raises(InvalidError):
            with store.graph(PLANT).transaction(author=EX.arne) as tx:
                tx.add(EX.a, EX.p, literal)
    store.infer_now()
    assert store.graph(PLANT).turtle()


def _use(store, queue):
    try:
        store.query("ASK {}")
    except SkogkattError as error:
        queue.put(str(error))


def test_a_forked_process_cannot_use_the_store(store):
    context = multiprocessing.get_context("fork")
    queue = context.Queue()
    child = context.Process(target=_use, args=(store, queue))
    child.start()
    assert "forked" in queue.get(timeout=20)
    child.join(20)
    assert child.exitcode == 0
    load(store)


SLOW = """SELECT (COUNT(*) AS ?n) { ?a <urn:v> ?x . ?b <urn:v> ?y . ?c <urn:v> ?z .
    ?d <urn:v> ?w FILTER(?x + ?y + ?z + ?w = -1) }"""


def test_queries_can_be_interrupted(store):
    load(store, "".join(f"<urn:n{n}> <urn:v> {n} ." for n in range(300)))
    timer = threading.Timer(0.5, os.kill, (os.getpid(), signal.SIGINT))
    timer.start()
    start = time.monotonic()
    with pytest.raises(KeyboardInterrupt):
        store.query(SLOW, timeout=60)
    assert time.monotonic() - start < 10
    assert store.query("ASK { ?s ?p 7 }") is True


def test_signal_handlers_can_use_the_store(store):
    load(store, "".join(f"<urn:n{n}> <urn:v> {n} ." for n in range(300)))
    answers = []

    def handler(*_):
        answers.append(store.query("ASK { ?s ?p 7 }"))
        store.close()

    previous = signal.signal(signal.SIGALRM, handler)
    try:
        signal.setitimer(signal.ITIMER_REAL, 0.3)
        with pytest.raises(SkogkattError, match="signal handler"):
            store.query(SLOW, timeout=30)
    finally:
        signal.signal(signal.SIGALRM, previous)
    assert answers == [True]
    assert store.query("ASK { ?s ?p 7 }") is True


def test_closing_waits_for_other_threads(tmp_path):
    store = Store(tmp_path / "store", infer_after=None)
    load(store, "".join(f"<urn:n{n}> <urn:v> {n} ." for n in range(300)))
    errors = []

    def work():
        try:
            store.query(SLOW, timeout=1)
        except QueryTimeout as error:
            errors.append(error)

    thread = threading.Thread(target=work)
    thread.start()
    time.sleep(0.3)
    store.close()
    assert len(errors) == 1 or not thread.is_alive()
    Store(tmp_path / "store", infer_after=None).close()
    thread.join()
    assert len(errors) == 1


def test_terms_of_rdflib_work(store):
    rdflib = pytest.importorskip("rdflib")
    ex = rdflib.Namespace("http://example.org/")
    with store.graph(PLANT).transaction(author=ex.arne) as tx:
        tx.add(ex.a, ex.p, ex.b)
        tx.add(ex.a, ex.p, rdflib.Literal(5))
        tx.add(ex.a, ex.p, rdflib.Literal("x", lang="de"))
        with pytest.raises(TypeError):
            tx.add(ex.a, ex.p, rdflib.BNode())
        with pytest.raises(TypeError):
            tx.add(rdflib.Literal("x"), ex.p, ex.b)
    rows = store.query("SELECT ?o { GRAPH <urn:g:anlagen> { ?s ?p ?o } }")
    found = {row["o"] for row in rows}
    assert found == {EX.b, Literal("5", XSD.integer), Literal("x", language="de")}


def test_queries(store):
    load(store)
    rows = store.query(
        "SELECT ?n ?x { ?s <http://example.org/name> ?n OPTIONAL { ?s ?s ?x } }"
    )
    assert rows == [{"n": Literal("Pumpe 1")}]
    construct = "CONSTRUCT { ?s ?p 5.5 } WHERE { ?s ?p 5.5 }"
    assert "<http://example.org/leistung> 5.5" in store.query(construct)
    with pytest.raises(InvalidError):
        store.query("SELECT")
    with pytest.raises(InvalidError):
        store.query("CLEAR ALL")
    text = "".join(f"<urn:n{n}> <urn:v> {n} ." for n in range(300))
    load(store, text)
    with pytest.raises(QueryTimeout):
        store.query(SLOW, timeout=0.3)


def test_documents_can_be_replaced(store):
    load(store)
    with store.graph(PLANT).transaction(author=EX.arne) as tx:
        tx.replace_object(EX.pumpe1, PUMP.replace("5.5", "6.5"))
        tx.load("<http://example.org/x> <http://example.org/y> 1 .")
    assert tx.summary == (2, 1)
    assert "6.5 ~ <urn:sk:reifier:" in store.graph(PLANT).turtle()
    with store.graph(PLANT).transaction(author=EX.arne) as tx:
        tx.unload("<http://example.org/x> <http://example.org/y> 1 .")
        tx.replace(PUMP)
    assert tx.summary == (1, 2)
    with pytest.raises(ConflictError):
        store.publish([EX.none], author=EX.arne)


def test_inferences_files_and_rebuild(tmp_path):
    shapes = tmp_path / "shapes.ttl"
    shapes.write_text(
        PUMP.split("ex:pumpe1")[0]
        + """PREFIX sh: <http://www.w3.org/ns/shacl#>
        ex:S a sh:NodeShape ; sh:targetSubjectsOf ex:leistung ;
          sh:property [ sh:path ex:leistung ; sh:maxInclusive 5 ; sh:message "zu viel"@de ] ;
          sh:rule [ a sh:TripleRule ; sh:subject sh:this ;
            sh:predicate ex:geprueft ; sh:object true ] ."""
    )
    files = tmp_path / "files"
    with Store(
        tmp_path / "store",
        shapes_files=[shapes],
        infer_after=0.2,
        export_directory=files,
        export_after=None,
    ) as store:
        assert store.status().report is None
        load(store)
        assert store.status().stale
        end = time.monotonic() + 20
        while store.status().stale:
            assert time.monotonic() < end
            time.sleep(0.02)
        report = store.infer_now().report
        assert report.conforms is False
        (violation,) = report.violations
        assert violation.messages == ["zu viel"]
        assert violation.focus_node == "<http://example.org/pumpe1>"
        assert store.query("ASK { GRAPH <urn:inferred:shacl> { ?s ?p true } }")
        assert not files.exists()
        store.export_now()
        with pytest.raises(SkogkattError):
            Store(tmp_path / "store")
        expected = store.graph(PLANT).turtle()
    with pytest.raises(SkogkattError, match="closed"):
        store.query("ASK { ?s ?p ?o }")
    Store.rebuild(tmp_path / "copy", files)
    with Store(tmp_path / "copy", infer_after=None) as copy:
        assert copy.graph(PLANT).turtle() == expected
        assert copy.graphs() == [PLANT, "urn:sk:revisions"]


def test_threads_can_share_a_store(store):
    def work(n):
        for m in range(10):
            with store.graph(PLANT).transaction(author=EX.arne) as tx:
                tx.add(EX[f"s{n}"], EX.p, m)
            store.query("SELECT (COUNT(*) AS ?n) { ?s ?p ?o }")

    threads = [threading.Thread(target=work, args=(n,)) for n in range(6)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    query = "SELECT (COUNT(*) AS ?n) { ?s <http://example.org/p> ?o }"
    assert store.query(query)[0]["n"].value == 60
