//! Server side of `PlayerAuthenticationManager` and the parts of `EncryptedChannelManager` it
//! drives: once a player's connection is ready the server sends a challenge and its ECDH key
//! (`RpcRequestAuthentication`), checks the `AuthenticationResponse` (`sl_auth::authenticate`),
//! then syncs the user id and nickname. Failures and timeouts disconnect the player the way
//! `ServerConsole.Disconnect` does: a `TargetSetDisconnectError`, then the transport disconnect
//! 150 fixed frames later.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use mirror_proto::{NetworkReader, NetworkWriter, RemoteCall, function_hash, message_id, pack};
use serde_json::json;
use sha2::{Digest, Sha512};
use sl_auth::auth::{AuthContext, AuthError, AuthResponse, authenticate, random_string};
use sl_auth::badge::{BadgeError, BadgeToken, verify_badge_token};
use sl_auth::channel::{Channel, EncryptedChannel, decode_outside, encode_outside};
use sl_auth::token::SignedToken;
use sl_crypto::{EcdhKeys, PublicKey};
use sl_net::world::World;
use sl_net::{ConnectionId, MirrorServer, server::RELIABLE};

use crate::nickname::{Nickname, update_nickname};
use crate::players::Players;

pub const AUTHENTICATION_RESPONSE: &str = "CentralAuth.AuthenticationResponse";
pub const ENCRYPTED_MESSAGE: &str = "EncryptedChannelManager+EncryptedMessageOutside";
/// `PlayerAuthenticationManager.DummyId`.
pub const DUMMY_USER_ID: &str = "ID_Dummy";
const RPC_REQUEST_AUTHENTICATION: &str = "System.Void CentralAuth.PlayerAuthenticationManager::RpcRequestAuthentication(System.String,System.String)";
const TARGET_SET_REAL_ID: &str = "System.Void CentralAuth.PlayerAuthenticationManager::TargetSetRealId(Mirror.NetworkConnection,System.String)";
const RPC_FINISH_EXCHANGE: &str = "System.Void CentralAuth.PlayerAuthenticationManager::RpcFinishExchange(System.String,System.Byte[])";
const RPC_ANIMATE_INVALID_PASSWORD: &str =
    "System.Void CentralAuth.PlayerAuthenticationManager::RpcAnimateInvalidPassword()";
pub const CMD_HANDLE_PASSWORD_AUTHENTICATION: &str = "System.Void CentralAuth.PlayerAuthenticationManager::CmdHandlePasswordAuthentication(System.String,System.Byte[],System.String)";
const AUTH_MANAGER: &str = "CentralAuth.PlayerAuthenticationManager";
/// `CmdHandlePasswordAuthentication`: more wrong passwords than this lock the player out.
const MAX_PASSWORD_ATTEMPTS: u32 = 2;
/// `_passwordCooldown` after each attempt.
const PASSWORD_COOLDOWN: f32 = 1.8;
const NICKNAME: &str = "NicknameSync";

/// `Time.fixedDeltaTime`.
pub const FIXED_DELTA_TIME: f32 = 0.02;
/// `_DisconnectAfterTimeout`: fixed frames between the disconnect reason and the disconnect.
const DISCONNECT_DELAY_FRAMES: u32 = 150;

#[derive(Clone, Debug)]
pub struct AuthSettings {
    /// `ServerStatic` online mode; offline mode skips authentication.
    pub online_mode: bool,
    /// `authentication_timeout`, seconds.
    pub timeout: u32,
    pub server_version: (u8, u8, u8),
    pub test_server: bool,
    /// `CustomNetworkManager.IsVerified`: always false for this server.
    pub verified: bool,
    pub use_global_bans: bool,
    pub global_mutes_voicechat: bool,
    pub global_mutes_intercom: bool,
    pub hide_patreon_badges_by_default: bool,
    pub hide_staff_badges_by_default: bool,
    pub hide_management_badges_by_default: bool,
    pub enforce_same_ip: bool,
    pub skip_enforcement_for_local: bool,
    /// `same_account_joining`.
    pub allow_same_account: bool,
}

impl Default for AuthSettings {
    fn default() -> Self {
        Self {
            online_mode: true,
            timeout: 45,
            server_version: (15, 0, 0),
            test_server: false,
            verified: false,
            use_global_bans: true,
            global_mutes_voicechat: true,
            global_mutes_intercom: true,
            hide_patreon_badges_by_default: false,
            hide_staff_badges_by_default: false,
            hide_management_badges_by_default: false,
            enforce_same_ip: true,
            skip_enforcement_for_local: true,
            allow_same_account: false,
        }
    }
}

