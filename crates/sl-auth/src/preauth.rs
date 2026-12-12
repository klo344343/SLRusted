//! Port of `CustomLiteNetLib4MirrorTransport.ProcessConnectionRequest`: decides, from the
//! LiteNetLib connection request payload, whether a client may connect.
//!
//! Payload of a game client (all `NetDataWriter` encoded):
//! `u8 client type (0)`, `u8 major, minor, revision`, `bool backward compatible`,
//! [`u8 backward revision`], `i32 challenge id`, [`bytes challenge response` if the id is not 0],
//! then the preauthentication token: `string user id`, `i64 expiration (unix s)`, `u8 flags`,
//! `string country`, `bytes signature` (ECDSA by the Central Server over
//! `"{user id};{flags};{country};{expiration}"`), [`string real ip` behind a trusted proxy].
//! Client type 1 is the Central Server's verification check.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use litenet::{DataReader, DataWriter, Malformed};
use rand::RngCore;
use sl_crypto::PublicKey;

/// `RejectionReason`: the first byte of a rejection payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum RejectionReason {
    NotSpecified = 0,
    ServerFull = 1,
    InvalidToken = 2,
    VersionMismatch = 3,
    Error = 4,
    AuthenticationRequired = 5,
    Banned = 6,
    NotWhitelisted = 7,
    GloballyBanned = 8,
    Geoblocked = 9,
    Custom = 10,
    ExpiredAuth = 11,
    RateLimit = 12,
    Challenge = 13,
    InvalidChallengeKey = 14,
    InvalidChallenge = 15,
    Redirect = 16,
    Delay = 17,
    VerificationAccepted = 18,
    VerificationRejected = 19,
    CentralServerAuthRejected = 20,
}

/// `CentralAuthPreauthFlags`.
pub mod flags {
    pub const RESERVED_SLOT: u8 = 1;
    pub const IGNORE_BANS: u8 = 2;
    pub const IGNORE_WHITELIST: u8 = 4;
    pub const IGNORE_GEOBLOCK: u8 = 8;
    pub const GLOBALLY_BANNED: u8 = 0x10;
    pub const NORTHWOOD_STAFF: u8 = 0x20;
    pub const AUTH_REJECTED: u8 = 0x40;
}

