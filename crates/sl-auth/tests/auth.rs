//! Player authentication after connecting, with a stand-in Central Server key signing tokens in
//! the game's format, and the live Central Server key download (ignored by default).

use base64::Engine;
use chrono::{DateTime, Duration, Utc};
use sl_auth::auth::{AuthContext, AuthError, AuthResponse, authenticate};
use sl_auth::central::{CentralConfig, select_and_fetch_token_key};
use sl_auth::token::{SignedToken, TokenError};
use sl_crypto::{EcdhKeys, SigningKey};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

struct Client {
    key: SigningKey,
    ecdh: EcdhKeys,
}

impl Client {
    fn new() -> Self {
        Self {
            key: SigningKey::generate(),
            ecdh: EcdhKeys::generate(),
        }
    }

    fn public_key_hash(&self) -> String {
        AuthResponse {
            public_key_pem: self.key.public_key_pem(),
            ..response_template()
        }
        .public_key_hash()
    }
}

fn response_template() -> AuthResponse {
    AuthResponse {
        signed_auth_token: None,
        signed_badge_token: None,
        public_key_pem: String::new(),
        ecdh_public_key: None,
        ecdh_public_key_signature: None,
        do_not_track: false,
        hide_badge: false,
    }
}

/// A token as the Central Server issues it (field names as Utf8Json writes them).
fn token_json(
    client: &Client,
    now: DateTime<Utc>,
    edit: impl FnOnce(&mut serde_json::Value),
) -> serde_json::Value {
    let mut t = serde_json::json!({
        "RequestIp": "203.0.113.5",
        "Asn": 64500,
        "GlobalBan": "NO",
        "VacSession": null,
        "DoNotTrack": false,
        "SkipIpCheck": false,
        "BypassBans": false,
        "BypassGeoRestrictions": false,
        "BypassWhitelists": false,
        "GlobalBadge": false,
        "PrivateBetaOwnership": false,
        "SyncHashed": true,
        "PublicKey": client.public_key_hash(),
        "Challenge": "challenge-abc",
        "PlayerId": 7,
        "GameVersion": "15.0.0",
        "UserId": "76561198000000000@steam$salty",
        "Nickname": B64.encode("Zażółć"),
        "IssuanceTime": (now - Duration::minutes(1)).to_rfc3339(),
        "ExpirationTime": (now + Duration::minutes(10)).to_rfc3339(),
        "Usage": "Authentication",
        "IssuedBy": "test-central",
        "Serial": "SERIAL-1",
        "TestSignature": false,
        "TokenVersion": 2,
    });
    edit(&mut t);
    t
}

fn sign_token(central: &SigningKey, json: &serde_json::Value) -> SignedToken {
    let token = B64.encode(json.to_string());
    let signature = B64.encode(central.sign(&token));
    SignedToken { token, signature }
}

fn response(client: &Client, signed: SignedToken) -> AuthResponse {
    let ecdh_pem = client.ecdh.public_key_pem();
    AuthResponse {
        signed_auth_token: Some(signed),
        public_key_pem: client.key.public_key_pem(),
        ecdh_public_key_signature: Some(client.key.sign(&ecdh_pem)),
        ecdh_public_key: Some(ecdh_pem),
        ..response_template()
    }
}

fn no_bans(_: &str) -> bool {
    false
}

struct Setup {
    central: SigningKey,
    central_key: sl_crypto::PublicKey,
    client: Client,
    server_ecdh: EcdhKeys,
    now: DateTime<Utc>,
}

impl Setup {
    fn new() -> Self {
        let central = SigningKey::generate();
        let central_key = central.public_key();
        Self {
            central,
            central_key,
            client: Client::new(),
            server_ecdh: EcdhKeys::generate(),
            now: Utc::now(),
        }
    }

    fn run<'s>(
        &'s self,
        edit_token: impl FnOnce(&mut serde_json::Value),
        edit_ctx: impl FnOnce(&mut AuthContext<'s>),
    ) -> Result<sl_auth::auth::Authenticated, AuthError> {
        self.run_with_response(edit_token, edit_ctx, |_| {})
    }

