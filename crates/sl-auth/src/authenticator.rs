//! `AuthenticatorQuery` and the server-list payloads. Networking is blocking and belongs on
//! the caller's background worker. World and authentication effects belong on the owner thread.

use std::{io::Read, net::IpAddr, time::Duration};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};

use crate::central::CentralError;

pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);
const MAX_REPLY_BYTES: u64 = 256 * 1024;
const MASTER_URL: &str = "https://api.scpslgame.com/";

/// Values sent by `ServerConsole.RefreshServerData` on a full update.
#[derive(Clone, PartialEq, Eq)]
pub struct ListingInfo {
    pub game_version: String,
    pub title: String,
    pub pastebin: String,
    pub private_beta: bool,
    pub staff_ra: bool,
    pub friendly_fire: bool,
    pub geoblocking: u8,
    pub modded: bool,
    pub transparently_modded: bool,
    pub whitelist: bool,
    pub access_restriction: bool,
    pub contact_address: String,
    pub enforce_same_ip: bool,
}

/// Owned reporting snapshot; secrets are deliberately excluded from Debug output.
pub struct ListingRequest {
    pub address: IpAddr,
    pub port: u16,
    pub players: usize,
    pub slots: u16,
    pub new_players: PlayerObjects,
    pub players_list: PlayersList,
    pub full: Option<ListingInfo>,
    pub passcode: String,
}

pub struct ListingReply {
    pub effects: ResponseEffects,
    pub token: Option<String>,
}

pub struct ListingClient {
    base: String,
    http: ureq::Agent,
}

#[derive(Clone, Copy)]
pub enum VerificationMode {
    Static,
    Dynamic,
}

impl ListingClient {
    pub fn official() -> Self {
        Self::new(MASTER_URL.to_owned())
    }

    /// Direct IPv4 loopback endpoint for the local mock. Official listing uses `official`.
    pub fn loopback(port: u16) -> Self {
        Self::new(format!("http://127.0.0.1:{port}/"))
    }

    fn new(base: String) -> Self {
        Self {
            base,
            http: ureq::AgentBuilder::new()
                .redirects(0)
                .try_proxy_from_env(false)
                .timeout(Duration::from_secs(15))
                .build(),
        }
    }

    pub fn send(&self, request: &ListingRequest) -> Result<ListingReply, CentralError> {
        let mut fields = vec![
            ("ip", request.address.to_string()),
            ("players", format!("{}/{}", request.players, request.slots)),
            ("newPlayers", json_payload(&request.new_players)?),
            ("port", request.port.to_string()),
            ("version", "2".to_owned()),
        ];
        if let Some(full) = &request.full {
            fields.extend([
                ("playersList", json_payload(&request.players_list)?),
                ("pastebin", full.pastebin.clone()),
                ("gameVersion", full.game_version.clone()),
                ("update", "1".to_owned()),
                ("info", STANDARD.encode(&full.title).replace('+', "-")),
                ("privateBeta", wire_bool(full.private_beta)),
                ("staffRA", wire_bool(full.staff_ra)),
                ("friendlyFire", wire_bool(full.friendly_fire)),
                ("geoblocking", full.geoblocking.to_string()),
                ("modded", wire_bool(full.modded)),
                ("tModded", wire_bool(full.transparently_modded)),
                ("whitelist", wire_bool(full.whitelist)),
                ("accessRestriction", wire_bool(full.access_restriction)),
                ("emailSet", wire_bool(!full.contact_address.is_empty())),
                ("enforceSameIp", wire_bool(full.enforce_same_ip)),
            ]);
        }
        if !request.passcode.is_empty() {
            fields.push(("passcode", request.passcode.clone()));
        }
        let body = self.post("v5/authenticator.php", &fields)?;
        if body.starts_with("{\"") || body == "{}" {
            let response = AuthenticatorResponse::parse(&body)
                .map_err(|_| CentralError::Response("invalid authenticator JSON".to_owned()))?;
            let effects = response.effects();
            return Ok(ListingReply {
                token: response.token.filter(|_| effects.new_token),
                effects,
            });
        }
        let legacy = parse_legacy_response(&body);
        Ok(ListingReply {
            token: body
                .strip_prefix("New code generated:")
                .map(|code| code.replace(':', "")),
            effects: ResponseEffects {
                verified: legacy.verified && legacy.error.is_none(),
                new_token: legacy.new_token,
                actions: legacy.actions,
                messages: legacy.message.into_iter().collect(),
                error: legacy
                    .error
                    .map(|_| "unrecognized legacy response".to_owned()),
                ..ResponseEffects::default()
            },
        })
    }

