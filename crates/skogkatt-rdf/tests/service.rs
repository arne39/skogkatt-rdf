use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use skogkatt_rdf::export::ExportError;
use skogkatt_rdf::service::{Config, FailureKind, Service, ServiceError, Status, Timing};
use skogkatt_rdf::store::Store;
use skogkatt_rdf::turtle;

const PREFIXES: &str = r#"
PREFIX ex: <http://example.org/>
PREFIX sk: <https://w3id.org/skogkatt-rdf#>
PREFIX owl: <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX sh: <http://www.w3.org/ns/shacl#>
"#;
const PLANT: &str = "urn:g:plant";
const ARNE: &str = "http://example.org/arne";

const ONTOLOGY: &str = "ex:onto a owl:Ontology ; owl:imports <http://example.org/elsewhere> .
    ex:Pump rdfs:subClassOf ex:Device . ex:Device owl:disjointWith ex:Person .
    ex:serial a owl:FunctionalProperty . ex:hasPart a sk:PartProperty .";
const SHAPES: &str = "ex:shapes a owl:Ontology ; owl:imports <http://example.org/elsewhere> .
    ex:DeviceShape a sh:NodeShape ; sh:targetClass ex:Device ;
      sh:property ex:PowerShape ;
      sh:property [ sh:path ( ex:hasPart [ sh:inversePath ex:x ] ) ; sh:maxCount 0 ] ;
      sh:rule [ a sh:TripleRule ; sh:subject sh:this ; sh:predicate ex:checked ; sh:object true ] .
    ex:PowerShape sh:path ex:power ; sh:maxInclusive 10 ; sh:message 'too strong' .";

fn change(store: &Store, graph: &str, text: &str) {
    let data = turtle::parse(&format!("{PREFIXES}{text}")).unwrap();
    let mut tx = store.transaction(ARNE, None).unwrap();
    tx.replace_graph(graph, &data).unwrap();
    tx.commit().unwrap();
}

fn ask(service: &Service, pattern: &str) -> bool {
    let snapshot = service.store().snapshot().unwrap();
    let query = format!("{PREFIXES} ASK {{ {pattern} }}");
    match snapshot.query(&query).unwrap() {
        purrdf::SparqlResult::Boolean(answer) => answer,
        _ => unreachable!(),
    }
}

/// Files with the ontology and the shapes in `directory`.
fn config(directory: &Path) -> Config {
    let write = |name: &str, text: &str| {
        let path = directory.join(name);
        fs::write(&path, format!("{PREFIXES}{text}")).unwrap();
        vec![path]
    };
    Config {
        ontology_files: write("ontology.ttl", ONTOLOGY),
        shapes_files: write("shapes.ttl", SHAPES),
        ..Config::default()
    }
}

fn start(directory: &Path, config: Config) -> Service {
    Service::start(Store::open(directory.join("store")).unwrap(), config).unwrap()
}