    fn run_with_response<'s>(
        &'s self,
        edit_token: impl FnOnce(&mut serde_json::Value),
        edit_ctx: impl FnOnce(&mut AuthContext<'s>),
        edit_response: impl FnOnce(&mut AuthResponse),
    ) -> Result<sl_auth::auth::Authenticated, AuthError> {
        let signed = sign_token(
            &self.central,
            &token_json(&self.client, self.now, edit_token),
        );
        let mut response = response(&self.client, signed);
        edit_response(&mut response);
        let key = &self.central_key;
        let mut ctx: AuthContext<'s> = AuthContext {
            challenge: "challenge-abc",
            player_id: 7,
            server_version: (15, 0, 0),
            preauth_user_id: Some("76561198000000000@steam"),
            fast_reload: false,
            token_key: key,
            now: self.now,
            test_server: false,
            verified: false,
            use_global_bans: true,
            global_mutes_voicechat: true,
            global_mutes_intercom: true,
            client_address: "203.0.113.5",
            enforce_same_ip: true,
            skip_enforcement_for_local: true,
            ecdh: Some(&self.server_ecdh),
            is_user_banned: &no_bans,
        };
        edit_ctx(&mut ctx);
        authenticate(&response, &ctx)
    }
}

#[test]
fn successful_authentication_sets_up_the_encrypted_channel() {
    let s = Setup::new();
    let a = s.run(|_| {}, |_| {}).expect("authenticated");
    assert_eq!(a.user_id, "76561198000000000@steam");
    assert_eq!(a.nickname, "Zażółć");
    assert_eq!(a.token.serial, "SERIAL-1");
    let server_key = a.encryption_key.expect("ECDH exchange");
    let client_key = s
        .client
        .ecdh
        .derive_key(&s.server_ecdh.public_key_pem())
        .unwrap();
    assert_eq!(
        server_key, client_key,
        "both ends derive the same channel key"
    );
}

#[test]
fn configured_encryption_requires_a_usable_peer_key() {
    let s = Setup::new();
    let result = s.run_with_response(
        |_| {},
        |_| {},
        |response| {
            let invalid = "invalid key".to_owned();
            response.ecdh_public_key_signature = Some(s.client.key.sign(&invalid));
            response.ecdh_public_key = Some(invalid);
        },
    );
    assert_eq!(
        result.expect_err("incomplete key exchange was accepted"),
        AuthError::EcdhKey
    );
}

#[test]
fn global_mutes_are_independent_of_global_ban_enforcement() {
    let setup = Setup::new();
    for kind in ["M1", "M2"] {
        let auth = setup
            .run(
                |token| token["GlobalBan"] = kind.into(),
                |ctx| ctx.use_global_bans = false,
            )
            .unwrap();
        assert_eq!(auth.global_mute.as_deref(), Some(kind));
    }
}

#[test]
fn global_mute_channels_follow_their_own_policy() {
    let setup = Setup::new();
    for (kind, voicechat, intercom) in [("M1", false, true), ("M2", true, false)] {
        for verified in [false, true] {
            let auth = setup
                .run(
                    |token| token["GlobalBan"] = kind.into(),
                    |ctx| {
                        ctx.global_mutes_voicechat = voicechat;
                        ctx.global_mutes_intercom = intercom;
                        ctx.verified = verified;
                    },
                )
                .unwrap();
            assert_eq!(auth.global_mute.as_deref(), verified.then_some(kind));
        }
    }
}

