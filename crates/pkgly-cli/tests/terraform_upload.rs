use clap::Parser;
use pkgly_cli::cli::{Cli, Commands, PackageCommands, PackageUploadCommands};

#[test]
fn parses_terraform_upload_command_with_multiple_archives() {
    let cli = Cli::try_parse_from([
        "pkglyctl",
        "package",
        "upload",
        "terraform",
        "default/terraform-hosted",
        "acme",
        "example",
        "1.0.0",
        "--protocols",
        "5.0,6.0",
        "--archive",
        "terraform-provider-example_1.0.0_linux_amd64.zip",
        "--archive",
        "terraform-provider-example_1.0.0_darwin_arm64.zip",
        "--shasums",
        "terraform-provider-example_1.0.0_SHA256SUMS",
        "--signature",
        "terraform-provider-example_1.0.0_SHA256SUMS.sig",
        "--public-key",
        "publisher.asc",
    ])
    .expect("should parse terraform upload command");

    let Commands::Package(PackageCommands::Upload(PackageUploadCommands::Terraform {
        repository,
        namespace,
        provider_type,
        version,
        protocols,
        archives,
        shasums,
        signature,
        public_key,
    })) = cli.command
    else {
        panic!("expected Package Upload Terraform command");
    };

    assert_eq!(repository, "default/terraform-hosted");
    assert_eq!(namespace, "acme");
    assert_eq!(provider_type, "example");
    assert_eq!(version, "1.0.0");
    assert_eq!(protocols, "5.0,6.0");
    assert_eq!(archives.len(), 2);
    assert_eq!(
        shasums.to_str(),
        Some("terraform-provider-example_1.0.0_SHA256SUMS")
    );
    assert_eq!(
        signature.to_str(),
        Some("terraform-provider-example_1.0.0_SHA256SUMS.sig")
    );
    assert_eq!(public_key.to_str(), Some("publisher.asc"));
}

#[test]
fn rejects_terraform_upload_without_required_flags() {
    let result = Cli::try_parse_from([
        "pkglyctl",
        "package",
        "upload",
        "terraform",
        "default/terraform-hosted",
        "acme",
        "example",
        "1.0.0",
    ]);
    assert!(result.is_err());
}
