#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The WebAuthn relying party against a software authenticator that makes resident
//! (discoverable) P-256 passkeys. `webauthn-rs` verifies everything the authenticator
//! produces, so a bug in either side fails these tests.

use meshuptime_auth::passkey::{PasskeyError, PasskeyRp, PasskeySettings, RegisteredPasskey};
use meshuptime_domain::ids::UserId;
use meshuptime_testkit::VirtualAuthenticator;
use serde_json::{Value, json};
use url::Url;
use uuid::Uuid;

const ORIGIN: &str = "http://localhost:8080";

fn settings(rp_id: &str, origin: &str) -> PasskeySettings {
    PasskeySettings {
        rp_id: rp_id.into(),
        rp_name: "meshuptime".into(),
        origins: vec![Url::parse(origin).unwrap()],
        allow_subdomains: false,
    }
}

fn rp() -> PasskeyRp {
    PasskeyRp::new(&settings("localhost", ORIGIN)).unwrap()
}

fn user() -> UserId {
    UserId::from_uuid(Uuid::from_u128(0x0190_f3a0_5b6c_7d8e_9f00_1122_3344_5566))
}

fn enroll(rp: &PasskeyRp, va: &mut VirtualAuthenticator) -> RegisteredPasskey {
    let (options, state) = rp.start_registration(user(), "ada", "Ada", &[]).unwrap();
    let response = va.register(&options, ORIGIN).unwrap();
    rp.finish_registration(&response, &state).unwrap()
}

#[test]
fn register_then_sign_in_with_virtual_authenticator() {
    let rp = rp();
    let mut va = VirtualAuthenticator::new();
    let (options, state) = rp.start_registration(user(), "ada", "Ada", &[]).unwrap();
    let selection = &options["publicKey"]["authenticatorSelection"];
    assert_eq!(selection["residentKey"], "required", "{options}");
    assert_eq!(selection["requireResidentKey"], true);
    assert_eq!(options["publicKey"]["rp"]["id"], "localhost");
    let reg = rp
        .finish_registration(&va.register(&options, ORIGIN).unwrap(), &state)
        .unwrap();
    assert_eq!(va.credential_ids(), vec![reg.credential_id.clone()]);
    assert!(
        serde_json::from_str::<Value>(&reg.passkey_json)
            .unwrap()
            .is_object()
    );

    let (options, state) = rp.start_login().unwrap();
    assert_eq!(options["mediation"], "conditional", "{options}");
    let assertion = va.authenticate(&options, ORIGIN).unwrap();
    let (uid, cred) = rp.identify(&assertion).unwrap();
    assert_eq!(uid, user());
    assert_eq!(cred, reg.credential_id);
    rp.finish_login(&assertion, state, &reg.passkey_json)
        .unwrap();
}

#[test]
fn assertion_from_another_origin_is_rejected() {
    let rp = rp();
    let mut va = VirtualAuthenticator::new();
    let reg = enroll(&rp, &mut va);
    let (options, state) = rp.start_login().unwrap();
    let assertion = va
        .authenticate(&options, "http://evil.localhost:8080")
        .unwrap();
    let err = rp
        .finish_login(&assertion, state, &reg.passkey_json)
        .unwrap_err();
    assert!(matches!(err, PasskeyError::Verification(_)), "{err:?}");
}

#[test]
fn tampered_signature_is_rejected() {
    let rp = rp();
    let mut va = VirtualAuthenticator::new();
    let reg = enroll(&rp, &mut va);
    let (options, state) = rp.start_login().unwrap();
    va.tamper_next_signature();
    let assertion = va.authenticate(&options, ORIGIN).unwrap();
    assert!(matches!(
        rp.finish_login(&assertion, state, &reg.passkey_json),
        Err(PasskeyError::Verification(_))
    ));
}

