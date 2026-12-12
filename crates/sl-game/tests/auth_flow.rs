//! Authentication through Mirror with a stand-in Central Server key: the server's request, the
//! client's response, the encrypted greeting, and the failure paths. Needs the extracted data
//! for the player prefab (skipped when absent).

use std::path::Path;
use std::sync::Arc;

use base64::Engine;
use chrono::{Duration, Utc};
use mirror_proto::{
    Message, NetworkReader, NetworkWriter, RemoteCall, function_hash, message_id, pack, unbatch,
    unpack,
};
use sha2::{Digest, Sha512};
use sl_auth::auth::AuthResponse;
use sl_auth::channel::{Channel, EncryptedChannel, SecurityLevel, decode_outside};
use sl_auth::token::SignedToken;
use sl_crypto::{EcdhKeys, SigningKey};
use sl_game::auth::{
    AUTHENTICATION_RESPONSE, AuthSettings, Authentication, ConnectionInfo, ENCRYPTED_MESSAGE,
    Joined, PasswordOutcome,
};
use sl_game::player::{PlayerConfig, PlayerFactory};
use sl_game::players::Players;
use sl_net::world::World;
use sl_net::{MirrorServer, ServerConfig};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;
const USER: &str = "76561198000000000@steam";
const REQUEST: &str = "System.Void CentralAuth.PlayerAuthenticationManager::RpcRequestAuthentication(System.String,System.String)";

struct Game {
    schema: Arc<sl_proto::Schema>,
    templates: sl_proto::Templates,
    server: MirrorServer,
    world: World,
    players: Players,
    auth: Authentication,
    central: SigningKey,
    now: f64,
}

fn game() -> Option<Game> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let (schema, identities) = (
        root.join("schema/schema.json"),
        root.join("world/identities.json"),
    );
    if !schema.exists() || !identities.exists() {
        eprintln!("skipped: extracted data missing");
        return None;
    }
    let schema = Arc::new(sl_proto::Schema::load(&schema).unwrap());
    let templates = sl_proto::Templates::load(&schema, &identities).unwrap();
    let factory =
        PlayerFactory::new(schema.clone(), &templates, PlayerConfig::default(), 0).unwrap();
    let central = SigningKey::generate();
    let mut g = Game {
        schema,
        templates,
        server: MirrorServer::new(ServerConfig::default()),
        world: World::new(),
        players: Players::new(factory, "salt".into()),
        auth: Authentication::new(AuthSettings::default(), Some(central.public_key())),
        central,
        now: 0.0,
    };
    g.players
        .spawn_host(&mut g.world, &mut g.server, 0.0)
        .unwrap();
    g.server.on_connected(1, 0.0);
    g.players
        .on_add_player(&mut g.world, &mut g.server, 1, 0.0)
        .unwrap()
        .unwrap();
    let info = ConnectionInfo {
        address: "203.0.113.5".into(),
        preauth_user_id: Some(USER.into()),
        fast_reload: false,
    };
    g.auth.on_player_added(1, info);
    Some(g)
}

impl Game {
    fn refresh_badge(&mut self, staff_access: bool) -> (String, String, u64) {
        self.with_admin(staff_access, &Default::default(), |ctx, templates| {
            let permissions = ctx.permissions(&sl_game::admin::Sender::Player(1));
            let handle = ctx.players.get(1).unwrap();
            let object = ctx.world.get(handle.net_id).unwrap();
            let component =
                usize::from(ctx.players.factory.component_index("ServerRoles").unwrap());
            let template = &templates.prefabs[&object.asset_id].behaviours[component];
            let read = |key| {
                let index = template.sync_var_index(key).unwrap();
                NetworkReader::new(object.components[component].state().sync_vars.get(index))
                    .read_string()
                    .unwrap()
                    .unwrap_or_default()
            };
            (
                read("GlobalBadge"),
                read("GlobalBadgeSignature"),
                permissions,
            )
        })
    }