/// What the transport knows about a connection.
#[derive(Clone, Debug, Default)]
pub struct ConnectionInfo {
    /// `connectionToClient.address`.
    pub address: String,
    /// The user id this endpoint preauthenticated with (`CustomLiteNetLib4MirrorTransport.UserIds`).
    pub preauth_user_id: Option<String>,
    /// The user id is in `UserIdFastReload`.
    pub fast_reload: bool,
}

#[derive(Default)]
struct PlayerAuth {
    info: ConnectionInfo,
    requested: bool,
    challenge: Option<String>,
    /// `_timeoutTimer`; negative once stopped.
    timer: f32,
    ecdh: Option<EcdhKeys>,
    channel: EncryptedChannel,
    /// `_privUserId`.
    user_id: Option<String>,
    /// `PlayerAuthenticationManager.DoNotTrack`.
    do_not_track: bool,
    /// `GetAuthToken`: the signed token as JSON.
    auth_token: Option<String>,
    badge: Option<VerifiedBadge>,
    /// `SyncedUserId`.
    synced_user_id: Option<String>,
    central_player: Option<sl_auth::authenticator::PlayerObject>,
    /// `_passwordAttempts`.
    password_attempts: u32,
    /// `_passwordCooldown`, seconds.
    password_cooldown: f32,
    disconnect_in: Option<u32>,
    /// Kick reason delivered with the transport disconnect (15.0 `KickedResponse`).
    disconnect_message: Option<String>,
}

/// Available only after the badge and its association with the account were verified.
pub(crate) struct VerifiedBadge {
    pub(crate) claims: BadgeToken,
    pub(crate) signed: SignedToken,
    pub(crate) hidden_by_player: bool,
}

/// An authenticated player, for logs and the game.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Joined {
    pub conn: ConnectionId,
    pub user_id: String,
    pub nickname: String,
    /// The token's `GlobalBan` when it is a global mute (`M1` voice, `M2` intercom).
    pub global_mute: Option<String>,
    /// The token's `BypassBans`.
    pub bypass_bans: bool,
}

pub struct Authentication {
    pub settings: AuthSettings,
    /// The Central Server's token key; without it every token fails verification.
    pub token_key: Option<PublicKey>,
    /// Optional metric registry (authentication outcome counters; no ids are recorded).
    pub metrics: Option<std::sync::Arc<sl_metrics::Metrics>>,
    players: HashMap<ConnectionId, PlayerAuth>,
    response_id: u16,
    encrypted_id: u16,
    /// Decrypted Remote Admin and admin chat messages waiting for their handlers.
    inbox: Vec<(ConnectionId, Channel, String)>,
    pub report_to_central: bool,
}

impl Authentication {
    pub(crate) fn badge(&self, conn: ConnectionId) -> Option<&VerifiedBadge> {
        self.players.get(&conn)?.badge.as_ref()
    }

    pub fn new(settings: AuthSettings, token_key: Option<PublicKey>) -> Self {
        Self {
            settings,
            token_key,
            metrics: None,
            players: HashMap::new(),
            response_id: message_id(AUTHENTICATION_RESPONSE),
            encrypted_id: message_id(ENCRYPTED_MESSAGE),
            inbox: Vec::new(),
            report_to_central: false,
        }
    }

    /// The message ids this module handles; register them with the Mirror server.
    pub fn message_ids(&self) -> [u16; 2] {
        [self.response_id, self.encrypted_id]
    }

    /// A remote player was added for `conn`.
    pub fn on_player_added(&mut self, conn: ConnectionId, info: ConnectionInfo) {
        self.players.insert(
            conn,
            PlayerAuth {
                info,
                ..Default::default()
            },
        );
    }

    /// A dummy is already identified and has no transport authentication exchange.
    pub fn on_dummy_added(&mut self, conn: ConnectionId) {
        self.players.insert(
            conn,
            PlayerAuth {
                info: ConnectionInfo {
                    address: "127.0.0.1".to_owned(),
                    ..Default::default()
                },
                user_id: Some(DUMMY_USER_ID.to_owned()),
                synced_user_id: Some(DUMMY_USER_ID.to_owned()),
                ..Default::default()
            },
        );
    }

