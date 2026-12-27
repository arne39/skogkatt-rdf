"""An RDF 1.2 store with revisions per object and automatic inference."""

from __future__ import annotations

import json
import math
import re
from collections.abc import Iterable
from dataclasses import dataclass
from datetime import date, datetime, timedelta
from decimal import Decimal
from os import PathLike, fspath
from types import TracebackType
from typing import Any, NamedTuple, TypeAlias

from ._native import (
    ConflictError,
    InvalidError,
    NativeStore,
    QueryTimeout,
    SkogkattError,
)

__all__ = [
    "IRI",
    "Activity",
    "ConflictError",
    "Diff",
    "Failure",
    "Graph",
    "InvalidError",
    "Literal",
    "Namespace",
    "Origin",
    "QueryTimeout",
    "Report",
    "Revision",
    "SkogkattError",
    "Statement",
    "Status",
    "Store",
    "Summary",
    "Term",
    "Transaction",
    "Triple",
    "Value",
    "Violation",
]

_XSD = "http://www.w3.org/2001/XMLSchema#"
_RDF = "http://www.w3.org/1999/02/22-rdf-syntax-ns#"
_INTEGERS = {
    _XSD + name
    for name in (
        "integer",
        "long",
        "int",
        "short",
        "byte",
        "nonNegativeInteger",
        "positiveInteger",
        "nonPositiveInteger",
        "negativeInteger",
        "unsignedLong",
        "unsignedInt",
        "unsignedShort",
        "unsignedByte",
    )
}


class IRI(str):
    """An IRI. As a value, a plain `str` would be a string literal."""

    __slots__ = ()

    def __repr__(self) -> str:
        return f"IRI({str.__repr__(self)})"


class Namespace:
    """Builds IRIs: `EX = Namespace("http://example.org/"); EX.pump1`.

    `EX["pump-1"]` works for names that Python does not allow.
    """

    # No other attributes, because they would hide IRIs.
    __slots__ = ("__iri",)
    __iri: str

    def __init__(self, iri: str) -> None:
        self.__iri = str(iri)

    def __getattr__(self, name: str) -> IRI:
        if name.startswith("__") or name == "_Namespace__iri":
            raise AttributeError(name)
        return self[name]

    def __getitem__(self, name: str) -> IRI:
        if not isinstance(name, str):
            raise TypeError("a name must be a str")
        return IRI(self.__iri + name)

    def __str__(self) -> str:
        return self.__iri

    def __repr__(self) -> str:
        return f"Namespace({self.__iri!r})"

    def __eq__(self, other: object) -> bool:
        return isinstance(other, Namespace) and str(self) == str(other)

    def __hash__(self) -> int:
        return hash(self.__iri)


@dataclass(frozen=True, slots=True)
class Literal:
    """A literal with its exact text."""

    text: str
    datatype: str = _XSD + "string"
    language: str | None = None
    direction: str | None = None

    def __post_init__(self) -> None:
        if self.direction is not None and self.language is None:
            raise ValueError("a direction needs a language")
        if self.language is not None:
            kind = "langString" if self.direction is None else "dirLangString"
            object.__setattr__(self, "datatype", _RDF + kind)

    @property
    def value(self) -> Any:
        """The Python value, or the text if there is no matching type."""
        text = self.text
        try:
            if self.datatype in _INTEGERS:
                return int(text)
            match self.datatype.removeprefix(_XSD):
                case "decimal":
                    return Decimal(text)
                case "double" | "float":
                    return float(text)
                case "boolean":
                    return {"true": True, "1": True, "false": False, "0": False}[text]
                case "dateTime":
                    return _time(text)
                case "date":
                    return date.fromisoformat(text)
        except (ArithmeticError, KeyError, ValueError):
            pass
        return text


class Triple(NamedTuple):
    """A triple term."""

    s: Term
    p: Term
    o: Term


Term: TypeAlias = "IRI | Literal | Triple"
"""What a query returns."""

Value: TypeAlias = "Term | str | bool | int | float | Decimal | datetime | date"
"""What a triple can have as its object."""


class Statement(NamedTuple):
    """A triple of an object or its parts, with its graph."""

    graph: IRI
    s: Term
    p: Term
    o: Term


class Summary(NamedTuple):
    """How many triples a change added and removed."""

    added: int
    removed: int


class Revision(NamedTuple):
    """One revision of an object."""

    iri: IRI
    number: int
    published: bool


class Diff(NamedTuple):
    """What changed from one revision to another."""

    removed: list[Statement]
    added: list[Statement]