    fn with_admin<T>(
        &mut self,
        staff_access: bool,
        info: &sl_game::admin::ServerInfo,
        run: impl FnOnce(&mut sl_game::admin::Ctx, &sl_proto::Templates) -> T,
    ) -> T {
        use sl_game::admin::{Ctx, HandlerKind, roles};
        let permissions = sl_admin::PermissionsHandler::from_text(if staff_access {
            "enable_staff_access: true\n"
        } else {
            "enable_staff_access: false\n"
        });
        let mut data = sl_admin::AdminData::in_memory();
        data.permissions = permissions;
        let mut roles = roles::ServerRoles::default();
        roles.on_player_added(1);
        let mut session = sl_game::session::Session::new(
            Default::default(),
            self.schema.clone(),
            sl_game::spawnpoints::RoleSpawnpoints::new(
                &[],
                &Default::default(),
                &mut rand::thread_rng(),
            ),
            Default::default(),
            None,
            20,
        );
        session.on_player_added(1);
        let mut ctx = Ctx {
            handlers: &Default::default(),
            handler: HandlerKind::RemoteAdmin,
            invoked_as: String::new(),
            info,
            session: &mut session,
            players: &mut self.players,
            world: &mut self.world,
            server: &mut self.server,
            doors: &mut sl_game::doors::Doors::new(self.schema.clone()),
            auth: &mut self.auth,
            roles: &mut roles,
            data: &mut data,
            join_order: &[1],
            schema: &self.schema,
            now: self.now,
            utc: Utc::now(),
            requests: &mut Default::default(),
            query: None,
        };
        roles::refresh_permissions(&mut ctx, 1, false);
        run(&mut ctx, &self.templates)
    }

    fn badge(&self, edit: impl FnOnce(&mut serde_json::Value)) -> SignedToken {
        let now = Utc::now();
        let hash: String = Sha512::digest(USER.as_bytes())
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect();
        let nickname = sl_game::nickname::update_nickname(Some("Paw <mii>")).synced();
        let mut token = serde_json::json!({
            "BadgeText": "Local fixture", "BadgeColor": "default", "BadgeType": 1,
            "RemoteAdmin": true, "RaPermissions": sl_admin::permissions::perm::FACILITY_MANAGEMENT,
            "UserId": hash, "Nickname": B64.encode(nickname), "Serial": "SERIAL-1",
            "IssuanceTime": (now - Duration::minutes(1)).to_rfc3339(),
            "ExpirationTime": (now + Duration::minutes(10)).to_rfc3339(),
            "Usage": "Badge request", "TokenVersion": 2,
        });
        edit(&mut token);
        let token = B64.encode(token.to_string());
        let signature = B64.encode(self.central.sign(&token));
        SignedToken { token, signature }
    }

    fn fixed_update(&mut self) {
        self.now += 0.02;
        self.auth
            .fixed_update(&self.players, &self.world, &mut self.server, self.now);
    }

    /// Every message sent so far.
    fn sent(&mut self) -> Vec<Vec<u8>> {
        self.now += 0.02;
        self.server.broadcast(self.now, |_| vec![]);
        let mut out = Vec::new();
        while let Some(t) = self.server.poll_transmit() {
            out.extend(unbatch(&t.data).unwrap().1.into_iter().map(<[u8]>::to_vec));
        }
        out
    }

    fn respond(&mut self, response: &AuthResponse) -> Option<Joined> {
        let mut w = NetworkWriter::new();
        response.encode(&mut w);
        let (id, payload) = (message_id(AUTHENTICATION_RESPONSE), w.into_bytes());
        self.auth.on_message(
            &mut self.players,
            &mut self.world,
            &mut self.server,
            1,
            id,
            &payload,
            self.now,
            Utc::now(),
            &|_| false,
        )
    }

    /// `RpcRequestAuthentication`'s challenge and server ECDH key.
    fn request(&mut self) -> (String, String) {
        self.fixed_update();
        let call = rpc(&self.sent(), REQUEST).expect("RpcRequestAuthentication");
        assert_eq!(call.net_id, self.players.get(1).unwrap().net_id);
        let mut r = NetworkReader::new(&call.payload);
        (
            r.read_string().unwrap().unwrap(),
            r.read_string().unwrap().unwrap(),
        )
    }