#[test]
fn token_validation() {
    let s = Setup::new();
    let err = |e: Result<sl_auth::auth::Authenticated, AuthError>| e.expect_err("rejected");

    // Signed by someone else.
    let forged = sign_token(
        &SigningKey::generate(),
        &token_json(&s.client, s.now, |_| {}),
    );
    let key = s.central.public_key();
    let no_bans = |_: &str| false;
    let ctx = AuthContext {
        challenge: "challenge-abc",
        player_id: 7,
        server_version: (15, 0, 0),
        preauth_user_id: Some("76561198000000000@steam"),
        fast_reload: false,
        token_key: &key,
        now: s.now,
        test_server: false,
        verified: false,
        use_global_bans: true,
        global_mutes_voicechat: true,
        global_mutes_intercom: true,
        client_address: "203.0.113.5",
        enforce_same_ip: true,
        skip_enforcement_for_local: true,
        ecdh: None,
        is_user_banned: &no_bans,
    };
    assert_eq!(
        authenticate(&response(&s.client, forged), &ctx).err(),
        Some(AuthError::Token(TokenError::Signature(
            "Authentication".into()
        )))
    );

    assert_eq!(
        err(s.run(|t| t["TokenVersion"] = 1.into(), |_| {})),
        AuthError::Token(TokenError::Version(1))
    );
    assert!(matches!(
        err(s.run(|t| t["Usage"] = "Badge request".into(), |_| {})),
        AuthError::Token(TokenError::Usage { .. })
    ));
    let past = (s.now - Duration::minutes(1)).to_rfc3339();
    assert_eq!(
        err(s.run(|t| t["ExpirationTime"] = past.into(), |_| {})),
        AuthError::Token(TokenError::Expired("Authentication".into()))
    );
    let future = (s.now + Duration::minutes(30)).to_rfc3339();
    assert_eq!(
        err(s.run(|t| t["IssuanceTime"] = future.into(), |_| {})),
        AuthError::Token(TokenError::NotYetIssued("Authentication".into()))
    );
    assert_eq!(
        err(s.run(|t| t["TestSignature"] = true.into(), |_| {})),
        AuthError::Token(TokenError::TestOnly("Authentication".into()))
    );
    assert!(
        s.run(
            |t| t["TestSignature"] = true.into(),
            |c| c.test_server = true
        )
        .is_ok()
    );
}

#[test]
fn response_checks() {
    let s = Setup::new();
    let err = |e: Result<sl_auth::auth::Authenticated, AuthError>| e.expect_err("rejected");
    assert_eq!(
        err(s.run(|_| {}, |c| c.challenge = "other")),
        AuthError::Challenge
    );
    assert_eq!(
        err(s.run(|t| t["PublicKey"] = "AAAA".into(), |_| {})),
        AuthError::PublicKeyHash
    );
    assert_eq!(
        err(s.run(|_| {}, |c| c.player_id = 8)),
        AuthError::PlayerId { ours: 8, theirs: 7 }
    );
    assert!(matches!(
        err(s.run(|t| t["GameVersion"] = "14.9.9".into(), |_| {})),
        AuthError::Version { .. }
    ));
    assert!(s.run(|t| t["GameVersion"] = "15.1".into(), |_| {}).is_ok());
    assert!(
        s.run(|t| t["GameVersion"] = serde_json::Value::Null, |_| {})
            .is_ok()
    );
    assert_eq!(
        err(s.run(|_| {}, |c| c.preauth_user_id = Some("someone@else"))),
        AuthError::PreauthMismatch
    );
    assert_eq!(
        err(s.run(|_| {}, |c| c.preauth_user_id = None)),
        AuthError::PreauthMismatch
    );
    assert!(
        s.run(
            |_| {},
            |c| {
                c.preauth_user_id = None;
                c.fast_reload = true;
            }
        )
        .is_ok()
    );

    // ECDH key not signed by the client's key.
    let signed = sign_token(&s.central, &token_json(&s.client, s.now, |_| {}));
    let mut bad = response(&s.client, signed);
    bad.ecdh_public_key_signature =
        Some(SigningKey::generate().sign(bad.ecdh_public_key.as_ref().unwrap()));
    let key = s.central.public_key();
    let no_bans = |_: &str| false;
    let ctx = AuthContext {
        challenge: "challenge-abc",
        player_id: 7,
        server_version: (15, 0, 0),
        preauth_user_id: Some("76561198000000000@steam"),
        fast_reload: false,
        token_key: &key,
        now: s.now,
        test_server: false,
        verified: false,
        use_global_bans: true,
        global_mutes_voicechat: true,
        global_mutes_intercom: true,
        client_address: "203.0.113.5",
        enforce_same_ip: true,
        skip_enforcement_for_local: true,
        ecdh: None,
        is_user_banned: &no_bans,
    };
    assert_eq!(
        authenticate(&bad, &ctx).err(),
        Some(AuthError::EcdhSignature)
    );
    bad.ecdh_public_key = None;
    assert_eq!(authenticate(&bad, &ctx).err(), Some(AuthError::NoEcdh));
}