class Activity(NamedTuple):
    """Who changed something, when and why."""

    iri: IRI
    author: IRI
    time: datetime
    reason: str | None


class Origin(NamedTuple):
    """A period in which an object had a triple."""

    reifier: IRI
    valid_from: IRI
    valid_until: IRI | None
    added: Activity
    removed: Activity | None


@dataclass(frozen=True, slots=True)
class Failure:
    """Why a computation gave no new inferences, or no violations.

    `kind` is `contradiction`, `no-fixpoint`, `rules`, `validation` or
    `internal`.
    """

    kind: str
    message: str


@dataclass(frozen=True, slots=True)
class Violation:
    """One result of validating the data. Terms are in Turtle syntax."""

    severity: str
    focus_node: str
    path: str | None
    value: str | None
    constraint: str
    shape: str
    messages: list[str]


@dataclass(frozen=True, slots=True)
class Report:
    """The outcome of the last computation."""

    finished_at: datetime
    duration_ms: int
    rounds: int
    failure: Failure | None
    conforms: bool | None
    violation_count: int
    violations: list[Violation]


@dataclass(frozen=True, slots=True)
class Status:
    """The state of the inferred graphs."""

    stale: bool
    running: bool
    report: Report | None
    inference_error: str | None
    export_error: str | None


def _time(text: str) -> datetime:
    """Reads an `xsd:dateTime`. Python keeps no more than microseconds."""
    # Python before 3.11 knows neither "Z" nor other lengths of the fraction.
    parts = re.fullmatch(r"([^.Z+]+?)(?:\.(\d+))?(Z|[+-]\d\d:\d\d)?", text)
    if parts is None:
        raise ValueError(f"not a dateTime: {text!r}")
    whole, fraction, zone = parts.groups()
    zone = "+00:00" if zone == "Z" else zone or ""
    return datetime.fromisoformat(f"{whole}.{fraction or '':0<6.6}{zone}")


def _status(text: str) -> Status:
    data = json.loads(text)
    if report := data["report"]:
        failure = report["failure"]
        report["finished_at"] = _time(report["finished_at"])
        report["failure"] = Failure(**failure) if failure else None
        report["violations"] = [Violation(**v) for v in report["violations"]]
        data["report"] = Report(**report)
    return Status(**data)


def _activity(data: tuple[str, str, str, str | None]) -> Activity:
    iri, author, time, reason = data
    return Activity(IRI(iri), IRI(author), _time(time), reason)


def _from_native(term: tuple[Any, ...]) -> Term:
    match term:
        case ("iri", iri):
            return IRI(iri)
        case ("literal", text, datatype, language, direction):
            return Literal(text, datatype, language, direction)
        case ("triple", s, p, o):
            return Triple(_from_native(s), _from_native(p), _from_native(o))
        case ("blank", label):
            # Only a query can create one, for example with BNODE().
            return IRI(f"_:{label}")
    raise AssertionError(term)


def _statements(rows: Iterable[tuple[Any, ...]]) -> list[Statement]:
    return [
        Statement(IRI(g), _from_native(s), _from_native(p), _from_native(o))
        for g, s, p, o in rows
    ]


def _iri(value: str) -> tuple[Any, ...]:
    if not isinstance(value, str) or type(value).__name__ in ("Literal", "BNode"):
        raise TypeError(f"expected an IRI, not {value!r}")
    return ("iri", str(value))


def _typed(text: str, name: str) -> tuple[Any, ...]:
    return ("literal", text, _XSD + name, None, None)


def _to_native(value: Value) -> tuple[Any, ...]:
    match value:
        case IRI():
            return ("iri", str(value))
        case Literal():
            return (
                "literal",
                value.text,
                value.datatype,
                value.language,
                value.direction,
            )
        case Triple():
            return ("triple", _iri(value.s), _iri(value.p), _to_native(value.o))  # type: ignore[arg-type]
        case bool():
            return _typed("true" if value else "false", "boolean")
        case int():
            return _typed(str(int(value)), "integer")
        case float() if math.isnan(value):
            return _typed("NaN", "double")
        case float() if math.isinf(value):
            return _typed("INF" if value > 0 else "-INF", "double")
        case float():
            mantissa, _, exponent = float.__repr__(value).partition("e")
            if exponent:
                # As people write it in Turtle: 1e300 instead of 1e+300.
                return _typed(f"{mantissa}e{int(exponent)}", "double")
            return _typed(mantissa, "decimal")
        case Decimal():
            if not value.is_finite():
                raise ValueError(f"xsd:decimal has no {value}")
            return _typed(format(value, "f"), "decimal")
        case datetime():
            offset = value.utcoffset()
            if offset is not None and offset % timedelta(minutes=1):
                raise ValueError("xsd:dateTime has no time zones with seconds")
            return _typed(value.isoformat().replace("+00:00", "Z"), "dateTime")
        case date():
            return _typed(value.isoformat(), "date")
        case str() if type(value) is str:
            return _typed(value, "string")
    # Terms of rdflib are subclasses of `str`, which must not go unnoticed.
    if type(value).__module__.partition(".")[0] == "rdflib":
        rdflib: Any = value
        if type(value).__name__ == "URIRef":
            return ("iri", str(value))
        if type(value).__name__ == "Literal":
            if rdflib.language:
                return _to_native(Literal(str(value), language=rdflib.language))
            return _to_native(Literal(str(value), rdflib.datatype or _XSD + "string"))
    raise TypeError(f"{type(value).__name__} cannot be stored: {value!r}")