    /// The client's answer: a token for the challenge and its signed ECDH key.
    fn answer(
        &self,
        challenge: &str,
        client_key: &SigningKey,
        client_ecdh: &EcdhKeys,
    ) -> AuthResponse {
        let mut response = AuthResponse {
            signed_auth_token: None,
            signed_badge_token: None,
            public_key_pem: client_key.public_key_pem(),
            ecdh_public_key: Some(client_ecdh.public_key_pem()),
            ecdh_public_key_signature: Some(client_key.sign(&client_ecdh.public_key_pem())),
            do_not_track: false,
            hide_badge: false,
        };
        let now = Utc::now();
        let token = serde_json::json!({
            "RequestIp": "203.0.113.5", "Asn": 64500, "GlobalBan": "NO", "VacSession": null,
            "DoNotTrack": false, "SkipIpCheck": false, "BypassBans": false, "BypassGeoRestrictions": false,
            "BypassWhitelists": false, "GlobalBadge": false, "PrivateBetaOwnership": false, "SyncHashed": false,
            "PublicKey": response.public_key_hash(), "Challenge": challenge,
            "PlayerId": self.players.get(1).unwrap().player_id, "GameVersion": "15.0.0", "UserId": USER,
            "Nickname": B64.encode("Paw <mii>"), "IssuanceTime": (now - Duration::minutes(1)).to_rfc3339(),
            "ExpirationTime": (now + Duration::minutes(10)).to_rfc3339(), "Usage": "Authentication",
            "IssuedBy": "test-central", "Serial": "SERIAL-1", "TestSignature": false, "TokenVersion": 2,
        });
        let token = B64.encode(token.to_string());
        let signature = B64.encode(self.central.sign(&token));
        response.signed_auth_token = Some(SignedToken { token, signature });
        response
    }
}

#[test]
fn global_ban_kick_requires_a_signed_staff_claim_and_the_separate_ip_setting() {
    use sl_game::admin::{BanSettings, Sender, ServerInfo, process_query};
    for (staff, gban_ban_ip, ip_banning) in [
        (false, true, true),
        (true, false, true),
        (true, true, false),
        (true, true, true),
    ] {
        let Some(mut g) = game() else { return };
        g.auth.on_player_added(
            1,
            ConnectionInfo {
                address: "127.0.0.1".to_owned(),
                preauth_user_id: Some(USER.to_owned()),
                fast_reload: false,
            },
        );
        let (challenge, _) = g.request();
        let mut response = g.answer(&challenge, &SigningKey::generate(), &EcdhKeys::generate());
        response.signed_badge_token = Some(g.badge(|claims| {
            claims["GlobalBanning"] = serde_json::json!(staff);
        }));
        assert!(g.respond(&response).is_some());
        let info = ServerInfo {
            bans: BanSettings {
                gban_ban_ip,
                ip_banning,
                ..Default::default()
            },
            ..Default::default()
        };
        let reason = "local proof of global moderation";
        g.with_admin(true, &info, |ctx, _| {
            let target = ctx.player_id(1).unwrap();
            process_query(
                ctx,
                &Sender::Player(1),
                &format!("gban-kick {target} {}", B64.encode(reason)),
            );
            let (_, ban) = ctx
                .data
                .bans
                .query_ban(None, Some("127.0.0.1"), Utc::now())
                .unwrap();
            assert_eq!(ban.is_some(), staff && gban_ban_ip && ip_banning);
        });
        if staff {
            for _ in 0..150 {
                g.fixed_update();
            }
            assert_eq!(
                g.server.poll_disconnect(),
                Some((1, Some(kicked_payload(reason))))
            );
        } else {
            assert_eq!(g.server.poll_disconnect(), None);
        }
    }
}

fn rpc(messages: &[Vec<u8>], signature: &str) -> Option<RemoteCall> {
    messages
        .iter()
        .find_map(|m| match Message::decode(m).ok()? {
            Some(Message::Rpc(call)) if call.function_hash == function_hash(signature) => {
                Some(call)
            }
            _ => None,
        })
}

