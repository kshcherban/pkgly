use std::io::{Cursor, Write};

use pgp::{
    composed::{
        Deserializable, KeyType, SecretKeyParamsBuilder, SignedPublicKey, SignedSecretKey,
        StandaloneSignature,
    },
    crypto::hash::HashAlgorithm,
    packet::{SignatureConfig, SignatureType},
    types::{KeyDetails, Password},
};
use rand::RngCore as _;
use semver::Version;
use sha2::{Digest, Sha256};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

use crate::repository::terraform::signing::{
    parse_canonical_archive_filename, parse_sha256sums, validate_provider_zip,
    verify_detached_signature_with_keys,
};

struct CompatRng;

impl rsa::rand_core::RngCore for CompatRng {
    fn next_u32(&mut self) -> u32 {
        rand::rng().next_u32()
    }
    fn next_u64(&mut self) -> u64 {
        rand::rng().next_u64()
    }
    fn fill_bytes(&mut self, dest: &mut [u8]) {
        rand::rng().fill_bytes(dest);
    }
    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rsa::rand_core::Error> {
        rand::rng().fill_bytes(dest);
        Ok(())
    }
}

impl rsa::rand_core::CryptoRng for CompatRng {}

fn build_test_zip(entry_name: &str, payload: &[u8]) -> Vec<u8> {
    let cursor = Cursor::new(Vec::new());
    let mut writer = ZipWriter::new(cursor);
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .unix_permissions(0o755);
    writer.start_file(entry_name, options).expect("start file");
    writer.write_all(payload).expect("write payload");
    writer.finish().expect("finish zip").into_inner()
}

fn generate_test_keypair() -> (SignedSecretKey, String) {
    let key_params = SecretKeyParamsBuilder::default()
        .key_type(KeyType::Ed25519Legacy)
        .can_certify(true)
        .can_sign(true)
        .primary_user_id("Test Publisher <test@example.com>".to_string())
        .build()
        .expect("build key params");
    let secret_key = key_params.generate(CompatRng).expect("generate secret key");
    let signed_secret = secret_key
        .sign(CompatRng, &Password::empty())
        .expect("self sign secret key");
    let signed_public: SignedPublicKey = signed_secret.clone().into();
    let armored = signed_public
        .to_armored_string(None.into())
        .expect("armor public key");
    (signed_secret, armored)
}

#[test]
fn parse_sha256sums_validates_entries_and_rejects_ambiguity() {
    let hash_a = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let hash_b = "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";
    let doc = format!(
        "{hash_a}  terraform-provider-example_1.0.0_linux_amd64.zip\n\
         {hash_b} *terraform-provider-example_1.0.0_darwin_arm64.zip\n\n"
    );

    let parsed = parse_sha256sums(doc.as_bytes()).expect("valid SHA256SUMS");
    assert_eq!(parsed.len(), 2);
    assert_eq!(
        parsed
            .get("terraform-provider-example_1.0.0_linux_amd64.zip")
            .map(String::as_str),
        Some(hash_a)
    );
    assert_eq!(
        parsed
            .get("terraform-provider-example_1.0.0_darwin_arm64.zip")
            .map(String::as_str),
        Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
    );

    // Duplicate filename (even identical hash) must be rejected as ambiguous.
    let dup = format!(
        "{hash_a}  terraform-provider-example_1.0.0_linux_amd64.zip\n\
         {hash_a}  terraform-provider-example_1.0.0_linux_amd64.zip\n"
    );
    assert!(parse_sha256sums(dup.as_bytes()).is_err());

    // Conflicting hash for duplicate filename.
    let conflict = format!(
        "{hash_a}  terraform-provider-example_1.0.0_linux_amd64.zip\n\
         {hash_b}  terraform-provider-example_1.0.0_linux_amd64.zip\n"
    );
    assert!(parse_sha256sums(conflict.as_bytes()).is_err());

    // Malformed hash or traversal path.
    assert!(
        parse_sha256sums(b"deadbeef  terraform-provider-example_1.0.0_linux_amd64.zip\n").is_err()
    );
    assert!(parse_sha256sums(format!("{hash_a}  ../evil.zip\n").as_bytes()).is_err());
    assert!(parse_sha256sums(b"").is_err());
}