    pub fn on_disconnected(&mut self, conn: ConnectionId) {
        self.players.remove(&conn);
    }

    /// The next scene has fresh authentication components; the server's token key persists.
    pub fn clear_scene(&mut self) {
        self.players.clear();
    }

    pub fn user_id(&self, conn: ConnectionId) -> Option<&str> {
        self.players.get(&conn).and_then(|p| p.user_id.as_deref())
    }

    /// `connectionToClient.address`.
    pub fn address(&self, conn: ConnectionId) -> Option<&str> {
        self.players.get(&conn).map(|p| p.info.address.as_str())
    }

    /// `EncryptedChannelManager.EncryptionKey != null`.
    pub fn has_encryption_key(&self, conn: ConnectionId) -> bool {
        self.players.get(&conn).is_some_and(|p| p.channel.has_key())
    }

    /// `EncryptedChannelManager.EncryptionKey` (`enkey`, only with `enable_crypto_debug`).
    pub fn encryption_key(&self, conn: ConnectionId) -> Option<[u8; 32]> {
        self.players.get(&conn).and_then(|p| p.channel.key())
    }

    /// `PlayerAuthenticationManager.DoNotTrack`.
    pub fn do_not_track(&self, conn: ConnectionId) -> bool {
        self.players.get(&conn).is_some_and(|p| p.do_not_track)
    }

    /// `PlayerAuthenticationManager.GetAuthToken`.
    pub fn auth_token(&self, conn: ConnectionId) -> Option<&str> {
        self.players
            .get(&conn)
            .and_then(|p| p.auth_token.as_deref())
    }

    pub fn take_central_player(
        &mut self,
        conn: ConnectionId,
    ) -> Option<sl_auth::authenticator::PlayerObject> {
        self.players.get_mut(&conn)?.central_player.take()
    }

    /// Encrypted channel messages received since the last call: (sender, channel, text).
    pub fn take_inbox(&mut self) -> Vec<(ConnectionId, Channel, String)> {
        std::mem::take(&mut self.inbox)
    }

    /// `PlayerAuthenticationManager.FixedUpdate` for every player, and pending disconnects.
    pub fn fixed_update(
        &mut self,
        players: &Players,
        world: &World,
        server: &mut MirrorServer,
        now: f64,
    ) {
        let conns: Vec<ConnectionId> = self.players.keys().copied().collect();
        for conn in conns {
            if self
                .players
                .get(&conn)
                .is_some_and(|p| p.channel.exhausted() && p.disconnect_in.is_none())
            {
                self.kick(
                    players,
                    world,
                    server,
                    conn,
                    "Encrypted channel exhausted. Please reconnect.",
                    now,
                );
            }
            let p = self.players.get_mut(&conn).unwrap();
            if p.password_cooldown > 0.0 {
                p.password_cooldown -= FIXED_DELTA_TIME;
            }
            if let Some(frames) = &mut p.disconnect_in {
                *frames = frames.saturating_sub(1);
                if *frames == 0 {
                    p.disconnect_in = None;
                    match p.disconnect_message.take() {
                        Some(message) => {
                            server.disconnect_with_data(conn, kicked_payload(&message))
                        }
                        None => server.disconnect(conn),
                    }
                }
            }
            if p.user_id.is_some() || !self.settings.online_mode || p.timer < 0.0 {
                continue;
            }
            if !p.requested && server.is_ready(conn) {
                self.request(players, world, server, conn, now);
            }
            let p = self.players.get_mut(&conn).unwrap();
            p.timer += FIXED_DELTA_TIME;
            if p.timer > self.settings.timeout as f32 {
                p.timer = -1.0;
                self.reject(
                    players,
                    world,
                    server,
                    conn,
                    "authentication timeout exceeded.",
                    now,
                );
            }
        }
    }

    /// `RequestAuthentication`: a fresh challenge and ECDH key pair (`PrepareExchange`).
    fn request(
        &mut self,
        players: &Players,
        world: &World,
        server: &mut MirrorServer,
        conn: ConnectionId,
        now: f64,
    ) {
        let p = self.players.get_mut(&conn).unwrap();
        p.requested = true;
        let keys = p.ecdh.get_or_insert_with(EcdhKeys::generate);
        let pem = keys.public_key_pem();
        let challenge = random_string(24);
        p.challenge = Some(challenge.clone());
        let mut w = NetworkWriter::new();
        w.write_string(Some(&challenge)).write_string(Some(&pem));
        target_rpc(
            players,
            world,
            server,
            conn,
            AUTH_MANAGER,
            RPC_REQUEST_AUTHENTICATION,
            w.into_bytes(),
            now,
        );
    }