/// `ChallengeType` (`preauth_challenge_mode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ChallengeType {
    /// The client echoes all random bytes.
    Reply = 0,
    /// The client finds the secret suffix whose MD5 over the whole buffer matches.
    Md5 = 1,
    /// Same with SHA-1.
    Sha1 = 2,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Geoblocking {
    None,
    /// Only these (upper-case) country codes may join.
    Whitelist(HashSet<String>),
    /// These may not.
    Blacklist(HashSet<String>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GameVersion {
    pub major: u8,
    pub minor: u8,
    pub revision: u8,
}

impl GameVersion {
    /// `Version.CompatibilityCheck` from the server's side.
    pub fn accepts(
        &self,
        major: u8,
        minor: u8,
        revision: u8,
        backward: bool,
        backward_revision: u8,
    ) -> bool {
        if self.major != major || self.minor != minor {
            return false;
        }
        if !backward {
            return self.revision == revision;
        }
        self.revision >= backward_revision && self.revision <= revision
    }
}

/// Server settings that drive preauthentication, with the game's defaults.
#[derive(Clone, Debug)]
pub struct PreauthConfig {
    pub version: GameVersion,
    /// `PlayerAuthenticationManager.OnlineMode`: tokens from the Central Server are required.
    pub online_mode: bool,
    /// `CustomNetworkManager.IsVerified`: some token flags are only honoured on verified servers.
    pub verified: bool,
    pub use_challenge: bool,
    pub challenge_mode: ChallengeType,
    pub challenge_base_length: u16,
    pub challenge_secret_length: u16,
    pub ip_rate_limiting: bool,
    pub user_rate_limiting: bool,
    pub ip_rate_limit_window: Duration,
    pub user_rate_limit_window: Duration,
    pub challenge_window: Duration,
    pub challenge_clean_period: Duration,
    pub rejection_threshold: u32,
    pub issued_threshold: u32,
    /// `connections_delay_time` (seconds), sent with `Delay` rejections.
    pub delay_time: u8,
    pub use_global_bans: bool,
    pub geoblocking: Geoblocking,
    pub geoblock_ignore_whitelisted: bool,
    /// `enable_proxy_ip_passthrough` with `trusted_proxies_ip_addresses` (online mode only).
    pub trusted_proxies: Option<HashSet<IpAddr>>,
    pub use_reserved_slots: bool,
    /// `reconnectDelay` of the transport, used by the overload heuristic.
    pub reconnect_delay_ms: i64,
    /// Most live challenges kept at once (a resource guard the game does not have). The
    /// per-IP rate limit already caps one address to one challenge per window; 8192 covers
    /// thousands of distinct addresses joining inside the 8 s challenge window.
    pub max_challenges: usize,
}

impl Default for PreauthConfig {
    fn default() -> Self {
        Self {
            version: GameVersion {
                major: 15,
                minor: 0,
                revision: 0,
            },
            online_mode: true,
            verified: false,
            use_challenge: true,
            challenge_mode: ChallengeType::Reply,
            challenge_base_length: 16,
            challenge_secret_length: 0, // reply mode forces 0
            ip_rate_limiting: true,
            user_rate_limiting: true,
            ip_rate_limit_window: Duration::from_secs(3),
            user_rate_limit_window: Duration::from_secs(5),
            challenge_window: Duration::from_secs(8),
            challenge_clean_period: Duration::from_secs(4),
            rejection_threshold: 60,
            issued_threshold: 50,
            delay_time: 5,
            use_global_bans: true,
            geoblocking: Geoblocking::None,
            geoblock_ignore_whitelisted: true,
            trusted_proxies: None,
            use_reserved_slots: true,
            reconnect_delay_ms: 1200,
            max_challenges: 8192,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BanDetails {
    /// Expiry in .NET ticks, as sent to the client.
    pub expires: i64,
    pub reason: String,
}

/// What preauthentication needs to know about the server.
pub trait ServerView {
    /// `BanHandler.QueryBan`: (ban of the user id, ban of the ip).
    fn query_ban(
        &self,
        user_id: Option<&str>,
        ip: &str,
    ) -> (Option<BanDetails>, Option<BanDetails>);
    /// `WhiteList.IsWhitelisted`: true when the whitelist is disabled.
    fn is_whitelisted(&self, user_id: &str) -> bool;
    /// `WhiteList.IsOnWhitelist`: explicit membership.
    fn is_on_whitelist(&self, user_id: &str) -> bool;
    /// `ReservedSlot.HasReservedSlot`.
    fn has_reserved_slot(&self, user_id: &str) -> bool;
    /// Permission settings `BanTeamSlots` / `BanTeamBypassGeo`.
    fn ban_team_slots(&self) -> bool;
    fn ban_team_bypass_geo(&self) -> bool;
    fn connected_peers(&self) -> usize;
    fn slots(&self) -> usize;
    fn reserved_slots(&self) -> usize;
}

/// A client allowed to connect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preauthenticated {
    /// Empty in offline mode.
    pub user_id: String,
    /// The client's ip, or the real one reported by a trusted proxy.
    pub ip: String,
    pub expiration: i64,
    pub flags: u8,
    pub country: String,
    pub signature: Option<Vec<u8>>,
    pub real_ip: Option<String>,
    /// Where the payload left after preauthentication starts (handed to plugins).
    pub data_position: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Accept(Preauthenticated),
    /// `request.Reject` (`force == false`, repeated until acknowledged) or `RejectForce`.
    Reject {
        data: Vec<u8>,
        force: bool,
    },
    /// No answer at all (rejections are being suppressed under a flood).
    Ignore,
}

impl Decision {
    fn reject(reason: RejectionReason, force: bool) -> Self {
        Decision::Reject {
            data: vec![reason as u8],
            force,
        }
    }

    /// The rejection reason byte, if this is a rejection.
    pub fn reason(&self) -> Option<u8> {
        match self {
            Decision::Reject { data, .. } => data.first().copied(),
            _ => None,
        }
    }
}

/// Expiration, flags, country and signature of a preauthentication token.
type TokenFields = (i64, u8, String, Vec<u8>);

struct Challenge {
    valid_response: Vec<u8>,
    added: Instant,
}

/// Preauthentication state (the transport's statics) and logic.
pub struct Preauth {
    pub config: PreauthConfig,
    /// The Central Server's key (`ServerConsole.PublicKey`).
    pub central_key: Option<PublicKey>,
    /// `DelayConnections`: true until the round is ready, and during restarts.
    pub delay_connections: bool,
    /// Optional metric registry (preauth outcome counters; no addresses are recorded).
    pub metrics: Option<std::sync::Arc<sl_metrics::Metrics>>,
    /// Pending Central Server verification: (challenge, response).
    pub verification: Option<(String, String)>,
    challenges: HashMap<String, Challenge>,
    ip_rate_limit: HashSet<IpAddr>,
    user_rate_limit: HashSet<String>,
    rejected: u32,
    suppress_rejections: bool,
    challenges_issued: u32,
    suppress_issued: bool,
    pre_verify_signatures: bool,
    last_preauth_speed_ms: i64,
    delay_volume: u8,
    timers: Timers,
}

#[derive(Default)]
struct Timers {
    ip: Duration,
    user: Duration,
    challenges: Duration,
    delay_volume: Duration,
    rejections: Duration,
    issued: Duration,
}

impl Preauth {
    pub fn new(config: PreauthConfig, central_key: Option<PublicKey>) -> Self {
        Self {
            config,
            central_key,
            delay_connections: true,
            metrics: None,
            verification: None,
            challenges: HashMap::new(),
            ip_rate_limit: HashSet::new(),
            user_rate_limit: HashSet::new(),
            rejected: 0,
            suppress_rejections: false,
            challenges_issued: 0,
            suppress_issued: false,
            pre_verify_signatures: false,
            last_preauth_speed_ms: 1000,
            delay_volume: 0,
            timers: Timers::default(),
        }
    }

    fn count_rejection(&mut self) {
        self.rejected += 1;
        if self.rejected > self.config.rejection_threshold {
            self.suppress_rejections = true;
        }
    }

    /// `DelayVolumeThreshold = Clamp(slots, 5, 125) * 2`.
    fn delay_volume_threshold(server: &impl ServerView) -> u8 {
        (server.slots().clamp(5, 125) * 2) as u8
    }

    /// Periodic housekeeping from `CustomNetworkManager.FixedUpdate`.
    pub fn tick(&mut self, delta: Duration, now: Instant) {
        let t = &mut self.timers;
        for timer in [
            &mut t.ip,
            &mut t.user,
            &mut t.challenges,
            &mut t.delay_volume,
            &mut t.rejections,
            &mut t.issued,
        ] {
            *timer += delta;
        }
        if t.ip >= self.config.ip_rate_limit_window.max(Duration::from_secs(1)) {
            t.ip = Duration::ZERO;
            self.ip_rate_limit.clear();
        }
        if t.user >= self.config.user_rate_limit_window {
            t.user = Duration::ZERO;
            self.user_rate_limit.clear();
        }
        if t.delay_volume > Duration::from_secs_f32(5.5) {
            t.delay_volume = Duration::ZERO;
            self.delay_volume = 0;
        }
        if t.rejections > Duration::from_secs(10) {
            t.rejections = Duration::ZERO;
            if self.suppress_rejections && self.rejected <= self.config.rejection_threshold {
                self.suppress_rejections = false;
            }
            self.rejected = 0;
            self.pre_verify_signatures = true;
        }
        if t.issued > Duration::from_secs(10) {
            t.issued = Duration::ZERO;
            if self.suppress_issued && self.challenges_issued <= self.config.issued_threshold {
                self.suppress_issued = false;
            }
            self.challenges_issued = 0;
        }
        if t.challenges >= self.config.challenge_clean_period {
            t.challenges = Duration::ZERO;
            let window = self.config.challenge_window;
            self.challenges
                .retain(|_, c| now.saturating_duration_since(c.added) < window);
        }
    }

    /// Decides on a connection request. `pending_requests` is the transport's number of pending
    /// connection requests; `now_unix` the current unix time in seconds.
    pub fn process(
        &mut self,
        from: SocketAddr,
        data: &[u8],
        pending_requests: usize,
        now_unix: i64,
        server: &impl ServerView,
    ) -> Decision {
        let mut r = DataReader::new(data);
        // Any malformed read the game does with throwing getters ends in RejectForce(Error).
        let decision = match self.process_inner(from, &mut r, pending_requests, now_unix, server) {
            Ok(decision) => decision,
            Err(Malformed) => {
                self.count_rejection();
                Decision::reject(RejectionReason::Error, true)
            }
        };
        if let Some(m) = &self.metrics {
            match &decision {
                Decision::Reject { data, .. } => {
                    if data.first() == Some(&(RejectionReason::Challenge as u8)) {
                        m.preauth_challenges.inc();
                    } else {
                        m.preauth_rejected.inc();
                    }
                }
                Decision::Accept(_) => m.connections.inc(),
                Decision::Ignore => {}
            }
        }
        decision
    }

    fn process_inner(
        &mut self,
        from: SocketAddr,
        r: &mut DataReader,
        pending_requests: usize,
        now_unix: i64,
        server: &impl ServerView,
    ) -> Result<Decision, Malformed> {
        let client_type = match r.try_get_u8() {
            Some(t) if t < 2 => t,
            _ => return Ok(Decision::reject(RejectionReason::InvalidToken, true)),
        };
        if client_type == 1 {
            return self.verification_check(r);
        }

        let version = (|| {
            let major = r.try_get_u8()?;
            let minor = r.try_get_u8()?;
            let revision = r.try_get_u8()?;
            let backward = r.try_get_bool()?;
            let backward_revision = if backward { r.try_get_u8()? } else { 0 };
            Some((major, minor, revision, backward, backward_revision))
        })();
        let Some((major, minor, revision, backward, backward_revision)) = version else {
            return Ok(Decision::reject(RejectionReason::VersionMismatch, true));
        };
        if !self
            .config
            .version
            .accepts(major, minor, revision, backward, backward_revision)
        {
            return Ok(Decision::reject(RejectionReason::VersionMismatch, true));
        }

        let challenge_id = r.try_get_i32();
        let mut response = None;
        let mut ok = challenge_id.is_some();
        if challenge_id.unwrap_or(0) != 0 {
            response = r.try_get_bytes_with_length();
            ok &= response.is_some();
        }
        if !ok {
            return Ok(Decision::reject(RejectionReason::InvalidChallenge, true));
        }
        let challenge_id = challenge_id.unwrap();

        if self.config.use_challenge {
            let response = response.filter(|r| !r.is_empty());
            match (challenge_id, response) {
                (id, Some(response)) if id != 0 => {
                    let key = format!("{}-{}", from.ip(), id);
                    let Some(challenge) = self.challenges.get(&key) else {
                        self.count_rejection();
                        return Ok(Decision::reject(RejectionReason::InvalidChallengeKey, true));
                    };
                    if response != challenge.valid_response {
                        self.count_rejection();
                        return Ok(Decision::reject(RejectionReason::InvalidChallenge, true));
                    }
                    self.challenges.remove(&key);
                }
                _ => return self.issue_challenge(from, r, pending_requests),
            }
        } else if let Some(d) = self.check_ip_rate_limit(from) {
            return Ok(d);
        }

        if self.delay_connections {
            let mut w = DataWriter::new();
            w.put_u8(RejectionReason::Delay as u8)
                .put_u8(self.config.delay_time);
            self.delay_volume = self.delay_volume.saturating_add(1);
            let force = self.delay_volume >= Self::delay_volume_threshold(server);
            return Ok(Decision::Reject {
                data: w.into_bytes(),
                force,
            });
        }

        let position = r.position();
        if !self.config.online_mode {
            return Ok(self.offline(from, position, server));
        }

        let user_id = match r.try_get_string()? {
            Some(id) if !id.is_empty() => id,
            _ => {
                return Ok(Decision::reject(
                    RejectionReason::AuthenticationRequired,
                    true,
                ));
            }
        };
        let token = (|| -> Result<Option<TokenFields>, Malformed> {
            let Some(expiration) = r.try_get_i64() else {
                return Ok(None);
            };
            let Some(flags) = r.try_get_u8() else {
                return Ok(None);
            };
            let Some(country) = r.try_get_string()? else {
                return Ok(None);
            };
            let Some(signature) = r.try_get_bytes_with_length() else {
                return Ok(None);
            };
            Ok(Some((expiration, flags, country, signature)))
        })()?;
        let Some((expiration, flags, country, signature)) = token else {
            return Ok(Decision::reject(RejectionReason::Error, true));
        };
        let real_ip = match &self.config.trusted_proxies {
            Some(proxies) if proxies.contains(&from.ip()) => r.try_get_string()?,
            _ => None,
        };
        let ip = real_ip.clone().unwrap_or_else(|| from.ip().to_string());

        // Token checks: signature, expiry.
        let signed = format!("{user_id};{flags};{country};{expiration}");
        if !self
            .central_key
            .as_ref()
            .is_some_and(|k| k.verify(&signed, &signature))
        {
            self.count_rejection();
            return Ok(Decision::reject(RejectionReason::InvalidToken, true));
        }
        if now_unix > expiration {
            self.count_rejection();
            return Ok(Decision::reject(RejectionReason::ExpiredAuth, true));
        }
        if !self.config.use_challenge && !self.user_rate_limit_ok(&user_id) {
            return Ok(Decision::reject(RejectionReason::RateLimit, true));
        }
        let has = |f: u8| flags & f != 0;
        if !has(flags::IGNORE_BANS) || !self.config.verified {
            let (user_ban, ip_ban) = server.query_ban(Some(&user_id), &ip);
            if let Some(ban) = user_ban.or(ip_ban) {
                self.count_rejection();
                let mut w = DataWriter::new();
                w.put_u8(RejectionReason::Banned as u8)
                    .put_i64(ban.expires)
                    .put_string(&ban.reason);
                return Ok(Decision::Reject {
                    data: w.into_bytes(),
                    force: false,
                });
            }
        }
        if has(flags::AUTH_REJECTED) {
            return Ok(Decision::reject(
                RejectionReason::CentralServerAuthRejected,
                false,
            ));
        }
        if has(flags::GLOBALLY_BANNED) && (self.config.verified || self.config.use_global_bans) {
            return Ok(Decision::reject(RejectionReason::GloballyBanned, false));
        }
        if (!has(flags::IGNORE_WHITELIST) || !self.config.verified)
            && !server.is_whitelisted(&user_id)
        {
            return Ok(Decision::reject(RejectionReason::NotWhitelisted, false));
        }
        let geoblocked = match &self.config.geoblocking {
            Geoblocking::None => false,
            Geoblocking::Whitelist(list) => !list.contains(&country),
            Geoblocking::Blacklist(list) => list.contains(&country),
        };
        if geoblocked
            && (!has(flags::IGNORE_GEOBLOCK) || !server.ban_team_bypass_geo())
            && (!self.config.geoblock_ignore_whitelisted || !server.is_on_whitelist(&user_id))
        {
            self.count_rejection();
            return Ok(Decision::reject(RejectionReason::Geoblocked, true));
        }
        if self.is_server_full(Some(&user_id), flags, server) {
            return Ok(Decision::reject(RejectionReason::ServerFull, false));
        }
        Ok(Decision::Accept(Preauthenticated {
            user_id,
            ip,
            expiration,
            flags,
            country,
            signature: Some(signature),
            real_ip,
            data_position: position,
        }))
    }

    /// Client type 1: the Central Server checks that this server answers.
    fn verification_check(&mut self, r: &mut DataReader) -> Result<Decision, Malformed> {
        let sent = r.try_get_string()?;
        if let (Some((challenge, response)), Some(sent)) = (&self.verification, sent)
            && &sent == challenge
        {
            let mut w = DataWriter::new();
            w.put_u8(RejectionReason::VerificationAccepted as u8)
                .put_string(response);
            self.verification = None;
            return Ok(Decision::Reject {
                data: w.into_bytes(),
                force: false,
            });
        }
        self.count_rejection();
        Ok(Decision::reject(
            RejectionReason::VerificationRejected,
            true,
        ))
    }

    /// First request without a challenge answer: check the token cheaply, then hand out a challenge.
    fn issue_challenge(
        &mut self,
        from: SocketAddr,
        r: &mut DataReader,
        pending_requests: usize,
    ) -> Result<Decision, Malformed> {
        if self.config.online_mode {
            let user_id = r.try_get_string()?.filter(|id| id.contains('@'));
            let Some(user_id) = user_id else {
                self.count_rejection();
                return Ok(if self.suppress_rejections {
                    Decision::Ignore
                } else {
                    Decision::reject(RejectionReason::InvalidToken, true)
                });
            };
            // The game reads these with throwing getters.
            let expiration = r.get_i64()?;
            let flags = r.get_u8()?;
            let country = r.get_string()?;
            let signature = r.get_bytes_with_length()?;
            let overloaded = pending_requests as i64
                >= self.config.reconnect_delay_ms / self.last_preauth_speed_ms;
            let mut valid = false;
            if !overloaded || self.pre_verify_signatures {
                let started = Instant::now();
                let signed = format!("{user_id};{flags};{country};{expiration}");
                valid = self
                    .central_key
                    .as_ref()
                    .is_some_and(|k| k.verify(&signed, &signature));
                self.last_preauth_speed_ms = (started.elapsed().as_millis() as i64).max(1);
                if overloaded {
                    self.pre_verify_signatures = false;
                }
            }
            if !overloaded && !valid {
                self.count_rejection();
                return Ok(if self.suppress_rejections {
                    Decision::Ignore
                } else {
                    Decision::reject(RejectionReason::InvalidToken, true)
                });
            }
            if !overloaded && !self.user_rate_limit_ok(&user_id) {
                return Ok(Decision::reject(RejectionReason::RateLimit, true));
            }
        }
        if let Some(d) = self.check_ip_rate_limit(from) {
            return Ok(d);
        }
        if self.challenges.len() >= self.config.max_challenges {
            // A challenge flood beyond any legitimate join burst: refuse instead of growing
            // the map without bound. The sender retries after reconnect_delay.
            if let Some(m) = &self.metrics {
                m.preauth_rejected.inc();
            }
            return Ok(Decision::Ignore);
        }

        let mut rng = rand::thread_rng();
        let mut id = 0;
        let mut key = String::new();
        for attempt in 0..3 {
            // RandomGenerator.GetInt32: any int but 0 (0 means "no challenge").
            id = rng.next_u32() as i32;
            if id == 0 {
                id = 1;
            }
            key = format!("{}-{}", from.ip(), id);
            if !self.challenges.contains_key(&key) {
                break;
            }
            if attempt == 2 {
                return Ok(Decision::reject(RejectionReason::Error, true));
            }
        }
        let base = self.config.challenge_base_length as usize;
        let secret = self.config.challenge_secret_length as usize;
        let mut bytes = vec![0u8; base + secret];
        rand::rngs::OsRng.fill_bytes(&mut bytes);
        self.challenges_issued += 1;
        if self.challenges_issued > self.config.issued_threshold {
            self.suppress_issued = true;
        }
        let mut w = DataWriter::new();
        w.put_u8(RejectionReason::Challenge as u8)
            .put_u8(self.config.challenge_mode as u8)
            .put_i32(id);
        let valid_response = match self.config.challenge_mode {
            ChallengeType::Md5 | ChallengeType::Sha1 => {
                let digest = match self.config.challenge_mode {
                    ChallengeType::Md5 => sl_crypto::hash::md5(&bytes).to_vec(),
                    _ => sl_crypto::hash::sha1(&bytes).to_vec(),
                };
                w.put_bytes_with_length(&bytes[..base])
                    .put_u16(secret as u16)
                    .put_bytes_with_length(&digest);
                bytes[base..].to_vec()
            }
            ChallengeType::Reply => {
                w.put_bytes_with_length(&bytes);
                bytes.clone()
            }
        };
        self.challenges.insert(
            key,
            Challenge {
                valid_response,
                added: Instant::now(),
            },
        );
        Ok(Decision::Reject {
            data: w.into_bytes(),
            force: true,
        })
    }

    /// Offline mode: no tokens, only ip bans and slots.
    fn offline(&mut self, from: SocketAddr, position: usize, server: &impl ServerView) -> Decision {
        let ip = from.ip().to_string();
        if let (_, Some(ban)) = server.query_ban(None, &ip) {
            let mut w = DataWriter::new();
            w.put_u8(RejectionReason::Banned as u8)
                .put_i64(ban.expires)
                .put_string(&ban.reason);
            return Decision::Reject {
                data: w.into_bytes(),
                force: true,
            };
        }
        if self.is_server_full(None, 0, server) {
            return Decision::reject(RejectionReason::ServerFull, false);
        }
        Decision::Accept(Preauthenticated {
            user_id: String::new(),
            ip,
            expiration: 0,
            flags: 0,
            country: String::new(),
            signature: None,
            real_ip: None,
            data_position: position,
        })
    }

    fn check_ip_rate_limit(&mut self, from: SocketAddr) -> Option<Decision> {
        if !self.config.ip_rate_limiting {
            return None;
        }
        if !self.ip_rate_limit.insert(from.ip()) {
            self.count_rejection();
            return Some(Decision::reject(RejectionReason::RateLimit, true));
        }
        None
    }

    /// `CheckUserRateLimit`: false when the user id already connected within the window.
    fn user_rate_limit_ok(&mut self, user_id: &str) -> bool {
        if !self.config.user_rate_limiting {
            return true;
        }
        if !self.user_rate_limit.insert(user_id.to_owned()) {
            self.count_rejection();
            return false;
        }
        true
    }

    /// `IsServerFull` with `HasReservedSlot`.
    fn is_server_full(&self, user_id: Option<&str>, flags: u8, server: &impl ServerView) -> bool {
        if let Some(user_id) = user_id.filter(|u| !u.is_empty()) {
            let reserved = (flags & flags::RESERVED_SLOT != 0 && server.ban_team_slots())
                || (self.config.use_reserved_slots
                    && server.has_reserved_slot(user_id)
                    && server.slots() + server.reserved_slots() > server.connected_peers());
            if reserved {
                return false;
            }
        }
        server.connected_peers() >= server.slots()
    }
}