/// `KickedResponse` wire form (15.0): id 10 + LiteNetLib string encoding.
fn kicked_payload(message: &str) -> Vec<u8> {
    let mut out = vec![10u8];
    if message.is_empty() {
        out.extend_from_slice(&0u16.to_le_bytes());
    } else {
        out.extend_from_slice(&((message.len() + 1) as u16).to_le_bytes());
        out.extend_from_slice(message.as_bytes());
    }
    out
}

/// Game console messages, unpacked as the client would.
fn console(messages: &[Vec<u8>], channel: &mut EncryptedChannel) -> Vec<(SecurityLevel, String)> {
    messages
        .iter()
        .filter_map(|m| {
            let (id, payload) = unpack(m).ok()?;
            if id != message_id(ENCRYPTED_MESSAGE) {
                return None;
            }
            let (level, data) = decode_outside(payload)?;
            let (ch, content) = channel.unpack(level, &data).ok()?;
            assert_eq!(ch, Channel::GameConsole);
            Some((level, String::from_utf8(content).unwrap()))
        })
        .collect()
}

fn encoded_string(s: &str) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    w.write_string(Some(s));
    w.into_bytes()
}

#[test]
fn verified_badge_sync_obeys_visibility_and_configured_access() {
    let Some(mut g) = game() else { return };
    let (challenge, _) = g.request();
    let mut response = g.answer(&challenge, &SigningKey::generate(), &EcdhKeys::generate());
    let signed = g.badge(|_| {});
    response.signed_badge_token = Some(signed.clone());
    assert!(g.respond(&response).is_some());

    assert_eq!(
        g.refresh_badge(false),
        (signed.token.clone(), signed.signature.clone(), 0)
    );
    let permit = sl_admin::permissions::perm::FACILITY_MANAGEMENT;
    assert_eq!(
        g.refresh_badge(true),
        (signed.token, signed.signature, permit)
    );
    g.auth.settings.hide_staff_badges_by_default = true;
    assert_eq!(g.refresh_badge(false), (String::new(), String::new(), 0));
}

#[test]
fn rejected_badge_never_publishes_or_grants_access() {
    for reason in ["signature", "nickname", "serial"] {
        let Some(mut g) = game() else { return };
        let (challenge, _) = g.request();
        let mut response = g.answer(&challenge, &SigningKey::generate(), &EcdhKeys::generate());
        let mut signed = g.badge(|token| match reason {
            "nickname" => token["Nickname"] = B64.encode("Another fixture").into(),
            "serial" => token["Serial"] = "different session".into(),
            _ => {}
        });
        if reason == "signature" {
            signed.signature.clear();
        }
        response.signed_badge_token = Some(signed);
        assert_eq!(g.respond(&response).is_some(), reason != "serial");
        assert_eq!(g.refresh_badge(true), (String::new(), String::new(), 0));
    }
}

#[test]
fn player_authenticates_and_gets_an_encrypted_greeting() {
    let Some(mut g) = game() else { return };
    let (challenge, server_pem) = g.request();
    assert_eq!(challenge.len(), 24);
    let (client_key, client_ecdh) = (SigningKey::generate(), EcdhKeys::generate());

    let joined = g
        .respond(&g.answer(&challenge, &client_key, &client_ecdh))
        .expect("authenticated");
    assert_eq!(
        (joined.user_id.as_str(), joined.nickname.as_str()),
        (USER, "Paw ＜mii＞")
    );
    let player = g.world.get(g.players.get(1).unwrap().net_id).unwrap();
    let factory = &g.players.factory;
    assert_eq!(
        factory.get(
            player,
            "CentralAuth.PlayerAuthenticationManager",
            "SyncedUserId"
        ),
        Some(&encoded_string(USER)[..])
    );
    assert_eq!(
        factory.get(player, "NicknameSync", "_myNickSync"),
        Some(&encoded_string("Paw ＜mii＞")[..])
    );

    // The greeting is encrypted with the key both sides derived.
    let mut client_channel = EncryptedChannel::default();
    client_channel.set_key(client_ecdh.derive_key(&server_pem).unwrap());
    let greeting = console(&g.sent(), &mut client_channel);
    let expected = "green#Hi Paw ＜mii＞! You have been authenticated on this server.".to_owned();
    assert_eq!(
        greeting,
        vec![(SecurityLevel::EncryptedAndAuthenticated, expected)]
    );

    // A second response finds the challenge used up.
    assert!(
        g.respond(&g.answer(&challenge, &client_key, &client_ecdh))
            .is_none()
    );
    let again = console(&g.sent(), &mut client_channel);
    assert_eq!(
        again[0].1,
        "yellow#Authentication token has already been sent."
    );
}