    pub fn send_contact(
        &self,
        address: IpAddr,
        port: u16,
        contact: &str,
        passcode: &str,
    ) -> Result<(), CentralError> {
        let mut fields = vec![
            ("ip", address.to_string()),
            ("port", port.to_string()),
            ("version", "2".to_owned()),
            ("address", STANDARD.encode(contact)),
        ];
        if !passcode.is_empty() {
            fields.push(("passcode", passcode.to_owned()));
        }
        self.post("v5/contactaddress.php", &fields).map(|_| ())
    }

    pub fn request_verification(
        &self,
        address: IpAddr,
        port: u16,
        mode: VerificationMode,
        passcode: &str,
    ) -> Result<(), CentralError> {
        let mut fields = vec![
            ("ip", address.to_string()),
            ("port", port.to_string()),
            ("cmd", STANDARD.encode("verify")),
            (
                "args",
                STANDARD.encode(match mode {
                    VerificationMode::Static => "static",
                    VerificationMode::Dynamic => "dynamic",
                }),
            ),
        ];
        if !passcode.is_empty() {
            fields.push(("passcode", passcode.to_owned()));
        }
        self.post("centralcommands/verify.php", &fields).map(|_| ())
    }

    fn post(&self, path: &str, fields: &[(&str, String)]) -> Result<String, CentralError> {
        // HttpQuery.ToPostArgs escapes ampersands without URI-encoding the other bytes.
        let form = fields
            .iter()
            .map(|(key, value)| format!("{key}={}", value.replace('&', "[AMP]")))
            .collect::<Vec<_>>()
            .join("&");
        let answer = self
            .http
            .post(&format!("{}{path}", self.base))
            .set("User-Agent", "SCPSL")
            .set("Content-Type", "application/x-www-form-urlencoded")
            .send_string(&form)
            .map_err(|_| CentralError::Http(format!("POST {path} failed")))?;
        if answer.status() != 200 {
            return Err(CentralError::Http(format!(
                "POST {path} did not return 200"
            )));
        }
        let mut body = String::new();
        answer
            .into_reader()
            .take(MAX_REPLY_BYTES + 1)
            .read_to_string(&mut body)
            .map_err(|_| CentralError::Response("invalid authenticator body".to_owned()))?;
        if body.len() as u64 > MAX_REPLY_BYTES {
            return Err(CentralError::Response(
                "authenticator body too large".to_owned(),
            ));
        }
        Ok(body)
    }
}

fn wire_bool(value: bool) -> String {
    if value { "True" } else { "False" }.to_owned()
}

fn json_payload(value: &impl Serialize) -> Result<String, CentralError> {
    serde_json::to_string(value)
        .map_err(|_| CentralError::Response("invalid listing payload".to_owned()))
}

/// `AuthenticatorResponse` (JSON field names as in the game; the C# uses camelCase here).
#[derive(Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct AuthenticatorResponse {
    pub success: bool,
    pub verified: bool,
    pub error: Option<String>,
    /// A new verification token (`verkey.txt`); never logged.
    pub token: Option<String>,
    pub messages: Option<Vec<String>>,
    /// `Restart`, `RoundRestart`, `UpdateData`, `RefreshKey`, `GetContactAddress`.
    pub actions: Option<Vec<String>>,
    #[serde(rename = "authAccepted")]
    pub auth_accepted: Option<Vec<String>>,
    #[serde(rename = "authRejected")]
    pub auth_rejected: Option<Vec<AuthReject>>,
    #[serde(rename = "verificationChallenge")]
    pub verification_challenge: Option<String>,
    #[serde(rename = "verificationResponse")]
    pub verification_response: Option<String>,
}

impl std::fmt::Debug for AuthenticatorResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthenticatorResponse")
            .field("success", &self.success)
            .field("verified", &self.verified)
            .field("error", &self.error)
            .field("token", &self.token.as_ref().map(|_| "[redacted]"))
            .field("messages", &self.messages)
            .field("actions", &self.actions)
            .field("auth_accepted", &self.auth_accepted)
            .field("auth_rejected", &self.auth_rejected)
            .field(
                "verification_challenge",
                &self.verification_challenge.as_ref().map(|_| "[redacted]"),
            )
            .field(
                "verification_response",
                &self.verification_response.as_ref().map(|_| "[redacted]"),
            )
            .finish()
    }
}

/// `AuthenticatiorAuthReject` (the game's typo kept): a player whose token the Central
/// Server revoked.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct AuthReject {
    #[serde(rename = "Id")]
    pub id: String,
    #[serde(rename = "Reason")]
    pub reason: Option<String>,
}

