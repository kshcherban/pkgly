// ABOUTME: Unit tests for bounded tar.gz collection and role archive validation.
// ABOUTME: Covers malformed archives, traversal, unsafe symlinks, sparse headers, and metadata parsing.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::io::Write;

use flate2::{Compression, write::GzEncoder};
use serde_json::json;
use tar::{Builder, EntryType, Header};

use super::archive::{
    ArchiveError, MAX_PAX_HEADER_BYTES, MAX_UNCOMPRESSED_BYTES, validate_collection_archive,
    validate_role_archive,
};

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

fn append(builder: &mut Builder<Vec<u8>>, path: &str, content: &[u8]) {
    let mut header = Header::new_gnu();
    header.set_size(content.len() as u64);
    header.set_mode(0o644);
    header.set_entry_type(EntryType::Regular);
    header.set_cksum();
    builder.append_data(&mut header, path, content).unwrap();
}

fn append_symlink(builder: &mut Builder<Vec<u8>>, path: &str, target: &str) {
    let mut header = Header::new_gnu();
    header.set_size(0);
    header.set_mode(0o777);
    header.set_entry_type(EntryType::Symlink);
    builder.append_link(&mut header, path, target).unwrap();
}

fn tar_bytes(build: impl FnOnce(&mut Builder<Vec<u8>>)) -> Vec<u8> {
    let mut builder = Builder::new(Vec::new());
    build(&mut builder);
    let bytes = builder.into_inner().unwrap();
    gzip(&bytes)
}

fn write_temp(bytes: &[u8]) -> tempfile::NamedTempFile {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(bytes).unwrap();
    file.flush().unwrap();
    file
}

fn append_raw_tar_typed(out: &mut Vec<u8>, name: &str, content: &[u8], entry_type: EntryType) {
    let mut header = Header::new_gnu();
    let bytes = name.as_bytes();
    header.as_old_mut().name[..bytes.len()].copy_from_slice(bytes);
    header.set_size(content.len() as u64);
    header.set_mode(0o644);
    header.set_entry_type(entry_type);
    header.set_cksum();
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(content);
    let padding = (512 - content.len() % 512) % 512;
    out.extend(std::iter::repeat_n(0u8, padding));
}

fn append_raw_tar(out: &mut Vec<u8>, name: &str, content: &[u8]) {
    append_raw_tar_typed(out, name, content, EntryType::Regular);
}

fn raw_tar_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for (name, content) in entries {
        append_raw_tar(&mut bytes, name, content);
    }
    bytes.extend([0; 1024]);
    gzip(&bytes)
}

fn pax_record(key: &str, value: &str) -> Vec<u8> {
    let base = key.len() + value.len() + 3;
    let mut digits = 1usize;
    loop {
        let total = base + digits;
        let actual = total.to_string().len();
        if actual == digits {
            return format!("{total} {key}={value}\n").into_bytes();
        }
        digits = actual;
    }
}

fn collection_manifest(namespace: &str, name: &str, version: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "collection_info": {
            "namespace": namespace,
            "name": name,
            "version": version,
            "authors": ["Test"],
            "tags": ["test"],
            "description": "Demo collection",
            "dependencies": {"acme.dep": ">=1.0.0"}
        },
        "format": 1
    }))
    .unwrap()
}

fn collection_files_json() -> Vec<u8> {
    serde_json::to_vec(&json!({"files": [], "format": 1})).unwrap()
}

#[test]
fn validates_collection_manifest_and_dependencies() {
    let manifest = collection_manifest("acme", "demo", "1.2.3");
    let bytes = tar_bytes(|builder| {
        append(builder, "MANIFEST.json", &manifest);
        append(builder, "FILES.json", &collection_files_json());
        append(builder, "plugins/modules/demo.py", b"# module\n");
    });
    let file = write_temp(&bytes);
    let parsed = validate_collection_archive(file.path()).expect("valid collection");
    assert_eq!(parsed.namespace, "acme");
    assert_eq!(parsed.name, "demo");
    assert_eq!(parsed.version.to_string(), "1.2.3");
    assert_eq!(parsed.filename, "acme-demo-1.2.3.tar.gz");
    assert_eq!(
        parsed.collection_info["dependencies"]["acme.dep"],
        ">=1.0.0"
    );
}