#[test]
fn wrong_challenge_is_rejected_and_disconnected_later() {
    let Some(mut g) = game() else { return };
    let (challenge, _) = g.request();
    let (client_key, client_ecdh) = (SigningKey::generate(), EcdhKeys::generate());
    assert!(
        g.respond(&g.answer(&format!("{challenge}x"), &client_key, &client_ecdh))
            .is_none()
    );
    let sent = g.sent();
    let reason = "Authentication failure: invalid authentication challenge.";
    let mut channel = EncryptedChannel::default();
    assert_eq!(
        console(&sent, &mut channel),
        vec![(SecurityLevel::Unsecured, format!("red#{reason}"))]
    );
    assert!(rpc(
        &sent,
        "System.Void CharacterClassManager::TargetSetDisconnectError(Mirror.NetworkConnection,System.String)"
    )
    .is_none());
    for _ in 0..149 {
        g.fixed_update();
    }
    assert_eq!(g.server.poll_disconnect(), None);
    g.fixed_update();
    assert_eq!(
        g.server.poll_disconnect(),
        Some((1, Some(kicked_payload(reason))))
    );
}

#[test]
fn silence_times_out() {
    let Some(mut g) = game() else { return };
    g.request();
    // The game adds the float fixedDeltaTime each frame, so 45 s is not exactly 2250 frames.
    let mut timer = 0f32;
    let mut frames = 0;
    while timer <= 45.0 {
        timer += 0.02;
        frames += 1;
    }
    assert!((2245..=2250).contains(&frames));
    // The request frame already counted once.
    for _ in 0..frames - 2 {
        g.fixed_update();
    }
    assert!(g.server.poll_disconnect().is_none());
    g.fixed_update();
    assert!(g.server.poll_disconnect().is_none());
    for _ in 0..150 {
        g.fixed_update();
    }
    assert_eq!(
        g.server.poll_disconnect(),
        Some((
            1,
            Some(kicked_payload(
                "Authentication failure: authentication timeout exceeded."
            ))
        ))
    );
}

#[test]
fn other_messages_are_not_handled_here() {
    let Some(mut g) = game() else { return };
    let joined = g.auth.on_message(
        &mut g.players,
        &mut g.world,
        &mut g.server,
        1,
        1,
        &pack(1, &[]),
        0.0,
        Utc::now(),
        &|_| false,
    );
    assert!(joined.is_none());
}

const PASSWORD: &str = "Override123";
const CLIENT_SALT: &str = "abcdefghijklmnopqrstuvwxyzABCDEF";
const FINISH_EXCHANGE: &str = "System.Void CentralAuth.PlayerAuthenticationManager::RpcFinishExchange(System.String,System.Byte[])";
const ANIMATE_INVALID: &str =
    "System.Void CentralAuth.PlayerAuthenticationManager::RpcAnimateInvalidPassword()";

/// `CmdHandlePasswordAuthentication` as the client builds it: `HMAC-SHA512` of `signed` with
/// `DerivePassword(password, ServerRandom, clientSalt)`.
fn password_request(password: &str, signed: &str, ecdh: Option<&str>) -> Vec<u8> {
    let key = sl_crypto::password::derive_password(password, "salt", CLIENT_SALT);
    let mac = sl_crypto::password::hmac_sha512(&key, signed.as_bytes());
    let mut w = NetworkWriter::new();
    w.write_string(Some(CLIENT_SALT))
        .write_bytes_and_size(Some(&mac))
        .write_string(ecdh);
    w.into_bytes()
}