    /// Handles a game message for this module; false if the id is not one of its own.
    #[allow(clippy::too_many_arguments)]
    pub fn on_message(
        &mut self,
        players: &mut Players,
        world: &mut World,
        server: &mut MirrorServer,
        conn: ConnectionId,
        id: u16,
        payload: &[u8],
        now: f64,
        utc: DateTime<Utc>,
        is_user_banned: &dyn Fn(&str) -> bool,
    ) -> Option<Joined> {
        if id == self.encrypted_id {
            // Encrypted messages from the client (game console commands, Remote Admin) are
            // unpacked here; their handlers come later.
            // EncryptedChannelManager.ServerReceivePackedMessage: messages that fail to decrypt,
            // replay a counter or skip required encryption are dropped.
            if let (Some(p), Some((level, data))) =
                (self.players.get_mut(&conn), decode_outside(payload))
                && let Ok((channel, content)) = p.channel.unpack(level, &data)
            {
                self.inbox.push((
                    conn,
                    channel,
                    String::from_utf8_lossy(&content).into_owned(),
                ));
            }
            return None;
        }
        if id != self.response_id {
            return None;
        }
        // A response that does not deserialize disconnects the client in Mirror.
        let Ok(response) = AuthResponse::decode(&mut NetworkReader::new(payload)) else {
            server.disconnect(conn);
            return None;
        };
        self.on_response(
            players,
            world,
            server,
            conn,
            response,
            now,
            utc,
            is_user_banned,
        )
    }