#[test]
fn bans_and_ip_enforcement() {
    let s = Setup::new();
    let err = |e: Result<sl_auth::auth::Authenticated, AuthError>| e.expect_err("rejected");
    let banned = |u: &str| u == "76561198000000000@steam";
    assert_eq!(
        err(s.run(|_| {}, |c| c.is_user_banned = &banned)),
        AuthError::Banned
    );
    // BypassBans only on verified servers.
    assert_eq!(
        err(s.run(
            |t| t["BypassBans"] = true.into(),
            |c| c.is_user_banned = &banned
        )),
        AuthError::Banned
    );
    assert!(
        s.run(
            |t| t["BypassBans"] = true.into(),
            |c| {
                c.is_user_banned = &banned;
                c.verified = true;
            }
        )
        .is_ok()
    );

    assert_eq!(
        err(s.run(|t| t["GlobalBan"] = "Cheating".into(), |_| {})),
        AuthError::GloballyBanned("Cheating".into())
    );
    assert!(
        s.run(
            |t| t["GlobalBan"] = "Cheating".into(),
            |c| c.use_global_bans = false
        )
        .is_ok()
    );
    assert_eq!(
        s.run(|t| t["GlobalBan"] = "M1".into(), |_| {})
            .unwrap()
            .global_mute
            .as_deref(),
        Some("M1")
    );

    assert_eq!(
        err(s.run(|_| {}, |c| c.client_address = "198.51.100.9")),
        AuthError::IpMismatch
    );
    assert!(
        s.run(|_| {}, |c| c.client_address = "192.168.1.20").is_ok(),
        "local addresses are exempt"
    );
    assert!(
        s.run(
            |t| t["SkipIpCheck"] = true.into(),
            |c| c.client_address = "198.51.100.9"
        )
        .is_ok()
    );
    assert!(
        s.run(|_| {}, |c| c.client_address = "2001:db8::1").is_ok(),
        "different families are not compared"
    );
}

/// Downloads the real token key from the Central Server and checks it against the master key
/// extracted from the game (`data/schema/schema.json`). Run with `--ignored`.
#[test]
#[ignore = "talks to the real Central Server"]
fn live_central_server_token_key() {
    let schema =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/schema/schema.json");
    let schema: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(schema).expect("run tools/schema-extract"))
            .unwrap();
    let master = schema["central_master_key_pem"]
        .as_str()
        .expect("master key in schema");
    let mut config = CentralConfig::default();
    let key = select_and_fetch_token_key(&mut config, master).expect("verified token key");
    eprintln!(
        "central server {}, token key SHA-256: {}",
        config.server, key.sha256
    );
}

/// `AuthenticationResponse` encodings from the game's own serializer
/// (`tools/litenet-harness mirror-vectors`).
#[test]
fn authentication_response_matches_the_game() {
    use mirror_proto::{NetworkReader, NetworkWriter};
    use sl_auth::auth::AuthResponse;
    use sl_auth::token::SignedToken;

    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../mirror-proto/tests/fixtures/mirror_vectors.json");
    if !path.exists() {
        eprintln!("skipped: generate local mirror_vectors.json using tools/litenet-harness");
        return;
    }
    let data = std::fs::read_to_string(path).expect("read local mirror_vectors.json");
    let f: serde_json::Value =
        serde_json::from_str(&data).expect("regenerate invalid mirror_vectors.json");
    let pem = f["auth_public_key_pem"].as_str().unwrap().to_owned();
    let signed = |t: &str, s: &str| {
        Some(SignedToken {
            token: t.into(),
            signature: s.into(),
        })
    };
    let full = AuthResponse {
        signed_auth_token: signed("dG9rZW4=", "c2ln"),
        signed_badge_token: signed("YmFkZ2U=", "YnNpZw=="),
        public_key_pem: pem.clone(),
        ecdh_public_key: Some("ecdh pem".into()),
        ecdh_public_key_signature: Some(vec![1, 2, 3]),
        do_not_track: true,
        hide_badge: false,
    };
    let minimal = AuthResponse {
        signed_auth_token: None,
        signed_badge_token: None,
        public_key_pem: pem,
        ecdh_public_key: None,
        ecdh_public_key_signature: None,
        do_not_track: false,
        hide_badge: true,
    };
    for (ours, key) in [(full, "auth_full_hex"), (minimal, "auth_minimal_hex")] {
        let mut w = NetworkWriter::new();
        ours.encode(&mut w);
        let hex: String = w.as_bytes().iter().map(|b| format!("{b:02X}")).collect();
        assert_eq!(hex, f[key].as_str().unwrap(), "{key}");
        assert_eq!(
            AuthResponse::decode(&mut NetworkReader::new(w.as_bytes())).unwrap(),
            ours
        );
    }
}
