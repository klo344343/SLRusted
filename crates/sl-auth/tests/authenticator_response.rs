use sl_auth::authenticator::{AuthenticatorResponse, parse_legacy_response};

#[test]
fn failed_response_cannot_grant_verification_or_schedule_actions_and_revocations() {
    let response = AuthenticatorResponse::parse(
        r#"{"success":false,"verified":true,"error":"denied","token":"test-secret",
        "verificationChallenge":"challenge","verificationResponse":"response",
        "actions":["Restart"],"messages":["message"],"authAccepted":["a@steam"],
        "authRejected":[{"Id":"b@steam","Reason":"revoked"}]}"#,
    )
    .unwrap();
    let effects = response.effects();
    assert!(!effects.verified);
    assert!(!effects.new_token);
    assert!(effects.actions.is_empty());
    assert!(effects.messages.is_empty());
    assert!(effects.auth_accepted.is_empty());
    assert!(effects.auth_rejected.is_empty());
    assert_eq!(effects.error.as_deref(), Some("denied"));
    assert_eq!(
        effects.verification,
        Some(("challenge".into(), "response".into()))
    );
}

#[test]
fn successful_revocation_and_actions_are_only_data() {
    let response = AuthenticatorResponse::parse(
        r#"{"success":true,"verified":false,"actions":["RefreshKey"],
        "authRejected":[{"Id":"b@steam","Reason":"revoked"}]}"#,
    )
    .unwrap();
    let effects = response.effects();
    assert!(!effects.verified);
    assert_eq!(effects.actions, ["RefreshKey"]);
    assert_eq!(effects.auth_rejected[0].id, "b@steam");
    assert!(AuthenticatorResponse::parse("{broken").is_err());
}

#[test]
fn legacy_response_only_uses_the_first_matching_action() {
    let effects = parse_legacy_response(":Restart::RoundRestart:");
    assert!(effects.verified);
    assert_eq!(effects.actions, ["Restart"]);
    let message = parse_legacy_response(":Message - hi::::GetContactAddress:");
    assert_eq!(message.message.as_deref(), Some("hi"));
    assert!(message.actions.is_empty());
    let malformed = parse_legacy_response(":Message - missing delimiter");
    assert!(!malformed.verified);
    assert!(malformed.error.is_some());
    assert!(!parse_legacy_response("Server is not verified.").verified);
}