    /// `ProcessAuthenticationResponse` + `FinalizeAuthentication`.
    #[allow(clippy::too_many_arguments)]
    fn on_response(
        &mut self,
        players: &mut Players,
        world: &mut World,
        server: &mut MirrorServer,
        conn: ConnectionId,
        response: AuthResponse,
        now: f64,
        utc: DateTime<Utc>,
        is_user_banned: &dyn Fn(&str) -> bool,
    ) -> Option<Joined> {
        if !self.settings.online_mode {
            return None;
        }
        let handle = players.get(conn)?;
        let p = self.players.get_mut(&conn)?;
        if !p.requested {
            self.console(
                server,
                conn,
                "Authentication token was not requested by the server.",
                "yellow",
                now,
            );
            return None;
        }
        let Some(challenge) = p.challenge.clone() else {
            self.console(
                server,
                conn,
                "Authentication token has already been sent.",
                "yellow",
                now,
            );
            return None;
        };
        let Some(token_key) = &self.token_key else {
            self.reject(
                players,
                world,
                server,
                conn,
                "server exception during authentication!",
                now,
            );
            return None;
        };
        let ctx = AuthContext {
            challenge: &challenge,
            player_id: handle.player_id,
            server_version: self.settings.server_version,
            preauth_user_id: p.info.preauth_user_id.as_deref(),
            fast_reload: p.info.fast_reload,
            token_key,
            now: utc,
            test_server: self.settings.test_server,
            verified: self.settings.verified,
            use_global_bans: self.settings.use_global_bans,
            global_mutes_voicechat: self.settings.global_mutes_voicechat,
            global_mutes_intercom: self.settings.global_mutes_intercom,
            client_address: &p.info.address,
            enforce_same_ip: self.settings.enforce_same_ip,
            skip_enforcement_for_local: self.settings.skip_enforcement_for_local,
            ecdh: p.ecdh.as_ref(),
            is_user_banned,
        };
        let result = authenticate(&response, &ctx);
        // The challenge is used up once it matched.
        if !matches!(
            result,
            Err(AuthError::NoToken
                | AuthError::NoEcdh
                | AuthError::Token(_)
                | AuthError::Challenge)
        ) {
            p.challenge = None;
        }
        let auth = match result {
            Ok(auth) => auth,
            Err(e) => {
                match &e {
                    // Kicks with their own message rather than an authentication failure.
                    AuthError::Banned | AuthError::GloballyBanned(_) | AuthError::IpMismatch => {
                        let text = e.to_string();
                        self.console(server, conn, &text, "red", now);
                        self.kick(players, world, server, conn, &text, now);
                    }
                    _ => self.reject(players, world, server, conn, &e.to_string(), now),
                }
                return None;
            }
        };
        let nickname = update_nickname(Some(&auth.nickname));
        let (badge, badge_error) = match response.signed_badge_token.as_ref().map(|signed| {
            let claims = verify_badge_token(signed, token_key, utc, self.settings.test_server)
                .map_err(|error| (false, error.to_string()))?;
            claims
                .check_against_auth(&auth.token.serial, &auth.token.user_id, &nickname.synced())
                .map_err(|error| (error == BadgeError::Serial, error.to_string()))?;
            Ok(VerifiedBadge {
                claims,
                signed: signed.clone(),
                hidden_by_player: response.hide_badge,
            })
        }) {
            Some(Ok(badge)) => (Some(badge), None),
            Some(Err((true, reason))) => {
                self.reject(players, world, server, conn, &reason, now);
                return None;
            }
            Some(Err((false, reason))) => (None, Some(reason)),
            None => (None, None),
        };
        let p = self.players.get_mut(&conn).unwrap();
        if let Some(key) = auth.encryption_key {
            p.channel.set_key(key);
        }
        // UserId setter → RefreshSyncedId: Steam ids are synced as is unless the player asked
        // for privacy; everything else as the SHA-512 of the id.
        let raw_id = auth.token.user_id.clone();
        p.user_id = Some(raw_id.clone());
        p.do_not_track = auth.do_not_track;
        p.auth_token = response
            .signed_auth_token
            .as_ref()
            .map(|t| json!({ "token": t.token, "signature": t.signature }).to_string());
        p.badge = badge;
        let synced = if raw_id.ends_with("@steam") && !auth.do_not_track && !auth.token.sync_hashed
        {
            raw_id.clone()
        } else {
            Sha512::digest(raw_id.as_bytes())
                .iter()
                .map(|b| format!("{b:02X}"))
                .collect()
        };
        let object = world.get_mut(handle.net_id)?;
        let factory = &players.factory;
        // The setters only fail on a malformed template, which PlayerFactory::new rules out.
        let _ = factory.set(object, AUTH_MANAGER, "SyncedUserId", json!(synced));
        if let Some(p) = self.players.get_mut(&conn) {
            p.synced_user_id = Some(synced);
        }
        let _ = factory.set(object, NICKNAME, "_myNickSync", json!(nickname.synced()));
        if nickname == Nickname::Empty {
            self.kick(
                players,
                world,
                server,
                conn,
                "You may not have an empty name.",
                now,
            );
            return None;
        }
        let nick = nickname.synced();
        self.console(
            server,
            conn,
            &format!("Hi {nick}! You have been authenticated on this server."),
            "green",
            now,
        );
        if let Some(reason) = badge_error {
            self.console(
                server,
                conn,
                &format!("Your global badge token is invalid. Reason: {reason}"),
                "red",
                now,
            );
        }
        if !self.settings.allow_same_account {
            let others: Vec<ConnectionId> = self
                .players
                .iter()
                .filter(|(c, other)| {
                    **c != conn && other.user_id.as_deref() == Some(auth.token.user_id.as_str())
                })
                .map(|(c, _)| *c)
                .collect();
            for other in others {
                self.kick(
                    players,
                    world,
                    server,
                    other,
                    "Only one player instance of the same player is allowed.",
                    now,
                );
            }
        }
        if let Some(m) = &self.metrics {
            m.auth_ok.inc();
        }
        if self.report_to_central
            && let Some(p) = self.players.get_mut(&conn)
        {
            p.central_player = Some(sl_auth::authenticator::PlayerObject {
                id: auth.token.user_id.clone(),
                ip: p.info.address.clone(),
                request_ip: auth.token.request_ip,
                asn: auth.token.asn.to_string(),
                auth_serial: auth.token.serial,
                vac_session: auth.token.vac_session,
            });
        }
        Some(Joined {
            conn,
            user_id: auth.user_id,
            nickname: nick,
            global_mute: auth.global_mute,
            bypass_bans: auth.token.bypass_bans,
        })
    }

    /// `RejectAuthentication`.
    fn reject(
        &mut self,
        players: &Players,
        world: &World,
        server: &mut MirrorServer,
        conn: ConnectionId,
        reason: &str,
        now: f64,
    ) {
        if let Some(m) = &self.metrics {
            m.auth_failed.inc();
        }
        self.console(
            server,
            conn,
            &format!("Authentication failure: {reason}"),
            "red",
            now,
        );
        self.kick(
            players,
            world,
            server,
            conn,
            &format!("Authentication failure: {reason}"),
            now,
        );
    }