/// `AuthenticatorPlayerObject`: one newly authenticated player reported with the heartbeat.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct PlayerObject {
    #[serde(rename = "Id")]
    pub id: String,
    #[serde(rename = "Ip")]
    pub ip: String,
    #[serde(rename = "RequestIp")]
    pub request_ip: String,
    #[serde(rename = "Asn")]
    pub asn: String,
    #[serde(rename = "AuthSerial")]
    pub auth_serial: String,
    #[serde(rename = "VacSession")]
    pub vac_session: Option<String>,
}

/// `AuthenticatorPlayerObjects`: the `newPlayers` payload.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct PlayerObjects {
    pub objects: Vec<PlayerObject>,
}

/// `PlayerListSerialized`: the `playersList` payload (user ids of everyone online).
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct PlayersList {
    pub objects: Vec<String>,
}

/// `GlobalBanningResponse`.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct GlobalBanningResponse {
    pub success: bool,
    pub message: Option<String>,
}

/// What the game does with a response (`ProcessResponse`), as data so the loop can apply it
/// without owning any HTTP code. Secrets (the token) are carried but must never be logged.
#[derive(Clone, Default, PartialEq)]
pub struct ResponseEffects {
    pub verified: bool,
    /// A verification challenge/response pair to arm the preauth check with.
    pub verification: Option<(String, String)>,
    /// A new verification token arrived (store it; do not log it).
    pub new_token: bool,
    pub error: Option<String>,
    pub messages: Vec<String>,
    pub actions: Vec<String>,
    pub auth_accepted: Vec<String>,
    pub auth_rejected: Vec<AuthReject>,
}

impl std::fmt::Debug for ResponseEffects {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResponseEffects")
            .field("verified", &self.verified)
            .field(
                "verification",
                &self.verification.as_ref().map(|_| "[redacted]"),
            )
            .field("new_token", &self.new_token)
            .field("error", &self.error)
            .field("messages", &self.messages)
            .field("actions", &self.actions)
            .field("auth_accepted", &self.auth_accepted)
            .field("auth_rejected", &self.auth_rejected)
            .finish()
    }
}

impl AuthenticatorResponse {
    /// `AuthenticatorQuery.ProcessResponse`: parses a JSON body into its effects. A body
    /// that is not JSON is the legacy protocol ([`parse_legacy_response`]).
    pub fn parse(body: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(body)
    }

    pub fn effects(&self) -> ResponseEffects {
        let verification = match (
            self.verification_challenge.as_deref(),
            self.verification_response.as_deref(),
        ) {
            (Some(c), Some(r)) if !c.is_empty() && !r.is_empty() => {
                Some((c.to_owned(), r.to_owned()))
            }
            _ => None,
        };
        // ProcessResponse records the challenge before returning on failure. All other
        // effects, including the verified result, are gated by success.
        if !self.success {
            return ResponseEffects {
                verification,
                error: Some(self.error.clone().unwrap_or_default()),
                ..ResponseEffects::default()
            };
        }
        ResponseEffects {
            verified: self.verified,
            verification,
            new_token: self.token.as_deref().is_some_and(|t| !t.is_empty()),
            error: None,
            messages: self.messages.clone().unwrap_or_default(),
            actions: self.actions.clone().unwrap_or_default(),
            auth_accepted: self.auth_accepted.clone().unwrap_or_default(),
            auth_rejected: self.auth_rejected.clone().unwrap_or_default(),
        }
    }
}

/// `ProcessLegacyResponse`: the pre-JSON protocol. `New code generated:` carries a new
/// verification token (a secret); `:Action:` lines request actions; `YES` means verified.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LegacyResponse {
    pub verified: bool,
    pub new_token: bool,
    pub actions: Vec<String>,
    pub message: Option<String>,
    pub error: Option<String>,
}