#[test]
fn rejects_wrapped_collection_root_directory() {
    let manifest = collection_manifest("acme", "demo", "1.2.3");
    let bytes = tar_bytes(|builder| {
        append(builder, "acme-demo-1.2.3/MANIFEST.json", &manifest);
        append(
            builder,
            "acme-demo-1.2.3/FILES.json",
            &collection_files_json(),
        );
        append(builder, "acme-demo-1.2.3/README.md", b"readme");
    });
    let file = write_temp(&bytes);
    assert!(matches!(
        validate_collection_archive(file.path()),
        Err(ArchiveError::InvalidMetadata(_))
    ));
}

#[test]
fn requires_exact_root_collection_metadata_and_unique_entries() {
    let manifest = collection_manifest("acme", "demo", "1.2.3");
    let files_json = collection_files_json();
    let prefixed = raw_tar_bytes(&[
        ("./MANIFEST.json", &manifest),
        ("./FILES.json", &files_json),
        ("./plugins/modules/demo.py", b"# module\n"),
    ]);
    assert!(matches!(
        validate_collection_archive(write_temp(&prefixed).path()),
        Err(ArchiveError::InvalidMetadata(_))
    ));
    let duplicate_manifest = raw_tar_bytes(&[
        ("MANIFEST.json", &manifest),
        ("./MANIFEST.json", &manifest),
        ("FILES.json", &files_json),
    ]);
    assert!(matches!(
        validate_collection_archive(write_temp(&duplicate_manifest).path()),
        Err(ArchiveError::InvalidMetadata(_))
    ));
    let duplicate_files = raw_tar_bytes(&[
        ("MANIFEST.json", &manifest),
        ("FILES.json", &files_json),
        ("./FILES.json", &files_json),
    ]);
    assert!(matches!(
        validate_collection_archive(write_temp(&duplicate_files).path()),
        Err(ArchiveError::InvalidMetadata(_))
    ));
    let duplicate_exact_manifest = raw_tar_bytes(&[
        ("MANIFEST.json", &manifest),
        ("MANIFEST.json", &manifest),
        ("FILES.json", &files_json),
    ]);
    assert!(matches!(
        validate_collection_archive(write_temp(&duplicate_exact_manifest).path()),
        Err(ArchiveError::InvalidMetadata(_))
    ));
    let duplicate_exact_files = raw_tar_bytes(&[
        ("MANIFEST.json", &manifest),
        ("FILES.json", &files_json),
        ("FILES.json", &files_json),
    ]);
    assert!(matches!(
        validate_collection_archive(write_temp(&duplicate_exact_files).path()),
        Err(ArchiveError::InvalidMetadata(_))
    ));
    let missing_files = tar_bytes(|builder| {
        append(builder, "MANIFEST.json", &manifest);
    });
    assert!(matches!(
        validate_collection_archive(write_temp(&missing_files).path()),
        Err(ArchiveError::InvalidMetadata(_))
    ));
    let prefixed_only_files =
        raw_tar_bytes(&[("MANIFEST.json", &manifest), ("./FILES.json", &files_json)]);
    assert!(matches!(
        validate_collection_archive(write_temp(&prefixed_only_files).path()),
        Err(ArchiveError::InvalidMetadata(_))
    ));
    let bad_files = tar_bytes(|builder| {
        append(builder, "MANIFEST.json", &manifest);
        append(builder, "FILES.json", b"not-json");
    });
    assert!(matches!(
        validate_collection_archive(write_temp(&bad_files).path()),
        Err(ArchiveError::InvalidMetadata(_))
    ));
    let files_without_array = tar_bytes(|builder| {
        append(builder, "MANIFEST.json", &manifest);
        append(builder, "FILES.json", b"{\"format\":1,\"files\":\"bad\"}");
    });
    assert!(matches!(
        validate_collection_archive(write_temp(&files_without_array).path()),
        Err(ArchiveError::InvalidMetadata(_))
    ));
}

#[test]
fn allows_nested_manifest_and_files_json_when_root_metadata_exists() {
    let manifest = collection_manifest("community", "general", "14.1.0");
    let files_json = collection_files_json();
    let fixture_manifest = collection_manifest("testns", "testcoll", "0.0.1");
    let bytes = tar_bytes(|builder| {
        append(builder, "MANIFEST.json", &manifest);
        append(builder, "FILES.json", &files_json);
        append(
            builder,
            "tests/integration/targets/lookup_collection_version/collections/ansible_collections/testns/testcoll/FILES.json",
            b"{\"format\":1,\"files\":[]}",
        );
        append(
            builder,
            "tests/integration/targets/lookup_collection_version/collections/ansible_collections/testns/testcoll/MANIFEST.json",
            &fixture_manifest,
        );
    });
    let file = write_temp(&bytes);
    let parsed = validate_collection_archive(file.path())
        .expect("nested test fixture MANIFEST.json and FILES.json must be allowed");
    assert_eq!(parsed.namespace, "community");
    assert_eq!(parsed.name, "general");
    assert_eq!(parsed.version.to_string(), "14.1.0");
    assert_eq!(parsed.filename, "community-general-14.1.0.tar.gz");
}