    /// `ServerConsole.Disconnect` → `CustomNetworkManager.DisconnectConnection`:
    /// in 15.0 the reason rides the transport disconnect as a `KickedResponse`
    /// (id 10 + LiteNetLib string) a few frames later; there is no RPC anymore.
    pub fn kick(
        &mut self,
        _players: &Players,
        _world: &World,
        _server: &mut MirrorServer,
        conn: ConnectionId,
        message: &str,
        _now: f64,
    ) {
        if let Some(p) = self.players.get_mut(&conn) {
            p.disconnect_in.get_or_insert(DISCONNECT_DELAY_FRAMES);
            p.disconnect_message
                .get_or_insert_with(|| message.to_owned());
        }
    }

    /// `GameConsoleTransmission.SendToClient`: `color#text` on the game console channel,
    /// encrypted once a key exists.
    pub fn console(
        &mut self,
        server: &mut MirrorServer,
        conn: ConnectionId,
        text: &str,
        color: &str,
        now: f64,
    ) {
        self.send_channel(
            server,
            conn,
            Channel::GameConsole,
            format!("{color}#{text}").as_bytes(),
            now,
        );
    }

    /// `EncryptedChannelManager.TrySendMessageToClient`: nothing is sent on a channel that
    /// needs encryption before the key exists.
    pub fn send_channel(
        &mut self,
        server: &mut MirrorServer,
        conn: ConnectionId,
        channel: Channel,
        content: &[u8],
        now: f64,
    ) {
        let Some(p) = self.players.get_mut(&conn) else {
            return;
        };
        let Ok((level, data)) = p.channel.pack(channel, content) else {
            return;
        };
        server.send_packed(
            conn,
            &pack(self.encrypted_id, &encode_outside(level, &data)),
            RELIABLE,
            now,
        );
    }
}

impl Authentication {
    /// `PlayerAuthenticationManager.TargetSetRealId(conn, userId)` on `owner`'s object, sent to
    /// `to`.
    #[allow(clippy::too_many_arguments)]
    pub fn target_set_real_id(
        &self,
        players: &Players,
        world: &World,
        server: &mut MirrorServer,
        owner: ConnectionId,
        to: ConnectionId,
        user_id: Option<&str>,
        now: f64,
    ) {
        let (Some(handle), Some(component)) = (
            players.get(owner),
            players.factory.component_index(AUTH_MANAGER),
        ) else {
            return;
        };
        let mut w = NetworkWriter::new();
        w.write_string(user_id);
        let call = RemoteCall {
            net_id: handle.net_id,
            component_index: component,
            function_hash: function_hash(TARGET_SET_REAL_ID),
            payload: w.into_bytes(),
        };
        world.send_target_rpc(server, call, Some(to), RELIABLE, now);
    }
}

/// What `CmdHandlePasswordAuthentication` decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasswordOutcome {
    /// Refused before checking the password; the player was told why.
    Refused,
    /// A wrong password (`RpcAnimateInvalidPassword` sent, attempt counted).
    Invalid,
    /// The password matched; the caller assigns the override group.
    Accepted,
}

/// `_saltRegex`: `^[a-zA-Z0-9]{32}$`.
fn valid_client_salt(salt: &str) -> bool {
    salt.len() == 32 && salt.bytes().all(|b| b.is_ascii_alphanumeric())
}

impl Authentication {
    /// `ResetPasswordAttempts` (when a group grants Remote Admin access).
    pub fn reset_password_attempts(&mut self, conn: ConnectionId) {
        if let Some(p) = self.players.get_mut(&conn) {
            p.password_attempts = 0;
        }
    }