class Transaction:
    """Collects changes to one graph. Use it in a `with` block.

    The changes are written when the block ends, all or none of them. After an
    exception in the block nothing is written.
    """

    def __init__(
        self, store: Store, graph: str, author: str, reason: str | None
    ) -> None:
        self._store = store
        self._graph = graph
        self._author = author
        self._reason = reason
        self._steps: list[tuple[Any, ...]] | None = []
        self.summary: Summary | None = None
        """What was changed, available after the block."""

    def _add(self, *step: Any) -> None:
        if self._steps is None:
            raise SkogkattError("the transaction has ended")
        self._steps.append(step)

    def add(self, s: str, p: str, o: Value) -> None:
        """Adds a triple."""
        self._add("add", _iri(s), _iri(p), _to_native(o))

    def remove(self, s: str, p: str, o: Value) -> None:
        """Removes a triple. One that is not there is ignored."""
        self._add("remove", _iri(s), _iri(p), _to_native(o))

    def load(self, turtle: str) -> None:
        """Adds the triples of a Turtle document."""
        self._add("load", turtle)

    def unload(self, turtle: str) -> None:
        """Removes the triples of a Turtle document."""
        self._add("unload", turtle)

    def replace(self, turtle: str) -> None:
        """Makes the graph equal to a Turtle document."""
        self._add("replace", turtle)

    def replace_object(self, object: str, turtle: str) -> None:
        """Makes the triples about an object and its parts equal to a document."""
        self._add("replace_object", _iri(object)[1], turtle)

    def __enter__(self) -> Transaction:
        return self

    def __exit__(
        self,
        kind: type[BaseException] | None,
        error: BaseException | None,
        trace: TracebackType | None,
    ) -> None:
        steps, self._steps = self._steps, None
        if kind is None and steps is not None:
            native = self._store._native
            changed = native.change(self._graph, steps, self._author, self._reason)
            self.summary = Summary(*changed)


class Graph:
    """One data graph of a store."""

    def __init__(self, store: Store, iri: str) -> None:
        self._store = store
        self.iri = IRI(iri)

    def transaction(self, *, author: str, reason: str | None = None) -> Transaction:
        """Starts a transaction in the name of `author`, an IRI."""
        return Transaction(self._store, self.iri, _iri(author)[1], reason)

    def turtle(self) -> str:
        """The graph with its history as Turtle."""
        return self._store._native.turtle(self.iri)

    def reifier(self, s: str, p: str, o: Value) -> IRI | None:
        """The IRI for a current triple of a revisioned object.

        Other objects can use it as a value to refer to the triple.
        """
        found = self._store._native.reifier(self.iri, _iri(s), _iri(p), _to_native(o))
        return None if found is None else IRI(found)

    def origins(self, s: str, p: str, o: Value) -> list[Origin]:
        """Who added and removed a triple, one entry per period."""
        found = self._store._native.origins(self.iri, _iri(s), _iri(p), _to_native(o))
        return [
            Origin(
                IRI(reifier),
                IRI(valid_from),
                None if valid_until is None else IRI(valid_until),
                _activity(added),
                None if removed is None else _activity(removed),
            )
            for reifier, valid_from, valid_until, added, removed in found
        ]