#[test]
fn missing_user_verification_is_rejected() {
    let rp = rp();
    let mut va = VirtualAuthenticator::new();
    let reg = enroll(&rp, &mut va);
    va.set_user_verified(false);
    let (options, state) = rp.start_login().unwrap();
    let assertion = va.authenticate(&options, ORIGIN).unwrap();
    assert!(matches!(
        rp.finish_login(&assertion, state, &reg.passkey_json),
        Err(PasskeyError::Verification(_))
    ));
    // Registration without user verification fails too.
    let (options, state) = rp.start_registration(user(), "ada", "Ada", &[]).unwrap();
    let response = va.register(&options, ORIGIN).unwrap();
    assert!(matches!(
        rp.finish_registration(&response, &state),
        Err(PasskeyError::Verification(_))
    ));
}

#[test]
fn assertion_does_not_verify_against_another_passkey() {
    let rp = rp();
    let mut va = VirtualAuthenticator::new();
    let first = enroll(&rp, &mut va);
    let mut other = VirtualAuthenticator::new();
    let second = enroll(&rp, &mut other);
    let (options, state) = rp.start_login().unwrap();
    let assertion = va.authenticate(&options, ORIGIN).unwrap();
    assert!(
        rp.finish_login(&assertion, state, &second.passkey_json)
            .is_err()
    );
    let (options, state) = rp.start_login().unwrap();
    let assertion = va.authenticate(&options, ORIGIN).unwrap();
    rp.finish_login(&assertion, state, &first.passkey_json)
        .unwrap();
}

#[test]
fn login_state_is_bound_to_its_challenge() {
    let rp = rp();
    let mut va = VirtualAuthenticator::new();
    let reg = enroll(&rp, &mut va);
    let (options_a, _state_a) = rp.start_login().unwrap();
    let (_options_b, state_b) = rp.start_login().unwrap();
    let assertion = va.authenticate(&options_a, ORIGIN).unwrap();
    assert!(
        rp.finish_login(&assertion, state_b, &reg.passkey_json)
            .is_err()
    );
}

#[test]
fn excluded_credential_listed_in_options() {
    let rp = rp();
    let mut va = VirtualAuthenticator::new();
    let reg = enroll(&rp, &mut va);
    let (options, _) = rp
        .start_registration(
            user(),
            "ada",
            "Ada",
            std::slice::from_ref(&reg.credential_id),
        )
        .unwrap();
    let ids: Vec<&str> = options["publicKey"]["excludeCredentials"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec![reg.credential_id.as_str()]);
    assert!(
        va.register(&options, ORIGIN).is_err(),
        "authenticator honours the exclude list"
    );
}

#[test]
fn oversized_registration_is_rejected() {
    let rp = rp();
    let mut va = VirtualAuthenticator::new();
    va.set_credential_id_len(400);
    let (options, state) = rp.start_registration(user(), "ada", "Ada", &[]).unwrap();
    let response = va.register(&options, ORIGIN).unwrap();
    assert!(matches!(
        rp.finish_registration(&response, &state),
        Err(PasskeyError::TooLarge)
    ));
}

#[test]
fn garbage_payloads_are_malformed_not_panics() {
    let rp = rp();
    let (_, reg_state) = rp.start_registration(user(), "ada", "Ada", &[]).unwrap();
    for garbage in [
        json!({}),
        json!({"id": 1}),
        json!("x"),
        json!(null),
        json!([1, 2]),
    ] {
        assert!(matches!(
            rp.finish_registration(&garbage, &reg_state),
            Err(PasskeyError::Malformed)
        ));
        assert!(matches!(
            rp.identify(&garbage),
            Err(PasskeyError::Malformed)
        ));
        let (_, state) = rp.start_login().unwrap();
        assert!(matches!(
            rp.finish_login(&garbage, state, "{}"),
            Err(PasskeyError::Malformed)
        ));
    }
}

#[test]
fn config_rejects_rp_id_not_matching_origin() {
    assert!(matches!(
        PasskeyRp::new(&settings("example.com", "https://other.org")),
        Err(PasskeyError::Config(_))
    ));
    assert!(matches!(
        PasskeyRp::new(&PasskeySettings {
            origins: vec![],
            ..settings("localhost", ORIGIN)
        }),
        Err(PasskeyError::Config(_))
    ));
    assert_eq!(rp().rp_id(), "localhost");
}
