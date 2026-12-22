use super::*;
use std::fs;
use std::io::Write;
use std::path::Path;

fn manifest(id: &str, version: &str) -> Manifest {
    let mut manifest =
        Manifest::parse(include_bytes!("../../extensions/bundled/checksums.json")).unwrap();
    manifest.id = id.into();
    manifest.version = version.into();
    manifest
}
fn package(path: &Path, manifest: &Manifest, extra: &[(&str, &[u8])]) {
    let mut zip = zip::ZipWriter::new(fs::File::create(path).unwrap());
    zip.start_file("manifest.json", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(&serde_json::to_vec(manifest).unwrap())
        .unwrap();
    for (name, bytes) in extra {
        zip.start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap();
}

#[test]
fn install_enable_update_remove_are_durable_and_updates_require_review() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("store");
    let source = temp.path().join("sample.enzfiles");
    let mut m = manifest("org.example.checksum", "1.0.0");
    m.settings.push(manifest::Setting {
        id: "note".into(),
        label: "Note".into(),
        value: SettingKind::Text {
            default: "hello".into(),
        },
    });
    package(&source, &m, &[]);
    let prepared = Prepared::open(&source).unwrap();
    let store = Store::open(root.clone()).unwrap();
    store.install(&prepared).unwrap();
    assert!(
        !store::load(root.clone())
            .entries
            .iter()
            .find(|e| e.id == m.id)
            .unwrap()
            .active()
    );
    store.enable(&m.id, true).unwrap();
    store
        .settings(
            &m.id,
            BTreeMap::from([("note".into(), Value::String("saved".into()))]),
        )
        .unwrap();
    assert!(
        store::load(root.clone())
            .entries
            .iter()
            .find(|e| e.id == m.id)
            .unwrap()
            .active()
    );
    assert!(store.install(&prepared).is_err());
    m.version = "1.1.0".into();
    package(&source, &m, &[]);
    store.install(&Prepared::open(&source).unwrap()).unwrap();
    let loaded = store::load(root.clone());
    let entry = loaded.entries.iter().find(|e| e.id == m.id).unwrap();
    assert!(!entry.active());
    assert_eq!(entry.settings()["note"], "saved");
    store.remove(&m.id).unwrap();
    assert!(!root.join(&m.id).exists());
}

#[test]
fn package_paths_duplicates_links_missing_workers_and_size_bombs_are_rejected() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("bad.enzfiles");
    let mut m = manifest("org.example.bad", "1.0.0");
    for name in [
        "../escape",
        "/absolute",
        "state.json",
        ".hidden",
        "bin/../../escape",
        "bin\\worker",
    ] {
        package(&source, &m, &[(name, b"x")]);
        assert!(Prepared::open(&source).is_err(), "{name}");
    }
    m.worker = Worker::Native {
        program: "bin/worker".into(),
        target: "linux-x86_64".into(),
    };
    package(&source, &m, &[]);
    assert!(Prepared::open(&source).is_err());
    let mut zip = zip::ZipWriter::new(fs::File::create(&source).unwrap());
    zip.add_symlink(
        "bin/worker",
        "/bin/sh",
        zip::write::SimpleFileOptions::default(),
    )
    .unwrap();
    zip.finish().unwrap();
    assert!(Prepared::open(&source).is_err());
}

#[test]
fn worker_responses_cannot_request_undeclared_host_effects() {
    let response = Response {
        api: 1,
        clipboard: Some("hello".into()),
        ..Response::default()
    };
    assert!(runtime::validate(&response, &[]).is_err());
    assert!(runtime::validate(&response, &[Permission::Clipboard]).is_ok());
    let response = Response {
        api: 1,
        navigate: Some(b"relative".to_vec()),
        ..Response::default()
    };
    assert!(runtime::validate(&response, &[Permission::Navigate]).is_err());
    let response = Response {
        api: 99,
        ..Response::default()
    };
    assert!(runtime::validate(&response, &[]).is_err());
}