    /// `CmdHandlePasswordAuthentication(clientSalt, signature, ecdhPublicKey)`: the client
    /// proves it knows the override password with
    /// `HMAC-SHA512(DerivePassword(password, ServerRandom, clientSalt), SyncedUserId)`. In
    /// offline mode it signs its ECDH public key instead and the encrypted channel is set up
    /// here (`RpcFinishExchange`), as there was no authentication to do it. `password` is
    /// `Some` when password login is enabled (`PermissionsHandler.OverrideEnabled`). `None`
    /// for a payload that does not deserialize.
    #[allow(clippy::too_many_arguments)]
    pub fn on_password_authentication(
        &mut self,
        players: &Players,
        world: &World,
        server: &mut MirrorServer,
        conn: ConnectionId,
        payload: &[u8],
        password: Option<&str>,
        now: f64,
    ) -> Option<PasswordOutcome> {
        let mut r = NetworkReader::new(payload);
        let client_salt = r.read_string().ok()?;
        let signature = r.read_bytes_and_size().ok()?.map(<[u8]>::to_vec);
        let ecdh_public_key = r.read_string().ok()?;
        let p = self.players.get_mut(&conn)?;
        let refused = if p.password_attempts > MAX_PASSWORD_ATTEMPTS {
            Some("Limit of RA password auth attempts exceeded.")
        } else if p.password_cooldown > 0.0 {
            Some("Please wait before trying to use password again!")
        } else {
            p.password_cooldown = PASSWORD_COOLDOWN;
            if password.is_none() {
                Some("Password authentication is disabled on this server!")
            } else if client_salt.is_none() || signature.is_none() {
                Some("Invalid password auth request - null parameters.")
            } else if !client_salt.as_deref().is_some_and(valid_client_salt) {
                Some("Invalid password auth request - invalid client salt.")
            } else if self.settings.online_mode && p.synced_user_id.is_none() {
                Some(
                    "Can't process password auth request - not authenticated while server is in online mode.",
                )
            } else if !self.settings.online_mode && ecdh_public_key.is_none() {
                Some("Can't process password auth request - ecdhPublicKey is null in offline mode.")
            } else {
                None
            }
        };
        if let Some(text) = refused {
            self.console(server, conn, text, "red", now);
            return Some(PasswordOutcome::Refused);
        }
        let (Some(password), Some(client_salt), Some(signature)) =
            (password, client_salt, signature)
        else {
            return Some(PasswordOutcome::Refused);
        };
        let p = self.players.get_mut(&conn)?;
        let signed = if self.settings.online_mode {
            p.synced_user_id.clone()?
        } else {
            ecdh_public_key?
        };
        let key =
            sl_crypto::password::derive_password(password, players.server_random(), &client_salt);
        if sl_crypto::password::hmac_sha512(&key, signed.as_bytes())[..] != signature[..] {
            p.password_attempts += 1;
            target_rpc(
                players,
                world,
                server,
                conn,
                AUTH_MANAGER,
                RPC_ANIMATE_INVALID_PASSWORD,
                Vec::new(),
                now,
            );
            return Some(PasswordOutcome::Invalid);
        }
        if !self.settings.online_mode {
            // PrepareExchange and ServerProcessExchange, then our key signed with the password.
            let keys = p.ecdh.get_or_insert_with(EcdhKeys::generate);
            if !p.channel.has_key() {
                let shared = keys.derive_key(&signed).ok()?;
                p.channel.set_key(shared);
            }
            let pem = keys.public_key_pem();
            let mac = sl_crypto::password::hmac_sha512(&key, pem.as_bytes());
            let mut w = NetworkWriter::new();
            w.write_string(Some(&pem)).write_bytes_and_size(Some(&mac));
            target_rpc(
                players,
                world,
                server,
                conn,
                AUTH_MANAGER,
                RPC_FINISH_EXCHANGE,
                w.into_bytes(),
                now,
            );
        }
        Some(PasswordOutcome::Accepted)
    }
}

/// A TargetRpc on a component of `conn`'s player.
#[allow(clippy::too_many_arguments)]
/// `KickedResponse.Write` (15.0): response id 10, then the LiteNetLib
/// `NetDataWriter.Put(string)` encoding (u16 byte count + 1, 0 for empty).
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

#[allow(clippy::too_many_arguments)]
fn target_rpc(
    players: &Players,
    world: &World,
    server: &mut MirrorServer,
    conn: ConnectionId,
    script: &str,
    signature: &str,
    payload: Vec<u8>,
    now: f64,
) {
    let (Some(handle), Some(component)) =
        (players.get(conn), players.factory.component_index(script))
    else {
        return;
    };
    let call = RemoteCall {
        net_id: handle.net_id,
        component_index: component,
        function_hash: function_hash(signature),
        payload,
    };
    world.send_target_rpc(server, call, Some(conn), RELIABLE, now);
}