fn wait(service: &Service, until: impl Fn(&Status) -> bool) -> Status {
    let start = Instant::now();
    loop {
        let status = service.status().unwrap();
        if until(&status) {
            return status;
        }
        assert!(start.elapsed() < Duration::from_secs(20), "{status:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

const DEVICE: &str = "GRAPH <urn:inferred:owl> { ex:p1 a ex:Device }";

#[test]
fn a_run_infers_and_reports_violations() {
    let dir = tempfile::tempdir().unwrap();
    let service = start(dir.path(), config(dir.path()));
    let empty = service.status().unwrap();
    assert!(empty.stale && empty.report.is_none());

    // Data may name shapes of its own. That must not stop the run.
    change(
        service.store(),
        PLANT,
        "ex:p1 a ex:Pump ; ex:power 12 ; ex:hasPart ex:m . ex:y ex:x ex:m .
        ex:doc sh:shapesGraph <http://example.org/elsewhere> .",
    );
    assert!(service.status().unwrap().stale);
    let status = service.infer_now().unwrap();
    assert!(!status.stale && !status.running);
    let report = status.report.unwrap();
    assert_eq!(report.failure, None);
    assert_eq!(report.conforms, Some(false));
    assert_eq!(report.violation_count, 2);
    let found = report.violations.iter().find(|v| v.value.is_some());
    let violation = found.unwrap();
    assert_eq!(violation.focus_node, "<http://example.org/p1>");
    assert_eq!(
        violation.path.as_deref(),
        Some("<http://example.org/power>")
    );
    assert!(violation.value.as_ref().unwrap().contains("12"));
    assert_eq!(violation.messages, ["too strong"]);
    assert!(violation.severity.ends_with("#Violation"));
    assert_eq!(violation.shape, "<http://example.org/PowerShape>");
    let other = report.violations.iter().find(|v| v.value.is_none());
    assert_eq!(
        other.unwrap().path.as_deref(),
        Some("(<http://example.org/hasPart>/^<http://example.org/x>)")
    );
    assert!(ask(&service, DEVICE));
    assert!(ask(
        &service,
        "GRAPH <urn:inferred:shacl> { ex:p1 ex:checked true }"
    ));
    // The files are input, not data.
    assert!(!ask(&service, "ex:Pump rdfs:subClassOf ex:Device"));

    change(service.store(), PLANT, "ex:p1 a ex:Pump ; ex:power 9 .");
    let report = service.infer_now().unwrap().report.unwrap();
    assert_eq!((report.conforms, report.violation_count), (Some(true), 0));
}

#[test]
fn a_contradiction_keeps_the_old_inferences_as_stale() {
    let dir = tempfile::tempdir().unwrap();
    let service = start(dir.path(), config(dir.path()));
    change(service.store(), PLANT, "ex:p1 a ex:Pump .");
    service.infer_now().unwrap();

    for (data, hint) in [
        ("ex:p1 a ex:Pump, ex:Person .", "p1"),
        (
            "ex:p1 a ex:Pump ; ex:serial 'A-7', 'B-8' .",
            "<http://example.org/p1> <http://example.org/serial> \"B-8\"",
        ),
    ] {
        change(service.store(), PLANT, data);
        let status = service.infer_now().unwrap();
        assert!(status.stale);
        let report = status.report.unwrap();
        let failure = report.failure.unwrap();
        assert_eq!(failure.kind, FailureKind::Contradiction);
        assert!(failure.message.contains(hint), "{}", failure.message);
        assert!(
            !failure.message.contains("urn:skogkatt"),
            "{}",
            failure.message
        );
        assert_eq!(report.conforms, None);
        assert!(ask(&service, DEVICE));
    }

    change(service.store(), PLANT, "ex:p2 a ex:Pump .");
    assert!(!service.infer_now().unwrap().stale);
    assert!(!ask(&service, DEVICE));
}

#[test]
fn unusable_rules_are_reported() {
    let dir = tempfile::tempdir().unwrap();
    let config = config(dir.path());
    let shapes = config.shapes_files[0].clone();
    let service = start(dir.path(), config);
    change(service.store(), PLANT, "ex:p1 a ex:Pump .");
    assert!(!service.infer_now().unwrap().stale);
    for text in [
        "not turtle",
        "<urn:s> a <http://www.w3.org/ns/shacl#NodeShape> ; <http://www.w3.org/ns/shacl#property> [ ] .",
    ] {
        fs::write(&shapes, text).unwrap();
        assert!(service.status().unwrap().stale);
        let status = service.infer_now().unwrap();
        assert!(status.stale);
        let failure = status.report.unwrap().failure.unwrap();
        assert_eq!(failure.kind, FailureKind::Rules, "{}", failure.message);
    }
    drop(service);
    let config = Config {
        ontology_files: vec![dir.path().join("none.ttl")],
        ..Config::default()
    };
    let store = Store::open(dir.path().join("store")).unwrap();
    let error = Service::start(store, config).err().unwrap();
    assert!(matches!(error, ServiceError::File { .. }));
}

#[test]
fn shapes_can_come_from_graphs_and_parts_from_files() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(dir.path());
    config.shapes_files.clear();
    config.shapes_graphs = vec!["urn:g:shapes".to_owned()];
    let service = start(dir.path(), config);
    change(service.store(), "urn:g:shapes", SHAPES);
    let object = "ex:p1 a sk:RevisionedObject, ex:Pump ; ex:hasPart ex:m . ex:m ex:kw 3 .";
    change(service.store(), PLANT, object);
    let snapshot = service.store().snapshot().unwrap();
    let state = snapshot.state("http://example.org/p1", 1).unwrap();
    assert_eq!(state.len(), 4, "the part belongs to the object");
    service.infer_now().unwrap();
    assert!(ask(
        &service,
        "GRAPH <urn:inferred:shacl> { ex:p1 ex:checked true }"
    ));
}

fn timing(quiet: u64, max_wait: u64) -> Option<Timing> {
    Some(Timing {
        quiet: Duration::from_millis(quiet),
        max_wait: Duration::from_millis(max_wait),
    })
}

#[test]
fn changes_are_processed_after_a_pause() {
    let dir = tempfile::tempdir().unwrap();
    let files = dir.path().join("files");
    let config = Config {
        inference: timing(300, 60_000),
        export: timing(100, 60_000),
        export_directory: Some(files.clone()),
        ..config(dir.path())
    };
    let service = start(dir.path(), config.clone());
    for _ in 0..5 {
        change(service.store(), PLANT, "ex:p1 a ex:Pump .");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(service.status().unwrap().report.is_none());
    let first = wait(&service, |status| !status.stale).report.unwrap();
    assert!(ask(&service, DEVICE));
    assert!(files.join("urn_g_plant.ttl").exists());

    // Without a change nothing is computed again, not even after a restart.
    drop(service);
    let service = start(dir.path(), config.clone());
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(service.status().unwrap().report.unwrap(), first);

    // What was left over is done after the next start.
    change(service.store(), PLANT, "ex:p2 a ex:Pump .");
    drop(service);
    let service = start(dir.path(), config);
    assert!(service.status().unwrap().stale);
    wait(&service, |status| !status.stale);
    assert!(!ask(&service, DEVICE));
    let text = fs::read_to_string(files.join("urn_g_plant.ttl")).unwrap();
    assert!(text.contains("p2") && !text.contains("p1"));
}

#[test]
fn constant_changes_do_not_postpone_forever() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        inference: timing(400, 1200),
        ..config(dir.path())
    };
    let service = start(dir.path(), config);
    let start = Instant::now();
    let mut n = 0;
    while service.status().unwrap().report.is_none() {
        n += 1;
        change(service.store(), PLANT, &format!("ex:p{n} a ex:Pump ."));
        std::thread::sleep(Duration::from_millis(50));
        assert!(start.elapsed() < Duration::from_secs(20));
    }
    assert!(start.elapsed() >= Duration::from_millis(1100));
}

#[test]
fn a_failed_export_is_reported_and_repeated() {
    let dir = tempfile::tempdir().unwrap();
    let files = dir.path().join("files");
    fs::write(&files, "a file in the way").unwrap();
    let config = Config {
        export: timing(50, 60_000),
        export_directory: Some(files.clone()),
        ..Config::default()
    };
    let service = start(dir.path(), config);
    change(service.store(), PLANT, "ex:p1 a ex:Pump .");
    wait(&service, |status| status.export_error.is_some());
    assert!(service.export_now().is_err());
    fs::remove_file(&files).unwrap();
    change(service.store(), PLANT, "ex:p2 a ex:Pump .");
    wait(&service, |status| status.export_error.is_none());
    service.export_now().unwrap();
    let text = fs::read_to_string(files.join("urn_g_plant.ttl")).unwrap();
    assert!(text.contains("p2"));

    let dir = tempfile::tempdir().unwrap();
    let service = start(dir.path(), Config::default());
    assert!(matches!(service.export_now(), Err(ServiceError::NoExport)));
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

#[test]
fn files_of_another_store_are_never_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let files = dir.path().join("files");
    let config = || Config {
        export: timing(50, 60_000),
        export_directory: Some(files.clone()),
        ..Config::default()
    };
    let service = start(dir.path(), config());
    change(service.store(), PLANT, "ex:p1 a ex:Pump .");
    service.export_now().unwrap();
    drop(service);
    let content = || {
        let entries = fs::read_dir(&files).unwrap().map(|e| e.unwrap().path());
        let mut content: Vec<_> = entries.map(|p| (p.clone(), fs::read(p).unwrap())).collect();
        content.sort();
        content
    };
    let before = content();

    // The data directory is lost, and a new store takes its place.
    fs::rename(dir.path().join("store"), dir.path().join("old")).unwrap();
    let service = start(dir.path(), config());
    wait(&service, |status| status.export_error.is_some());
    let error = service.export_now().unwrap_err();
    assert!(
        matches!(error, ServiceError::Export(ExportError::Foreign(_))),
        "{error}"
    );
    // It has the same number of changes as the files.
    change(service.store(), PLANT, "ex:p2 a ex:Pump .");
    assert!(service.export_now().is_err());
    assert_eq!(content(), before);
    drop(service);

    // A rebuilt store continues the files.
    fs::remove_dir_all(dir.path().join("store")).unwrap();
    drop(Store::rebuild(dir.path().join("store"), &files).unwrap());
    copy(&dir.path().join("store"), &dir.path().join("backup"));
    let service = start(dir.path(), config());
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(service.status().unwrap().export_error, None);
    assert_eq!(content(), before);
    change(service.store(), PLANT, "ex:p3 a ex:Pump .");
    service.export_now().unwrap();
    drop(service);

    // So does a restored backup, even after the same number of changes.
    fs::remove_dir_all(dir.path().join("store")).unwrap();
    fs::rename(dir.path().join("backup"), dir.path().join("store")).unwrap();
    let service = start(dir.path(), Config::default());
    change(service.store(), PLANT, "ex:p4 a ex:Pump .");
    drop(service);
    let service = start(dir.path(), config());
    let start = Instant::now();
    while !fs::read_to_string(files.join("urn_g_plant.ttl"))
        .unwrap()
        .contains("p4")
    {
        assert!(start.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(service.status().unwrap().export_error, None);
}

#[test]
fn a_failure_is_not_repeated_without_a_reason() {
    let dir = tempfile::tempdir().unwrap();
    let config = || Config {
        inference: timing(50, 60_000),
        ..config(dir.path())
    };
    let service = start(dir.path(), config());
    change(service.store(), PLANT, "ex:p1 a ex:Pump, ex:Person .");
    let first = wait(&service, |status| status.report.is_some());
    let first = first.report.unwrap();
    assert_eq!(
        first.failure.as_ref().unwrap().kind,
        FailureKind::Contradiction
    );
    drop(service);
    let service = start(dir.path(), config());
    std::thread::sleep(Duration::from_millis(500));
    let status = service.status().unwrap();
    assert!(status.stale);
    assert_eq!(status.report.unwrap(), first);
    drop(service);
    // Other limits are a reason.
    let mut changed = config();
    changed.inference_options.max_rounds = 5;
    let service = start(dir.path(), changed);
    wait(&service, |status| status.report.as_ref() != Some(&first));
}

#[test]
fn waiting_requests_share_a_computation() {
    let dir = tempfile::tempdir().unwrap();
    let service = start(dir.path(), config(dir.path()));
    let pumps: String = (0..3000).map(|n| format!("ex:p{n} a ex:Pump .")).collect();
    change(service.store(), PLANT, &pumps);
    let reports = std::sync::Mutex::new(std::collections::BTreeSet::new());
    std::thread::scope(|scope| {
        for _ in 0..12 {
            scope.spawn(|| {
                let report = service.infer_now().unwrap().report.unwrap();
                reports.lock().unwrap().insert(report.finished_at);
            });
        }
    });
    let count = reports.into_inner().unwrap().len();
    assert!(count <= 3, "{count} computations");
}

#[test]
fn unusual_settings_do_no_harm() {
    let dir = tempfile::tempdir().unwrap();
    let forever = Some(Timing {
        quiet: Duration::MAX,
        max_wait: Duration::MAX,
    });
    let config = Config {
        inference: forever,
        export: forever,
        export_directory: Some(dir.path().join("files")),
        ..config(dir.path())
    };
    let service = start(dir.path(), config);
    change(service.store(), PLANT, "ex:p1 a ex:Pump .");
    assert!(!service.infer_now().unwrap().stale);
    service.export_now().unwrap();
    drop(service);

    let config = Config {
        shapes_graphs: vec!["shapes".to_owned()],
        ..Config::default()
    };
    let store = Store::open(dir.path().join("store")).unwrap();
    assert!(Service::start(store, config).is_err());
}