#[test]
fn canonical_archive_filename_parsing() {
    let parsed =
        parse_canonical_archive_filename("terraform-provider-example_1.0.0_linux_amd64.zip")
            .expect("valid canonical filename");
    assert_eq!(parsed.provider_type, "example");
    assert_eq!(parsed.version, Version::parse("1.0.0").expect("semver"));
    assert_eq!(parsed.platform.os, "linux");
    assert_eq!(parsed.platform.arch, "amd64");

    assert!(
        parse_canonical_archive_filename("terraform-provider-example_v1.0.0_linux_amd64.zip")
            .is_err()
    );
    assert!(parse_canonical_archive_filename("example_1.0.0_linux_amd64.zip").is_err());
    assert!(
        parse_canonical_archive_filename("terraform-provider-example_1.0.0_linux_amd64.tar.gz")
            .is_err()
    );
    assert!(
        parse_canonical_archive_filename("../terraform-provider-example_1.0.0_linux_amd64.zip")
            .is_err()
    );
}

#[test]
fn validate_provider_zip_checks_executable_and_blocks_traversal() {
    let version = Version::parse("1.0.0").expect("semver");
    let valid_linux = build_test_zip("terraform-provider-example_v1.0.0", b"binary-bytes");
    let sha =
        validate_provider_zip(&valid_linux, "example", &version, "linux").expect("valid linux zip");
    assert_eq!(sha, format!("{:x}", Sha256::digest(&valid_linux)));

    let valid_win = build_test_zip("terraform-provider-example_v1.0.0.exe", b"exe-bytes");
    assert!(validate_provider_zip(&valid_win, "example", &version, "windows").is_ok());

    let missing_exec = build_test_zip("README.md", b"hello");
    assert!(validate_provider_zip(&missing_exec, "example", &version, "linux").is_err());

    let traversal = build_test_zip("../terraform-provider-example_v1.0.0", b"evil");
    assert!(validate_provider_zip(&traversal, "example", &version, "linux").is_err());

    assert!(validate_provider_zip(b"not a zip", "example", &version, "linux").is_err());
}

#[test]
fn detached_pgp_signature_verifies_exact_bytes_and_rejects_tampering() {
    let (secret_key, public_armor) = generate_test_keypair();
    let (_other_secret, other_public_armor) = generate_test_keypair();

    let payload = b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  terraform-provider-example_1.0.0_linux_amd64.zip\n";
    let config = SignatureConfig::v4(
        SignatureType::Binary,
        secret_key.primary_key.algorithm(),
        HashAlgorithm::Sha256,
    );
    let sig_packet = config
        .sign(&secret_key.primary_key, &Password::empty(), &payload[..])
        .expect("sign payload");
    let signature = StandaloneSignature::new(sig_packet);

    let mut sig_bytes = Vec::new();
    pgp::ser::Serialize::to_writer(&signature, &mut sig_bytes).expect("serialize binary sig");

    let expected_key_id = secret_key
        .primary_key
        .key_id()
        .to_string()
        .to_ascii_uppercase();
    let key = verify_detached_signature_with_keys(payload, &sig_bytes, &[public_armor.clone()])
        .expect("valid detached signature should verify");
    assert_eq!(key.key_id, expected_key_id);
    assert!(key.ascii_armor.contains("BEGIN PGP PUBLIC KEY BLOCK"));

    // Confirm binary signature parses back cleanly.
    assert!(StandaloneSignature::from_bytes(&sig_bytes[..]).is_ok());

    // Tampered payload fails.
    let tampered = b"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb  terraform-provider-example_1.0.0_linux_amd64.zip\n";
    assert!(
        verify_detached_signature_with_keys(tampered, &sig_bytes, &[public_armor.clone()]).is_err()
    );

    // Wrong key fails.
    assert!(
        verify_detached_signature_with_keys(payload, &sig_bytes, &[other_public_armor]).is_err()
    );

    // Malformed signature fails.
    assert!(verify_detached_signature_with_keys(payload, b"not-a-sig", &[public_armor]).is_err());
}

#[test]
fn accepts_terraform_protocol_suffix_on_provider_executable() {
    let v = Version::parse("3.2.3").unwrap();
    let zip = build_test_zip("terraform-provider-null_v3.2.3_x5", b"provider");
    assert!(validate_provider_zip(&zip, "null", &v, "linux").is_ok());
    let bad = build_test_zip("terraform-provider-null_v3.2.3_x5.txt", b"provider");
    assert!(validate_provider_zip(&bad, "null", &v, "linux").is_err());
}