#[test]
fn allows_git_archive_pax_global_header_comment() {
    let mut raw_tar = Vec::new();
    let pax_comment = b"52 comment=0123456789abcdef0123456789abcdef01234567\n";
    assert_eq!(pax_comment.len(), 52);
    append_raw_tar_typed(
        &mut raw_tar,
        "pax_global_header",
        pax_comment,
        EntryType::XGlobalHeader,
    );
    append_raw_tar(
        &mut raw_tar,
        "MANIFEST.json",
        &collection_manifest("geerlingguy", "apache", "4.2.1"),
    );
    append_raw_tar(&mut raw_tar, "FILES.json", &collection_files_json());
    append_raw_tar(&mut raw_tar, "tasks/main.yml", b"- debug: msg=ok\n");
    let archive = write_temp(&gzip(&raw_tar));
    let parsed =
        validate_collection_archive(archive.path()).expect("PAX global comment must be allowed");
    assert_eq!(parsed.namespace, "geerlingguy");
    assert_eq!(parsed.name, "apache");
    assert_eq!(parsed.version.to_string(), "4.2.1");
}

#[test]
fn allows_git_archive_pax_global_comment_in_role_archive() {
    let mut raw_tar = Vec::new();
    append_raw_tar_typed(
        &mut raw_tar,
        "pax_global_header",
        &pax_record("comment", "0123456789abcdef0123456789abcdef01234567"),
        EntryType::XGlobalHeader,
    );
    append_raw_tar(
        &mut raw_tar,
        "acme.demo/meta/main.yml",
        b"galaxy_info:\n  description: PAX role\ndependencies: []\n",
    );
    append_raw_tar(
        &mut raw_tar,
        "acme.demo/tasks/main.yml",
        b"- debug: msg=ok\n",
    );
    let archive = write_temp(&gzip(&raw_tar));
    let parsed = validate_role_archive(archive.path()).expect("role PAX global comment allowed");
    assert_eq!(parsed.description.as_deref(), Some("PAX role"));
}

#[test]
fn rejects_unsafe_pax_global_overrides_and_malformed_records() {
    for key in [
        "path",
        "linkpath",
        "size",
        "GNU.sparse.name",
        "SCHILY.xattr.user.test",
    ] {
        let mut raw_tar = Vec::new();
        append_raw_tar_typed(
            &mut raw_tar,
            "pax_global_header",
            &pax_record(key, "../../escape"),
            EntryType::XGlobalHeader,
        );
        append_raw_tar(
            &mut raw_tar,
            "MANIFEST.json",
            &collection_manifest("acme", "demo", "1.0.0"),
        );
        append_raw_tar(&mut raw_tar, "FILES.json", &collection_files_json());
        let archive = write_temp(&gzip(&raw_tar));
        assert!(
            matches!(
                validate_collection_archive(archive.path()),
                Err(ArchiveError::UnsafePath(_))
            ),
            "PAX global key {key} must be rejected"
        );
    }

    let mut malformed_tar = Vec::new();
    append_raw_tar_typed(
        &mut malformed_tar,
        "pax_global_header",
        b"not a pax record",
        EntryType::XGlobalHeader,
    );
    append_raw_tar(
        &mut malformed_tar,
        "MANIFEST.json",
        &collection_manifest("acme", "demo", "1.0.0"),
    );
    append_raw_tar(&mut malformed_tar, "FILES.json", &collection_files_json());
    let malformed = write_temp(&gzip(&malformed_tar));
    assert!(matches!(
        validate_collection_archive(malformed.path()),
        Err(ArchiveError::Malformed(_))
    ));

    let mut oversized_tar = Vec::new();
    let mut header = Header::new_gnu();
    let name = b"pax_global_header";
    header.as_old_mut().name[..name.len()].copy_from_slice(name);
    header.set_size(MAX_PAX_HEADER_BYTES + 1);
    header.set_mode(0o644);
    header.set_entry_type(EntryType::XGlobalHeader);
    header.set_cksum();
    oversized_tar.extend_from_slice(header.as_bytes());
    oversized_tar.resize(oversized_tar.len() + 1024, 0);
    let oversized = write_temp(&gzip(&oversized_tar));
    assert!(matches!(
        validate_collection_archive(oversized.path()),
        Err(ArchiveError::TooLarge(_))
    ));
}