pub fn parse_legacy_response(body: &str) -> LegacyResponse {
    let mut out = LegacyResponse::default();
    if body == "YES" {
        out.verified = true;
        return out;
    }
    if let Some(code) = body.strip_prefix("New code generated:") {
        out.new_token = true;
        out.verified = true;
        // The C# strips the colons out of the code; the value itself is a secret.
        let _ = code.replace(':', "");
        out.actions.push("UpdateData".to_owned());
        return out;
    }
    out.verified = true;
    for (marker, action) in [
        (":Restart:", "Restart"),
        (":RoundRestart:", "RoundRestart"),
        (":UpdateData:", "UpdateData"),
        (":RefreshKey:", "RefreshKey"),
    ] {
        if body.contains(marker) {
            out.actions.push(action.to_owned());
            return out;
        }
    }
    if let Some(rest) = body.split(":Message - ").nth(1) {
        let Some((message, _)) = rest.split_once(":::") else {
            out.verified = false;
            out.error = Some("malformed legacy message".to_owned());
            return out;
        };
        out.message = Some(message.to_owned());
        return out;
    }
    if body.contains(":GetContactAddress:") {
        out.actions.push("GetContactAddress".to_owned());
        return out;
    }
    if body.contains("Server is not verified.") {
        out.verified = false;
    } else if out.actions.is_empty() && out.message.is_none() {
        out.error = Some(body.to_owned());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_heartbeat_challenge_and_revocation_over_ipv4_loopback() {
        use std::{
            io::{BufRead, BufReader, Write},
            net::{Ipv4Addr, TcpListener},
        };

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let responses = [
            r#"{"success":true,"verified":true,"token":"local-key","actions":["GetContactAddress","UpdateData"],"verificationChallenge":"first","verificationResponse":"one"}"#,
            "",
            r#"{"success":false,"verified":true,"token":"ignored","actions":["Restart"],"authRejected":[{"Id":"test@steam"}],"verificationChallenge":"second","verificationResponse":"two"}"#,
            r#"{"success":true,"verified":false,"actions":["RoundRestart","RefreshKey"],"authRejected":[{"Id":"test@steam","Reason":"local revocation"}]}"#,
        ];
        let mock = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for response in responses {
                let (mut stream, peer) = listener.accept().unwrap();
                assert!(peer.is_ipv4() && peer.ip().is_loopback());
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut request_line = String::new();
                reader.read_line(&mut request_line).unwrap();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse::<usize>().unwrap();
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                requests.push((request_line, String::from_utf8(body).unwrap()));
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                    response.len()
                )
                .unwrap();
            }
            requests
        });
        let client = ListingClient::new(url);
        let mut request = ListingRequest {
            address: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: 47984,
            players: 1,
            slots: 20,
            new_players: PlayerObjects {
                objects: vec![PlayerObject {
                    id: "test@steam".to_owned(),
                    auth_serial: "local-serial".to_owned(),
                    ..Default::default()
                }],
            },
            players_list: PlayersList {
                objects: vec!["test@steam".to_owned()],
            },
            full: Some(ListingInfo {
                game_version: "15.0.0".to_owned(),
                title: "Test server".to_owned(),
                pastebin: "fixture&info".to_owned(),
                private_beta: false,
                staff_ra: true,
                friendly_fire: true,
                geoblocking: 0,
                modded: true,
                transparently_modded: false,
                whitelist: false,
                access_restriction: false,
                contact_address: "test@example.invalid".to_owned(),
                enforce_same_ip: true,
            }),
            passcode: String::new(),
        };
        let registered = client.send(&request).unwrap();
        assert!(registered.effects.verified);
        assert_eq!(
            registered.effects.verification,
            Some(("first".to_owned(), "one".to_owned()))
        );
        assert_eq!(
            registered.effects.actions,
            ["GetContactAddress", "UpdateData"]
        );
        request.passcode = registered.token.unwrap();
        client
            .send_contact(
                request.address,
                request.port,
                "test@example.invalid",
                &request.passcode,
            )
            .unwrap();
        request.full = None;
        request.new_players.objects.clear();
        let rejected = client.send(&request).unwrap();
        assert!(!rejected.effects.verified);
        assert!(rejected.token.is_none());
        assert!(rejected.effects.actions.is_empty() && rejected.effects.auth_rejected.is_empty());
        assert_eq!(
            rejected.effects.verification,
            Some(("second".to_owned(), "two".to_owned()))
        );
        let revoked = client.send(&request).unwrap();
        assert!(!revoked.effects.verified && revoked.effects.error.is_none());
        assert_eq!(
            revoked.effects.auth_rejected[0].reason.as_deref(),
            Some("local revocation")
        );
        assert_eq!(revoked.effects.actions, ["RoundRestart", "RefreshKey"]);
        let requests = mock.join().unwrap();
        assert!(requests[0].0.starts_with("POST /v5/authenticator.php "));
        assert!(requests[0].1.contains("pastebin=fixture[AMP]info"));
        assert!(requests[0].1.contains("&info=VGVzdCBzZXJ2ZXI=&"));
        assert!(
            requests[0]
                .1
                .contains("&playersList={\"objects\":[\"test@steam\"]}")
        );
        assert!(requests[0].1.contains("\"AuthSerial\":\"local-serial\""));
        assert!(!requests[0].1.contains("passcode"));
        assert!(requests[1].0.starts_with("POST /v5/contactaddress.php "));
        assert!(
            requests[1]
                .1
                .contains("&address=dGVzdEBleGFtcGxlLmludmFsaWQ=&passcode=local-key")
        );
        assert!(requests[2].1.ends_with("&passcode=local-key"));
        assert!(!requests[2].1.contains("playersList") && !requests[2].1.contains("update=1"));
    }

    #[test]
    fn json_response_effects() {
        let body = r#"{
            "success": true, "verified": true,
            "token": "secret-token",
            "messages": ["hello"],
            "actions": ["UpdateData", "RefreshKey"],
            "authAccepted": ["1@steam"],
            "authRejected": [{"Id": "2@steam", "Reason": "revoked"}],
            "verificationChallenge": "chal", "verificationResponse": "resp"
        }"#;
        let r = AuthenticatorResponse::parse(body).unwrap();
        let debug = format!("{r:?}");
        assert!(!debug.contains("secret-token"));
        assert!(!debug.contains("\"chal\""));
        assert!(!debug.contains("\"resp\""));
        let e = r.effects();
        assert!(!format!("{e:?}").contains("chal"));
        assert!(!format!("{e:?}").contains("resp"));
        assert!(e.verified);
        assert!(e.new_token);
        assert_eq!(e.verification, Some(("chal".into(), "resp".into())));
        assert_eq!(e.actions, ["UpdateData", "RefreshKey"]);
        assert_eq!(e.auth_accepted, ["1@steam"]);
        assert_eq!(e.auth_rejected[0].id, "2@steam");
        assert_eq!(e.auth_rejected[0].reason.as_deref(), Some("revoked"));
        assert!(e.error.is_none());
    }

    #[test]
    fn failure_and_partial_fields() {
        let r = AuthenticatorResponse::parse(
            r#"{"success": false, "verified": false, "error": "not verified"}"#,
        )
        .unwrap();
        let e = r.effects();
        assert!(!e.verified);
        assert!(!e.new_token);
        assert_eq!(e.error.as_deref(), Some("not verified"));
        // An empty challenge does not arm the verification check.
        let r = AuthenticatorResponse::parse(
            r#"{"success": true, "verificationChallenge": "", "verificationResponse": "x"}"#,
        )
        .unwrap();
        assert!(r.effects().verification.is_none());
        // An empty body object is all defaults, not an error.
        let r = AuthenticatorResponse::parse("{}").unwrap();
        assert_eq!(r, AuthenticatorResponse::default());
    }

    #[test]
    fn player_payloads_round_trip() {
        let players = PlayerObjects {
            objects: vec![PlayerObject {
                id: "76561198000000000@steam".into(),
                ip: "1.2.3.4".into(),
                request_ip: "1.2.3.4".into(),
                asn: "12345".into(),
                auth_serial: "serial".into(),
                vac_session: None,
            }],
        };
        let json = serde_json::to_string(&players).unwrap();
        assert!(json.contains("\"AuthSerial\":\"serial\""));
        assert_eq!(
            serde_json::from_str::<PlayerObjects>(&json).unwrap(),
            players
        );
        let list = PlayersList {
            objects: vec!["1@steam".into(), "2@discord".into()],
        };
        let json = serde_json::to_string(&list).unwrap();
        assert_eq!(serde_json::from_str::<PlayersList>(&json).unwrap(), list);
    }

    #[test]
    fn legacy_protocol() {
        assert!(parse_legacy_response("YES").verified);
        let code = parse_legacy_response("New code generated:abc:def:");
        assert!(code.new_token && code.verified);
        assert_eq!(code.actions, ["UpdateData"]);
        let actions = parse_legacy_response(":Restart::RoundRestart:");
        assert_eq!(actions.actions, ["Restart"]);
        let message = parse_legacy_response("x:Message - hello there:::y");
        assert_eq!(message.message.as_deref(), Some("hello there"));
        assert!(!parse_legacy_response("Server is not verified.").verified);
        assert!(parse_legacy_response("weird body").error.is_some());
    }

    #[test]
    fn global_banning_response() {
        let r: GlobalBanningResponse =
            serde_json::from_str(r#"{"Success": true, "Message": null}"#).unwrap();
        assert!(r.success);
        let r: GlobalBanningResponse =
            serde_json::from_str(r#"{"Success": false, "Message": "no access"}"#).unwrap();
        assert_eq!(r.message.as_deref(), Some("no access"));
    }
}