impl Game {
    fn password(&mut self, payload: &[u8]) -> Option<PasswordOutcome> {
        self.auth.on_password_authentication(
            &self.players,
            &self.world,
            &mut self.server,
            1,
            payload,
            Some(PASSWORD),
            self.now,
        )
    }
}

#[test]
fn online_password_signs_the_synced_user_id() {
    let Some(mut g) = game() else { return };
    let (challenge, _) = g.request();
    let (client_key, client_ecdh) = (SigningKey::generate(), EcdhKeys::generate());
    g.respond(&g.answer(&challenge, &client_key, &client_ecdh))
        .expect("authenticated");
    let _ = g.sent();

    assert_eq!(
        g.password(&password_request("Wrong12345", USER, None)),
        Some(PasswordOutcome::Invalid)
    );
    assert!(rpc(&g.sent(), ANIMATE_INVALID).is_some());
    // 1.8 s between attempts.
    assert_eq!(
        g.password(&password_request(PASSWORD, USER, None)),
        Some(PasswordOutcome::Refused)
    );
    for _ in 0..100 {
        g.fixed_update();
    }
    assert_eq!(
        g.password(&password_request(PASSWORD, USER, None)),
        Some(PasswordOutcome::Accepted)
    );
    // Disabled login, a bad salt and a truncated payload.
    assert_eq!(
        g.auth.on_password_authentication(
            &g.players,
            &g.world,
            &mut g.server,
            1,
            &password_request(PASSWORD, USER, None),
            None,
            g.now,
        ),
        Some(PasswordOutcome::Refused)
    );
    assert!(g.password(&[1, 2]).is_none());
}

#[test]
fn offline_password_sets_up_the_encrypted_channel() {
    let Some(mut g) = game() else { return };
    g.auth.settings.online_mode = false;
    let client_ecdh = EcdhKeys::generate();
    let client_pem = client_ecdh.public_key_pem();
    assert!(!g.auth.has_encryption_key(1));
    assert_eq!(
        g.password(&password_request(PASSWORD, &client_pem, Some(&client_pem))),
        Some(PasswordOutcome::Accepted)
    );
    assert!(g.auth.has_encryption_key(1));
    let call = rpc(&g.sent(), FINISH_EXCHANGE).expect("RpcFinishExchange");
    let mut r = NetworkReader::new(&call.payload);
    let server_pem = r.read_string().unwrap().unwrap();
    let mac = r.read_bytes_and_size().unwrap().unwrap().to_vec();
    let key = sl_crypto::password::derive_password(PASSWORD, "salt", CLIENT_SALT);
    assert_eq!(
        mac,
        sl_crypto::password::hmac_sha512(&key, server_pem.as_bytes())
    );
    // Both sides now share the channel key.
    let mut client_channel = EncryptedChannel::default();
    client_channel.set_key(client_ecdh.derive_key(&server_pem).unwrap());
    g.auth.console(&mut g.server, 1, "hello", "green", g.now);
    assert_eq!(console(&g.sent(), &mut client_channel)[0].1, "green#hello");
}

#[test]
fn three_wrong_passwords_lock_the_player_out() {
    let Some(mut g) = game() else { return };
    g.auth.settings.online_mode = false;
    let pem = EcdhKeys::generate().public_key_pem();
    for _ in 0..3 {
        assert_eq!(
            g.password(&password_request("Wrong12345", &pem, Some(&pem))),
            Some(PasswordOutcome::Invalid)
        );
        for _ in 0..100 {
            g.fixed_update();
        }
    }
    assert_eq!(
        g.password(&password_request(PASSWORD, &pem, Some(&pem))),
        Some(PasswordOutcome::Refused)
    );
    g.auth.reset_password_attempts(1);
    assert_eq!(
        g.password(&password_request(PASSWORD, &pem, Some(&pem))),
        Some(PasswordOutcome::Accepted)
    );
}