#[test]
fn validates_real_role_layout_and_metadata() {
    let bytes = tar_bytes(|builder| {
        append(
            builder,
            "acme.demo/meta/main.yml",
            b"galaxy_info:\n  description: Demo role\ndependencies:\n  - acme.other\n",
        );
        append(builder, "acme.demo/tasks/main.yml", b"- debug: msg=hi\n");
    });
    let file = write_temp(&bytes);
    let parsed = validate_role_archive(file.path()).expect("valid role");
    assert_eq!(parsed.description.as_deref(), Some("Demo role"));
    assert_eq!(parsed.dependencies.unwrap()[0], "acme.other");
}

#[test]
fn rejects_malformed_missing_metadata_and_traversal() {
    let malformed = write_temp(b"not a gzip archive");
    assert!(matches!(
        validate_collection_archive(malformed.path()),
        Err(ArchiveError::Malformed(_) | ArchiveError::Io(_))
    ));
    let no_manifest = write_temp(&tar_bytes(|builder| {
        append(builder, "FILES.json", &collection_files_json());
        append(builder, "README.md", b"missing manifest");
    }));
    assert!(matches!(
        validate_collection_archive(no_manifest.path()),
        Err(ArchiveError::InvalidMetadata(_))
    ));
    let mut raw_traversal = Vec::new();
    append_raw_tar(
        &mut raw_traversal,
        "MANIFEST.json",
        &collection_manifest("acme", "demo", "1.0.0"),
    );
    append_raw_tar(&mut raw_traversal, "FILES.json", &collection_files_json());
    append_raw_tar(&mut raw_traversal, "../evil.txt", b"escape");
    let traversal = write_temp(&gzip(&raw_traversal));
    assert!(matches!(
        validate_collection_archive(traversal.path()),
        Err(ArchiveError::UnsafePath(_))
    ));
    let no_meta = write_temp(&tar_bytes(|builder| {
        append(builder, "tasks/main.yml", b"- debug: msg=hi\n");
    }));
    assert!(matches!(
        validate_role_archive(no_meta.path()),
        Err(ArchiveError::InvalidMetadata(_))
    ));
}

#[test]
fn rejects_unsafe_symlinks_sparse_entries_and_oversized_archives() {
    let symlink_escape = write_temp(&tar_bytes(|builder| {
        append(
            builder,
            "MANIFEST.json",
            &collection_manifest("acme", "demo", "1.0.0"),
        );
        append(builder, "FILES.json", &collection_files_json());
        append_symlink(builder, "plugins/escape", "../../outside");
    }));
    assert!(matches!(
        validate_collection_archive(symlink_escape.path()),
        Err(ArchiveError::UnsafePath(_))
    ));

    let mut raw_tar = Vec::new();
    let mut header = Header::new_gnu();
    header.set_path("MANIFEST.json").unwrap();
    header.set_size(0);
    header.set_entry_type(EntryType::GNUSparse);
    header.set_cksum();
    raw_tar.extend_from_slice(header.as_bytes());
    raw_tar.resize(raw_tar.len() + 1024, 0);
    let sparse = write_temp(&gzip(&raw_tar));
    assert!(matches!(
        validate_collection_archive(sparse.path()),
        Err(ArchiveError::Malformed(_) | ArchiveError::UnsafePath(_))
    ));

    let mut raw_tar = Vec::new();
    let mut header = Header::new_gnu();
    header.set_path("MANIFEST.json").unwrap();
    header.set_size(MAX_UNCOMPRESSED_BYTES + 1);
    header.set_entry_type(EntryType::Regular);
    header.set_mode(0o644);
    header.set_cksum();
    raw_tar.extend_from_slice(header.as_bytes());
    raw_tar.resize(raw_tar.len() + 1024, 0);
    let huge_uncompressed = write_temp(&gzip(&raw_tar));
    assert!(matches!(
        validate_collection_archive(huge_uncompressed.path()),
        Err(ArchiveError::TooLarge(_))
    ));

    let mut huge_compressed = tempfile::NamedTempFile::new().unwrap();
    huge_compressed
        .as_file_mut()
        .set_len(super::archive::MAX_ARTIFACT_BYTES + 1)
        .unwrap();
    assert!(matches!(
        validate_collection_archive(huge_compressed.path()),
        Err(ArchiveError::TooLarge(_))
    ));
}
