// ABOUTME: Verifies serialized public app state exposed by API responses.
// ABOUTME: Covers build metadata fields consumed by the frontend.
use semver::Version;

use crate::app::{config::Mode, state::Instance};

#[test]
fn instance_serializes_commit_id_with_version() {
    let instance = Instance {
        app_url: "http://localhost:6742".to_string(),
        terraform_default_repository: None,
        name: "Pkgly".to_string(),
        description: "Repository Server".to_string(),
        is_https: false,
        is_installed: true,
        version: Version::new(1, 2, 3),
        commit_id: Some("abc1234".to_string()),
        mode: Mode::Debug,
        password_rules: None,
        sso: None,
        oauth2: None,
    };

    let value = serde_json::to_value(instance).expect("instance should serialize");

    assert_eq!(value["version"], "1.2.3");
    assert_eq!(value["commit_id"], "abc1234");
}

#[test]
fn login_page_lists_builtin_jumpcloud_after_google_and_microsoft() {
    use crate::app::{config::OAuth2Settings, state::InstanceOAuth2Settings};

    let settings: OAuth2Settings = serde_json::from_value(serde_json::json!({
        "enabled": true,
        "google": {"client_id": "g", "client_secret": "s"},
        "microsoft": {"client_id": "m", "client_secret": "s"},
        "jumpcloud": {"client_id": "j", "client_secret": "s", "redirect_path": "/jc"},
        "generic_providers": [{"id": "company", "display_name": "Company", "enabled": true}]
    }))
    .unwrap();
    let listed: Vec<_> = InstanceOAuth2Settings::from(&settings)
        .providers
        .into_iter()
        .map(|p| (p.provider, p.display_name, p.redirect_path))
        .collect();
    assert_eq!(listed[0].0, "google");
    assert_eq!(listed[1].0, "microsoft");
    assert_eq!(
        listed[2],
        ("jumpcloud".into(), "JumpCloud".into(), Some("/jc".into()))
    );
    assert_eq!(listed[3].0, "company");
}