class Store:
    """An open store. Only one process can open a directory at a time.

    After a fork, for example by `multiprocessing`, only the process that opened
    the store can use it.

    Inferences are computed after `infer_after` seconds without a change, and at
    the latest `infer_at_latest` seconds after the first one. With
    `infer_after=None` only `infer_now` computes them. The Turtle files in
    `export_directory` follow the same pattern.
    """

    def __init__(
        self,
        path: str | PathLike[str],
        *,
        ontology_files: Iterable[str | PathLike[str]] = (),
        shapes_files: Iterable[str | PathLike[str]] = (),
        shapes_graphs: Iterable[str] = (),
        infer_after: float | None = 30,
        infer_at_latest: float = 300,
        max_rounds: int = 16,
        export_directory: str | PathLike[str] | None = None,
        export_after: float | None = 30,
        export_at_latest: float = 300,
    ) -> None:
        for files in (ontology_files, shapes_files, shapes_graphs):
            if isinstance(files, (str, PathLike)):
                raise TypeError(f"expected a list, not {files!r}")
        self._native = NativeStore(
            fspath(path),
            [fspath(file) for file in ontology_files],
            [fspath(file) for file in shapes_files],
            [str(graph) for graph in shapes_graphs],
            infer_after,
            infer_at_latest,
            max_rounds,
            None if export_directory is None else fspath(export_directory),
            export_after,
            export_at_latest,
        )

    @staticmethod
    def rebuild(
        path: str | PathLike[str], export_directory: str | PathLike[str]
    ) -> None:
        """Creates a store in `path` from exported files, with its history."""
        NativeStore.rebuild(fspath(path), fspath(export_directory))

    def close(self) -> None:
        """Closes the store. Waits until other threads no longer use it.

        A signal handler that interrupted a query cannot close the store. If it
        raises an exception instead, the query ends with it.
        """
        self._native.close()

    def __enter__(self) -> Store:
        return self

    def __exit__(
        self,
        kind: type[BaseException] | None,
        error: BaseException | None,
        trace: TracebackType | None,
    ) -> None:
        self.close()

    def graph(self, iri: str) -> Graph:
        """The data graph with this IRI. It is created by the first change."""
        return Graph(self, _iri(iri)[1])

    def graphs(self) -> list[IRI]:
        """All graphs except the inferred ones."""
        return [IRI(iri) for iri in self._native.graphs()]

    def publish(
        self, objects: Iterable[str], *, author: str, reason: str | None = None
    ) -> None:
        """Publishes the open revisions of `objects` together."""
        if isinstance(objects, str):
            raise TypeError("expected a list of objects")
        names = [_iri(object)[1] for object in objects]
        self._native.publish(names, _iri(author)[1], reason)

    def revert(
        self, object: str, number: int, *, author: str, reason: str | None = None
    ) -> Summary:
        """Gives an object the state of an old revision, as a new change."""
        name = _iri(object)[1]
        return Summary(*self._native.revert(name, number, _iri(author)[1], reason))

    def query(self, sparql: str, *, timeout: float | None = None) -> Any:
        """Runs a SPARQL query.

        `SELECT` gives a `list[dict[str, Term]]` without unbound variables, `ASK`
        a `bool`, `CONSTRUCT` and `DESCRIBE` a Turtle document.

        The query ends with `QueryTimeout` after `timeout` seconds. A single
        large step, such as sorting millions of rows, is not interrupted.
        """
        result = self._native.query(sparql, timeout)
        if isinstance(result, (bool, str)):
            return result
        variables, rows = result
        return [
            {
                name: _from_native(term)
                for name, term in zip(variables, row)
                if term is not None
            }
            for row in rows
        ]

    def revisions(self, object: str) -> list[Revision]:
        """The revisions of an object, oldest first."""
        found = self._native.revisions(_iri(object)[1])
        return [Revision(IRI(iri), number, done) for iri, number, done in found]

    def state(self, object: str, number: int) -> list[Statement]:
        """The triples of an object and its parts in a revision."""
        return _statements(self._native.state(_iri(object)[1], number))

    def published_state(self, object: str) -> tuple[int, list[Statement]] | None:
        """The number and the triples of the last published revision."""
        found = self._native.published_state(_iri(object)[1])
        return None if found is None else (found[0], _statements(found[1]))

    def diff(self, object: str, old: int, new: int) -> Diff:
        """Compares two revisions."""
        removed, added = self._native.diff(_iri(object)[1], old, new)
        return Diff(_statements(removed), _statements(added))

    def status(self) -> Status:
        """The state of the inferences, with the last report."""
        return _status(self._native.status())

    def infer_now(self) -> Status:
        """Computes the inferences now and waits for the result."""
        return _status(self._native.infer_now())

    def export_now(self) -> None:
        """Writes the Turtle files now."""
        self._native.export_now()
